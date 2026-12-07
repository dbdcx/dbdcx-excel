//! `read_xlsx` on the native test host of the SDK, with files of a scripted server.

mod workbooks;

use std::cell::{Cell, RefCell};
use std::future::{Future, ready};
use std::io::{Cursor, Write};
use std::pin::Pin;

use dbdcx::arrow_array::cast::AsArray;
use dbdcx::arrow_array::types::{
    Date32Type, Float64Type, IntervalMonthDayNano, IntervalMonthDayNanoType, Time64MicrosecondType,
    TimestampMicrosecondType,
};
use dbdcx::arrow_array::{Array, RecordBatch};
use dbdcx::arrow_ipc::reader::StreamReader;
use dbdcx::arrow_schema::DataType;
use dbdcx_test_core::coroutine::{Options, Run};
use dbdcx_test_core::functions::table_metadata;
use dbdcx_test_core::{HttpRequest, HttpResponse, Result, Transport};
use dbdcx_test_native::Runtime;
use dbdcx_test_native::pool::Pool;
use rust_xlsxwriter::{Format, Workbook, Worksheet};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

const URL: &str = "https://example.com/file.xlsx?signature=secret";

/// The responses to the download of the planning and to that of the execution.
struct Server {
    status: u16,
    files: [Vec<u8>; 2],
    downloads: Cell<usize>,
    requests: RefCell<Vec<HttpRequest>>,
}

impl Server {
    fn new(file: Vec<u8>) -> Self {
        Self::changing(file.clone(), file)
    }

    fn changing(planned: Vec<u8>, executed: Vec<u8>) -> Self {
        Self {
            status: 200,
            files: [planned, executed],
            downloads: Cell::new(0),
            requests: RefCell::default(),
        }
    }

    /// Calls `read_xlsx(URL, arguments...)`.
    fn run(&self, arguments: &[&str]) -> Result<Run> {
        let path = std::env::var_os("XLSX_WASM").expect("XLSX_WASM is set by bazel test");
        let runtime = Runtime::load(&std::fs::read(path).unwrap()).unwrap();
        let pool = Pool::new(&runtime, 2).unwrap();
        let metadata = table_metadata("read_xlsx", &[&[URL], arguments].concat(), &[], &[])?;
        let run = pool.run(self, &metadata, &Options::default())?;
        assert_eq!(runtime.http().lock().unwrap().live(), 0, "every request was dropped");
        pool.release().unwrap();
        Ok(run)
    }

    fn error(&self, arguments: &[&str]) -> String {
        self.run(arguments).unwrap_err().0
    }
}

impl Transport for Server {
    fn send(&self, request: HttpRequest) -> Pin<Box<dyn Future<Output = HttpResponse>>> {
        assert_eq!((request.method.as_str(), request.url.as_str()), ("GET", URL));
        self.requests.borrow_mut().push(request);
        let body = self.files[self.downloads.replace(1)].clone();
        Box::pin(ready(HttpResponse {
            status: self.status,
            headers: vec![],
            body,
        }))
    }
}

/// A file with one sheet.
fn workbook(write: impl FnOnce(&mut Worksheet)) -> Vec<u8> {
    let mut workbook = Workbook::new();
    write(workbook.add_worksheet());
    workbook.save_to_buffer().unwrap()
}

/// A file with a sheet of this XML, for what the library does not write.
fn raw_workbook(properties: &str, rows: &str) -> Vec<u8> {
    const RELATIONSHIPS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let relationship = |kind: &str, target: &str| {
        format!(
            "<Relationships><Relationship Id=\"rId1\" Type=\"{RELATIONSHIPS}/{kind}\" Target=\"{target}\"/></Relationships>"
        )
    };
    let workbook = format!(
        "<workbook xmlns:r=\"{RELATIONSHIPS}\">{properties}<sheets><sheet name=\"S\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>"
    );
    let styles = "<styleSheet><cellXfs><xf numFmtId=\"0\"/><xf numFmtId=\"14\"/></cellXfs></styleSheet>";
    let parts = [
        ("_rels/.rels", relationship("officeDocument", "xl/workbook.xml")),
        ("xl/workbook.xml", workbook),
        (
            "xl/_rels/workbook.xml.rels",
            relationship("worksheet", "worksheets/sheet1.xml"),
        ),
        ("xl/styles.xml", styles.to_owned()),
        (
            "xl/worksheets/sheet1.xml",
            format!("<worksheet><sheetData>{rows}</sheetData></worksheet>"),
        ),
    ];
    let mut archive = ZipWriter::new(Cursor::new(vec![]));
    for (name, xml) in parts {
        archive.start_file(name, SimpleFileOptions::default()).unwrap();
        archive.write_all(xml.as_bytes()).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

fn outputs(run: &Run) -> Vec<RecordBatch> {
    let read = |output: &Vec<u8>| StreamReader::try_new(output.as_slice(), None).unwrap().next().unwrap();
    run.outputs.iter().map(|output| read(output).unwrap()).collect()
}

fn one_output(run: &Run) -> RecordBatch {
    let mut outputs = outputs(run);
    assert_eq!(outputs.len(), 1);
    outputs.remove(0)
}

fn doubles(batch: &RecordBatch, column: usize) -> Vec<Option<f64>> {
    batch.column(column).as_primitive::<Float64Type>().iter().collect()
}

fn texts(batch: &RecordBatch, column: usize) -> Vec<Option<&str>> {
    batch.column(column).as_string::<i32>().iter().collect()
}

#[test]
fn the_first_sheet_is_the_default() {
    let server = Server::new(workbooks::orders());
    let run = server.run(&[]).unwrap();
    assert_eq!(run.description.columns, ["id", "customer", "price"]);
    let output = one_output(&run);
    assert_eq!(doubles(&output, 0), [Some(1.0), Some(2.0), Some(3.0)]);
    assert_eq!(texts(&output, 1), [Some("Zoë"), Some("Ann & Bob"), Some("Eve")]);
    assert_eq!(doubles(&output, 2), [Some(9.99), Some(0.5), None]);
    assert_eq!(server.requests.borrow().len(), 2, "one download for each phase");
}

#[test]
fn a_sheet_and_a_range_can_be_chosen() {
    let server = || Server::new(workbooks::orders());
    let run = server().run(&["report 2024", "B3:D5"]).unwrap();
    assert_eq!(run.description.columns, ["region", "2023", "2024"]);
    let output = one_output(&run);
    assert_eq!(texts(&output, 0), [Some("north"), Some("south")]);
    assert_eq!(doubles(&output, 1), [Some(30.0), Some(40.0)]);
    assert_eq!(doubles(&output, 2), [Some(60.0), Some(80.0)]);

    // Open at the end: with the formula, whose result is in the file, and with the column without values
    let run = server().run(&["Report 2024", "3:100"]).unwrap();
    assert_eq!(run.description.columns, ["region", "2023", "2024", "note"]);
    let output = one_output(&run);
    assert_eq!(doubles(&output, 1), [Some(30.0), Some(40.0), Some(70.0)]);
    assert_eq!(texts(&output, 3), [None, None, None]);

    // Columns of the range without any cell are columns too
    let run = server().run(&["Orders", "C1:E2"]).unwrap();
    assert_eq!(run.description.columns, ["price", "D", "E"]);
    assert_eq!(one_output(&run).num_rows(), 1);
}

#[test]
fn every_type_becomes_a_type_of_the_contract() {
    let run = Server::new(workbooks::types()).run(&[]).unwrap();
    let output = one_output(&run);
    let column = |name: &str| output.column_by_name(name).unwrap().clone();
    assert_eq!(column("number").as_primitive::<Float64Type>().value(0), -0.5);
    assert_eq!(column("text").as_string::<i32>().value(0), "Zoë");
    assert!(column("flag").as_boolean().value(0));
    assert_eq!(column("date").as_primitive::<Date32Type>().value(0), 18262);
    assert_eq!(
        column("time").as_primitive::<Time64MicrosecondType>().value(0),
        43_200_000_000
    );
    assert_eq!(
        column("timestamp").as_primitive::<TimestampMicrosecondType>().value(0),
        1_577_840_523_500_000
    );
    assert_eq!(
        column("duration").as_primitive::<IntervalMonthDayNanoType>().value(0),
        IntervalMonthDayNano::new(0, 0, 36 * 3600 * 1_000_000_000)
    );
    // Errors are NULL, and a column without values is Varchar
    assert_eq!(column("error").data_type(), &DataType::Utf8);
    assert!(column("error").is_null(0));
    for name in run.description.columns.iter().filter(|name| *name != "text") {
        assert!(column(name).is_null(1), "{name}");
    }
}

#[test]
fn empty_text_is_no_value() {
    // A formula with the result "", which Excel also shows as an empty cell, and an empty cell with a style
    let rows = r#"<row r="1"><c r="A1"><v>1</v></c><c r="B1"><v>2</v></c></row>
        <row r="2"><c r="A2" t="str"><f>IF(TRUE,"",1)</f><v></v></c><c r="B2"><v>3</v></c></row>
        <row r="3"><c r="A3" t="str"><f>IF(TRUE,"",1)</f><v></v></c><c r="B3" s="1"/></row>"#;
    let run = Server::new(raw_workbook("", rows)).run(&[]).unwrap();
    let output = one_output(&run);
    assert_eq!(doubles(&output, 0), [Some(1.0), None]);
    assert_eq!(doubles(&output, 1), [Some(2.0), Some(3.0)]);
}

#[test]
fn cells_need_no_position_and_can_contain_their_text() {
    let rows = r#"<row><c t="inlineStr"><is><t>day</t></is></c><c t="inlineStr"><is><t>a &amp; b</t></is></c></row>
        <row><c s="1"><v>0</v></c><c t="d"><v>2020-01-01</v></c></row>"#;
    // The dates of this file count from 1904
    let run = Server::new(raw_workbook(r#"<workbookPr date1904="1"/>"#, rows))
        .run(&[])
        .unwrap();
    assert_eq!(run.description.columns, ["day", "a & b"]);
    let output = one_output(&run);
    assert_eq!(output.column(0).as_primitive::<Date32Type>().values(), &[-24_107]);
    assert_eq!(texts(&output, 1), [Some("2020-01-01")]);
}

#[test]
fn later_rows_count_for_the_types() {
    let file = workbook(|sheet| {
        let date = Format::new().set_num_format("yyyy-mm-dd");
        sheet.write_row(0, 0, ["mixed", "dates"]).unwrap();
        for row in 1..=10_000 {
            sheet.write(row, 0, row).unwrap();
            sheet.write_with_format(row, 1, 45_000, &date).unwrap();
        }
        sheet.write(10_000, 0, "n/a").unwrap();
        sheet.write_with_format(9_999, 0, 45_000, &date).unwrap();
        sheet.write(9_998, 0, true).unwrap();
        sheet.write(9_997, 0, 0.1).unwrap();
        sheet.write_with_format(10_000, 1, 45_000.5, &date).unwrap();
    });
    let outputs = outputs(&Server::new(file).run(&[]).unwrap());
    let mixed: Vec<_> = outputs.iter().flat_map(|output| texts(output, 0)).flatten().collect();
    assert_eq!(mixed.len(), 10_000);
    assert_eq!(mixed[..2], ["1", "2"]);
    assert_eq!(mixed[9_996..], ["0.1", "true", "2023-03-15", "n/a"]);
    let timestamps = outputs.last().unwrap().column(1).clone();
    let timestamps = timestamps.as_primitive::<TimestampMicrosecondType>().values();
    assert_eq!(
        timestamps[timestamps.len() - 2..],
        [1_678_838_400_000_000, 1_678_881_600_000_000]
    );
}

#[test]
fn the_header_is_detected_or_chosen() {
    // The first row of numbers is no header, unless the call says so
    let numbers = || {
        Server::new(workbook(|sheet| {
            sheet.write_row(0, 1, [2023, 2024]).unwrap();
            sheet.write_row(1, 1, [1, 2]).unwrap();
        }))
    };
    let run = numbers().run(&[]).unwrap();
    assert_eq!(run.description.columns, ["B", "C"]);
    assert_eq!(doubles(&one_output(&run), 0), [Some(2023.0), Some(1.0)]);
    let run = numbers().run(&["", "", "true"]).unwrap();
    assert_eq!(run.description.columns, ["2023", "2024"]);
    assert_eq!(doubles(&one_output(&run), 0), [Some(1.0)]);

    // Names are unique, and a column without a name has its letter
    let names = || {
        Server::new(workbook(|sheet| {
            sheet.write_row(0, 0, ["a", "a", "a_1"]).unwrap();
            sheet.write_row(1, 0, ["x", "y", "z", "w"]).unwrap();
        }))
    };
    let run = names().run(&[]).unwrap();
    assert_eq!(run.description.columns, ["a", "a_1", "a_1_1", "D"]);
    let run = names().run(&["", "", "false"]).unwrap();
    assert_eq!(run.description.columns, ["A", "B", "C", "D"]);
    assert_eq!(one_output(&run).num_rows(), 2);
}

#[test]
fn a_header_without_rows_has_no_output() {
    let file = workbook(|sheet| {
        sheet.write_row(0, 0, ["a", "b"]).unwrap();
    });
    let run = Server::new(file).run(&[]).unwrap();
    assert_eq!(run.description.columns, ["a", "b"]);
    assert!(run.outputs.is_empty());
}

#[test]
fn many_rows_become_many_outputs() {
    let run = Server::new(workbooks::numbers(200_000)).run(&[]).unwrap();
    let outputs = outputs(&run);
    assert!(outputs.len() > 1);
    // One morsel emits them, so they are in order
    let numbers: Vec<_> = outputs.iter().flat_map(|output| doubles(output, 0)).flatten().collect();
    assert!(numbers.iter().copied().eq((0..200_000).map(f64::from)));
    let names: Vec<_> = outputs.iter().flat_map(|output| texts(output, 1)).flatten().collect();
    assert_eq!(names[199_999], "the name of number 199999");
}

#[test]
fn a_sheet_can_have_the_most_rows_and_columns() {
    let file = workbook(|sheet| {
        sheet.write(0, 0, 1).unwrap();
        sheet.write(1_048_575, 16_383, "last").unwrap();
    });
    let run = Server::new(file).run(&[]).unwrap();
    assert_eq!(run.description.columns.len(), 16_384);
    assert_eq!(run.description.columns.last().unwrap(), "XFD");
    let output = one_output(&run);
    assert_eq!(doubles(&output, 0), [Some(1.0), None]);
    assert_eq!(texts(&output, 16_383), [None, Some("last")]);
}

#[test]
fn a_changed_file_is_an_error_if_it_no_longer_fits() {
    let file = |names: [&'static str; 2], values: &'static [&'static str], rows: u32| {
        workbook(move |sheet| {
            sheet.write_row(0, 0, names).unwrap();
            for row in 1..=rows {
                sheet.write(row, 0, row).unwrap();
                sheet.write_row(row, 1, values.iter().copied()).unwrap();
            }
        })
    };
    let planned = || file(["a", "b"], &["x"], 1);
    let run = Server::changing(planned(), file(["a", "b"], &["y"], 3))
        .run(&[])
        .unwrap();
    assert_eq!(one_output(&run).num_rows(), 3, "more rows fit");

    let text = workbook(|sheet| {
        sheet.write_row(0, 0, ["a", "b"]).unwrap();
        sheet.write(1, 0, "one").unwrap();
    });
    for (executed, problem) in [
        (file(["a", "c"], &["x"], 1), "other column names"),
        (file(["a", "b"], &["x", "y"], 1), "cell C2 is in no column"),
        (text, "cell A2 does not have the type"),
    ] {
        let error = Server::changing(planned(), executed).error(&[]);
        assert!(
            error.contains("changed since the query was planned") && error.contains(problem),
            "{error}"
        );
    }
}

#[test]
fn wrong_arguments_are_errors() {
    let error = |arguments: &[&str]| Server::new(workbooks::orders()).error(arguments);
    let missing = error(&["Sheet9"]);
    assert!(
        missing.contains("no sheet 'Sheet9', only 'Orders', 'Report 2024'"),
        "{missing}"
    );
    let range = error(&["", "B2-C3"]);
    assert!(range.contains("'B2-C3' is not a range"), "{range}");
    let empty = error(&["", "X1:Z9"]);
    assert!(empty.contains("sheet 'Orders' has no values in the range"), "{empty}");
    let header = error(&["", "", "yes"]);
    assert!(header.contains("header is 'yes'"), "{header}");
    assert!(error(&["", "", "", ""]).contains("has the arguments"));
}

#[test]
fn broken_files_are_errors() {
    let mut server = Server::new(b"not found".to_vec());
    let error = server.error(&[]);
    assert!(error.contains("cannot read the Excel file"), "{error}");
    server = Server::new(b"not found".to_vec());
    server.status = 404;
    let error = server.error(&[]);
    assert!(error.contains("HTTP 404") && !error.contains("signature"), "{error}");
    let mut file = workbooks::orders();
    file.truncate(file.len() / 2);
    let error = Server::new(file).error(&[]);
    assert!(error.contains("cannot read the Excel file"), "{error}");
}

#[test]
fn files_can_be_large() {
    let file = workbooks::texts();
    assert!(file.len() > 16 * 1024 * 1024, "{} bytes", file.len());
    let run = Server::new(file).run(&[]).unwrap();
    let outputs = outputs(&run);
    let lengths = outputs
        .iter()
        .flat_map(|output| texts(output, 0))
        .flatten()
        .map(str::len);
    assert_eq!(lengths.collect::<Vec<_>>(), [32_000; 1000]);
}

#[test]
fn texts_that_do_not_fit_into_memory_are_an_error() {
    let mut archive = ZipWriter::new(Cursor::new(vec![]));
    archive
        .start_file("xl/sharedStrings.xml", SimpleFileOptions::default())
        .unwrap();
    archive.write_all(b"<sst></sst>").unwrap();
    let mut file = archive.finish().unwrap().into_inner();
    // The size before the compression, in the directory at the end of the archive
    let entry = file.windows(4).rposition(|bytes| bytes == b"PK\x01\x02").unwrap();
    file[entry + 24..entry + 28].copy_from_slice(&(300u32 * 1024 * 1024).to_le_bytes());
    let error = Server::new(file).error(&[]);
    assert!(error.contains("too large for the memory"), "{error}");
}

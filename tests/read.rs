//! `read_xlsx` on the native test host of the SDK, with external sources in memory.

mod workbooks;

use std::io::{Cursor, Write};

use dbdcx::arrow_array::cast::AsArray;
use dbdcx::arrow_array::types::{
    Date32Type, Float64Type, IntervalMonthDayNano, IntervalMonthDayNanoType, Time64MicrosecondType,
    TimestampMicrosecondType,
};
use dbdcx::arrow_array::{Array, RecordBatch};
use dbdcx::arrow_ipc::reader::StreamReader;
use dbdcx::arrow_schema::DataType;
use dbdcx_test_core::functions::{table_metadata, with_external_sources};
use dbdcx_test_core::scheduler::{Options, Run};
use dbdcx_test_core::{ExternalSourceFile, Result};
use dbdcx_test_native::Runtime;
use dbdcx_test_native::client::HttpClient;
use dbdcx_test_native::pool::Pool;
use rust_xlsxwriter::{Format, Workbook, Worksheet};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

const PATH: &str = "s3://bucket/file.xlsx";
const BINDING: u32 = 1;

/// The files of the first argument.
struct Source {
    planned: Vec<ExternalSourceFile>,
    executed: Vec<ExternalSourceFile>,
}

impl Source {
    fn new(file: Vec<u8>) -> Self {
        Self::files(vec![ExternalSourceFile::new(PATH, file)])
    }

    fn files(files: Vec<ExternalSourceFile>) -> Self {
        Self {
            planned: files.clone(),
            executed: files,
        }
    }

    fn changing(planned: Vec<u8>, executed: Vec<u8>) -> Self {
        Self {
            planned: vec![ExternalSourceFile::new(PATH, planned)],
            executed: vec![ExternalSourceFile::new(PATH, executed)],
        }
    }

    /// Calls `read_xlsx(source, arguments...)`.
    fn run(&self, arguments: &[&str]) -> Result<Run> {
        Ok(self.run_and_count(arguments)?.0)
    }

    /// Also returns the bytes that planning and execution read.
    fn run_and_count(&self, arguments: &[&str]) -> Result<(Run, u64)> {
        let path = std::env::var_os("XLSX_WASM").expect("XLSX_WASM is set by bazel test");
        let runtime = Runtime::load(&std::fs::read(path).unwrap()).unwrap();
        let pool = Pool::new(&runtime, 2).unwrap();
        // The function sends no requests
        let (http, options) = (HttpClient::default(), Options::default());
        let call = |files: &[ExternalSourceFile]| {
            let table = runtime.external_sources();
            table.lock().unwrap().bind(BINDING, Some(files.to_vec()));
            let metadata = table_metadata("read_xlsx", arguments, &[], &[])?;
            with_external_sources(&metadata, 0, BINDING, Some(files))
        };
        let description = pool.plan(&http, &call(&self.planned)?, &options)?;
        let run = pool.run_planned(&http, description, &call(&self.executed)?, &options)?;
        pool.release().unwrap();
        let sources = runtime.external_sources().lock().unwrap();
        assert_eq!(sources.live(), 0, "every reader is dropped");
        Ok((run, sources.bytes_read()))
    }

    fn error(&self, arguments: &[&str]) -> String {
        self.run(arguments).unwrap_err().0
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
    let run = Source::new(workbooks::orders()).run(&[]).unwrap();
    assert_eq!(run.description.columns, ["id", "customer", "price"]);
    let output = one_output(&run);
    assert_eq!(doubles(&output, 0), [Some(1.0), Some(2.0), Some(3.0)]);
    assert_eq!(texts(&output, 1), [Some("Zoë"), Some("Ann & Bob"), Some("Eve")]);
    assert_eq!(doubles(&output, 2), [Some(9.99), Some(0.5), None]);
}

#[test]
fn a_sheet_and_a_range_can_be_chosen() {
    let source = || Source::new(workbooks::orders());
    let run = source().run(&["report 2024", "B3:D5"]).unwrap();
    assert_eq!(run.description.columns, ["region", "2023", "2024"]);
    let output = one_output(&run);
    assert_eq!(texts(&output, 0), [Some("north"), Some("south")]);
    assert_eq!(doubles(&output, 1), [Some(30.0), Some(40.0)]);
    assert_eq!(doubles(&output, 2), [Some(60.0), Some(80.0)]);

    // Open at the end: with the formula, whose result is in the file, and with the column without values
    let run = source().run(&["Report 2024", "3:100"]).unwrap();
    assert_eq!(run.description.columns, ["region", "2023", "2024", "note"]);
    let output = one_output(&run);
    assert_eq!(doubles(&output, 1), [Some(30.0), Some(40.0), Some(70.0)]);
    assert_eq!(texts(&output, 3), [None, None, None]);

    // Columns of the range without any cell are columns too
    let run = source().run(&["Orders", "C1:E2"]).unwrap();
    assert_eq!(run.description.columns, ["price", "D", "E"]);
    assert_eq!(one_output(&run).num_rows(), 1);
}

#[test]
fn every_type_becomes_a_type_of_the_contract() {
    let run = Source::new(workbooks::types()).run(&[]).unwrap();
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
    let run = Source::new(raw_workbook("", rows)).run(&[]).unwrap();
    let output = one_output(&run);
    assert_eq!(doubles(&output, 0), [Some(1.0), None]);
    assert_eq!(doubles(&output, 1), [Some(2.0), Some(3.0)]);
}

#[test]
fn cells_need_no_position_and_can_contain_their_text() {
    let rows = r#"<row><c t="inlineStr"><is><t>day</t></is></c><c t="inlineStr"><is><t>a &amp; b</t></is></c></row>
        <row><c s="1"><v>0</v></c><c t="d"><v>2020-01-01</v></c></row>"#;
    // The dates of this file count from 1904
    let run = Source::new(raw_workbook(r#"<workbookPr date1904="1"/>"#, rows))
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
    let outputs = outputs(&Source::new(file).run(&[]).unwrap());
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
        Source::new(workbook(|sheet| {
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
        Source::new(workbook(|sheet| {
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
    let run = Source::new(file).run(&[]).unwrap();
    assert_eq!(run.description.columns, ["a", "b"]);
    assert!(run.outputs.is_empty());
}

#[test]
fn many_rows_become_many_outputs() {
    let run = Source::new(workbooks::numbers(200_000)).run(&[]).unwrap();
    let outputs = outputs(&run);
    assert!(outputs.len() > 1);
    // `run` emits them itself, so they are in order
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
    let run = Source::new(file).run(&[]).unwrap();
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
    let run = Source::changing(planned(), file(["a", "b"], &["y"], 3))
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
        let error = Source::changing(planned(), executed).error(&[]);
        assert!(
            error.contains("changed since the query was planned") && error.contains(problem),
            "{error}"
        );
    }
}

#[test]
fn wrong_arguments_are_errors() {
    let error = |arguments: &[&str]| Source::new(workbooks::orders()).error(arguments);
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
    // Small files are loaded at once, others in parts. This one is no archive
    for size in [9, 3_000_000] {
        for file in [ExternalSourceFile::new, ExternalSourceFile::sequential] {
            let error = Source::files(vec![file(PATH, vec![b'x'; size])]).error(&[]);
            assert!(
                error.contains(PATH) && error.contains("cannot read the Excel file"),
                "{error}"
            );
        }
    }
    let mut file = workbooks::orders();
    file.truncate(file.len() / 2);
    let error = Source::new(file).error(&[]);
    assert!(error.contains("cannot read the Excel file"), "{error}");
    let error = Source::files(vec![ExternalSourceFile::missing(PATH)]).error(&[]);
    assert_eq!(error, format!("the source {PATH} does not exist"));
    let error = Source::files(vec![]).error(&[]);
    assert!(error.contains("no file to read"), "{error}");
}

#[test]
fn only_the_needed_parts_of_a_file_are_read() {
    let file = workbooks::with_large_sheet();
    let size = file.len() as u64;
    assert!(size > 4 * 1024 * 1024, "{size} bytes");
    for sheet in ["Small", "Last"] {
        let (run, read) = Source::new(file.clone()).run_and_count(&[sheet]).unwrap();
        assert_eq!(run.description.columns, ["sheet"]);
        assert_eq!(texts(&one_output(&run), 0), [Some(sheet)]);
        // Planning and execution
        assert!(read < 2 * 400 * 1024, "{read} of {size} bytes");
    }
    let (run, read) = Source::new(file).run_and_count(&["Large"]).unwrap();
    let rows: usize = outputs(&run).iter().map(RecordBatch::num_rows).sum();
    assert_eq!(rows, workbooks::LARGE_ROWS as usize);
    assert!(
        read < 2 * (size + 1024 * 1024),
        "nothing is read twice: {read} of {size} bytes"
    );
}

#[test]
fn a_directory_can_be_larger_than_the_end_that_is_read_first() {
    // 4,000 entries besides those of the workbook, whose names are in the directory, and one that makes the file large
    let mut archive = ZipWriter::new_append(Cursor::new(workbooks::orders())).unwrap();
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    archive.start_file("xl/media/image.png", stored).unwrap();
    archive.write_all(&vec![1; 3_000_000]).unwrap();
    for entry in 0..4000 {
        let name = format!("xl/media/an image with a long name, so that the directory is large, {entry}.png");
        archive.start_file(name, stored).unwrap();
    }
    let file = archive.finish().unwrap().into_inner();
    let (run, read) = Source::new(file).run_and_count(&[]).unwrap();
    assert_eq!(one_output(&run).num_rows(), 3);
    assert!(read < 2 * 1_500_000, "the image is not read: {read} bytes");
}

#[test]
fn a_source_needs_no_random_access() {
    for (file, rows) in [(workbooks::orders(), 3), (workbooks::numbers(100_000), 100_000)] {
        let run = Source::files(vec![ExternalSourceFile::sequential(PATH, file)]).run(&[]);
        let count: usize = outputs(&run.unwrap()).iter().map(RecordBatch::num_rows).sum();
        assert_eq!(count, rows);
    }
}

#[test]
fn several_files_are_one_table() {
    let file = |path: &str, sheet: &str, names: [&str; 2], values: &[(f64, &str)]| {
        let content = workbook(|worksheet| {
            worksheet.set_name(sheet).unwrap();
            worksheet.write_row(0, 0, names).unwrap();
            for (row, (number, text)) in (1..).zip(values) {
                worksheet.write(row, 0, *number).unwrap();
                worksheet.write(row, 1, *text).unwrap();
            }
        });
        ExternalSourceFile::new(path, content)
    };
    let january = || file("jan.xlsx", "January", ["n", "t"], &[(1.0, "a"), (2.0, "b")]);
    // The default is the first sheet of every file, whatever its name
    let run = Source::files(vec![january(), file("feb.xlsx", "February", ["n", "t"], &[(3.0, "c")])]).run(&[]);
    let run = run.unwrap();
    assert_eq!(run.description.columns, ["n", "t"]);
    let outputs = outputs(&run);
    let numbers: Vec<_> = outputs.iter().flat_map(|output| doubles(output, 0)).flatten().collect();
    assert_eq!(numbers, [1.0, 2.0, 3.0]);

    let other = || file("feb.xlsx", "February", ["n", "u"], &[(3.0, "c")]);
    let error = Source::files(vec![january(), other()]).error(&[]);
    assert_eq!(error, "feb.xlsx: the file has other column names than the first one");
    let error = Source::files(vec![january(), other()]).error(&["January"]);
    assert_eq!(error, "feb.xlsx: the file has no sheet 'January', only 'February'");

    // The types are those of all files
    let text = workbook(|sheet| {
        sheet.write_row(0, 0, ["n", "t"]).unwrap();
        sheet.write(1, 0, "none").unwrap();
    });
    let run = Source::files(vec![january(), ExternalSourceFile::new("text.xlsx", text)]).run(&[]);
    let outputs = self::outputs(&run.unwrap());
    let numbers: Vec<_> = outputs.iter().flat_map(|output| texts(output, 0)).flatten().collect();
    assert_eq!(numbers, ["1", "2", "none"]);
}

#[test]
fn files_can_be_large() {
    let file = workbooks::texts();
    assert!(file.len() > 16 * 1024 * 1024, "{} bytes", file.len());
    let run = Source::new(file).run(&[]).unwrap();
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
    let error = Source::new(file).error(&[]);
    assert!(error.contains("too large for the memory"), "{error}");
}

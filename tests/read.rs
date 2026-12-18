//! `read_xlsx` through `dbdcx-driver`, with external sources in memory.

mod workbooks;

use std::io::{Cursor, Write};
use std::sync::LazyLock;

use dbdcx::arrow_array::cast::AsArray;
use dbdcx::arrow_array::types::{
    Date32Type, Float64Type, IntervalMonthDayNano, IntervalMonthDayNanoType, Time64MicrosecondType,
    TimestampMicrosecondType,
};
use dbdcx::arrow_array::{Array, RecordBatch};
use dbdcx::arrow_schema::DataType;
use dbdcx_driver::{Argument, Call, Extension, ExternalSourceFile, Kind, Output, Result};
use rust_xlsxwriter::{Format, Workbook, Worksheet};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

const PATH: &str = "s3://bucket/file.xlsx";

static XLSX: LazyLock<Extension> = LazyLock::new(|| {
    let path = std::env::var_os("XLSX_WASM").expect("XLSX_WASM is set by bazel test");
    Extension::load_file(path).unwrap()
});

struct Source(Argument);

impl Source {
    fn new(file: Vec<u8>) -> Self {
        Self::files(vec![ExternalSourceFile::new(PATH, file)])
    }

    fn sequential(file: Vec<u8>) -> Self {
        Self::files(vec![ExternalSourceFile::sequential(PATH, file)])
    }

    fn files(files: Vec<ExternalSourceFile>) -> Self {
        Self(Argument::Files(files))
    }

    fn changing(planned: Vec<u8>, executed: Vec<u8>) -> Self {
        Self(Argument::ChangingFiles {
            planned: vec![ExternalSourceFile::new(PATH, planned)],
            executed: vec![ExternalSourceFile::new(PATH, executed)],
        })
    }

    /// A call with the source and these arguments, of the other parameters in their order.
    fn run(self, arguments: Vec<Argument>) -> Result<Output> {
        let mut call = Call::new(Kind::Table, "read_xlsx");
        call.arguments.push(self.0);
        call.arguments.extend(arguments);
        let output = XLSX.run(&call, &())?;
        assert_eq!(output.live_external_sources, 0, "every reader is dropped");
        Ok(output)
    }

    fn error(self, arguments: Vec<Argument>) -> String {
        self.run(arguments).unwrap_err().0
    }
}

fn text(value: &str) -> Argument {
    Argument::Text(value.into())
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

fn doubles(batch: &RecordBatch, column: usize) -> Vec<Option<f64>> {
    batch.column(column).as_primitive::<Float64Type>().iter().collect()
}

fn texts(batch: &RecordBatch, column: usize) -> Vec<Option<&str>> {
    batch.column(column).as_string::<i32>().iter().collect()
}

#[test]
fn the_first_sheet_is_the_default() {
    let run = Source::new(workbooks::orders()).run(vec![]).unwrap();
    assert_eq!(run.columns(), ["id", "customer", "price"]);
    let output = run.one_batch().unwrap();
    assert_eq!(doubles(&output, 0), [Some(1.0), Some(2.0), Some(3.0)]);
    assert_eq!(texts(&output, 1), [Some("Zoë"), Some("Ann & Bob"), Some("Eve")]);
    assert_eq!(doubles(&output, 2), [Some(9.99), Some(0.5), None]);
}

#[test]
fn a_sheet_and_a_range_can_be_chosen() {
    let source = || Source::new(workbooks::orders());
    let run = source().run(vec![text("report 2024"), text("B3:D5")]).unwrap();
    assert_eq!(run.columns(), ["region", "2023", "2024"]);
    let output = run.one_batch().unwrap();
    assert_eq!(texts(&output, 0), [Some("north"), Some("south")]);
    assert_eq!(doubles(&output, 1), [Some(30.0), Some(40.0)]);
    assert_eq!(doubles(&output, 2), [Some(60.0), Some(80.0)]);

    // Open at the end: with the formula, whose result is in the file, and with the column without values
    let run = source().run(vec![text("Report 2024"), text("3:100")]).unwrap();
    assert_eq!(run.columns(), ["region", "2023", "2024", "note"]);
    let output = run.one_batch().unwrap();
    assert_eq!(doubles(&output, 1), [Some(30.0), Some(40.0), Some(70.0)]);
    assert_eq!(texts(&output, 3), [None, None, None]);

    let run = Source::sequential(workbooks::orders())
        .run(vec![text("Report 2024"), text("B3:D6"), Argument::Boolean(true)])
        .unwrap();
    let output = run.one_batch().unwrap();
    assert_eq!(run.columns(), ["region", "2023", "2024"]);
    assert_eq!(texts(&output, 0), [Some("north"), Some("south"), Some("total")]);
    assert_eq!(doubles(&output, 1), [Some(30.0), Some(40.0), Some(70.0)]);
    assert_eq!(doubles(&output, 2), [Some(60.0), Some(80.0), None]);

    // Columns of the range without any cell are columns too
    let run = source().run(vec![text("Orders"), text("C1:E2")]).unwrap();
    assert_eq!(run.columns(), ["price", "D", "E"]);
    assert_eq!(run.one_batch().unwrap().num_rows(), 1);
}

#[test]
fn every_type_becomes_a_type_of_the_contract() {
    let run = Source::new(workbooks::types()).run(vec![]).unwrap();
    let output = run.one_batch().unwrap();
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
    for name in run.columns().iter().filter(|name| *name != "text") {
        assert!(column(name).is_null(1), "{name}");
    }
}

#[test]
fn empty_text_is_no_value() {
    // A formula with the result "", which Excel also shows as an empty cell, and an empty cell with a style
    let rows = r#"<row r="1"><c r="A1"><v>1</v></c><c r="B1"><v>2</v></c></row>
        <row r="2"><c r="A2" t="str"><f>IF(TRUE,"",1)</f><v></v></c><c r="B2"><v>3</v></c></row>
        <row r="3"><c r="A3" t="str"><f>IF(TRUE,"",1)</f><v></v></c><c r="B3" s="1"/></row>"#;
    let run = Source::new(raw_workbook("", rows)).run(vec![]).unwrap();
    let output = run.one_batch().unwrap();
    assert_eq!(doubles(&output, 0), [Some(1.0), None]);
    assert_eq!(doubles(&output, 1), [Some(2.0), Some(3.0)]);
}

#[test]
fn cells_need_no_position_and_can_contain_their_text() {
    let rows = r#"<row><c t="inlineStr"><is><t>day</t></is></c><c t="inlineStr"><is><t>a &amp; b</t></is></c></row>
        <row><c s="1"><v>0</v></c><c t="d"><v>2020-01-01</v></c></row>"#;
    // The dates of this file count from 1904
    let run = Source::new(raw_workbook(r#"<workbookPr date1904="1"/>"#, rows))
        .run(vec![])
        .unwrap();
    assert_eq!(run.columns(), ["day", "a & b"]);
    let output = run.one_batch().unwrap();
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
    let outputs = Source::new(file).run(vec![]).unwrap().batches().unwrap();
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
    let run = numbers().run(vec![]).unwrap();
    assert_eq!(run.columns(), ["B", "C"]);
    assert_eq!(doubles(&run.one_batch().unwrap(), 0), [Some(2023.0), Some(1.0)]);
    let run = numbers()
        .run(vec![Argument::Null, Argument::Null, Argument::Boolean(true)])
        .unwrap();
    assert_eq!(run.columns(), ["2023", "2024"]);
    assert_eq!(doubles(&run.one_batch().unwrap(), 0), [Some(1.0)]);

    // Names are unique, and a column without a name has its letter
    let names = || {
        Source::new(workbook(|sheet| {
            sheet.write_row(0, 0, ["a", "a", "a_1"]).unwrap();
            sheet.write_row(1, 0, ["x", "y", "z", "w"]).unwrap();
        }))
    };
    let run = names().run(vec![]).unwrap();
    assert_eq!(run.columns(), ["a", "a_1", "a_1_1", "D"]);
    let run = names()
        .run(vec![Argument::Null, Argument::Null, Argument::Boolean(false)])
        .unwrap();
    assert_eq!(run.columns(), ["A", "B", "C", "D"]);
    assert_eq!(run.one_batch().unwrap().num_rows(), 2);

    // Keep the first text row of a range, even when the file only supports streaming.
    let source = Source::sequential(workbooks::orders());
    let run = source
        .run(vec![text("Orders"), text("B2:B5"), Argument::Boolean(false)])
        .unwrap();
    assert_eq!(run.columns(), ["B"]);
    assert_eq!(
        texts(&run.one_batch().unwrap(), 0),
        [Some("Zoë"), Some("Ann & Bob"), Some("Eve")]
    );
}

#[test]
fn a_header_without_rows_has_no_output() {
    let file = workbook(|sheet| {
        sheet.write_row(0, 0, ["a", "b"]).unwrap();
    });
    let output = Source::new(file).run(vec![]).unwrap();
    assert_eq!(output.columns(), ["a", "b"]);
    assert!(output.run.outputs.is_empty());
}

#[test]
fn many_rows_become_many_outputs() {
    let result = Source::new(workbooks::numbers(200_000)).run(vec![]).unwrap();
    assert!(result.run.outputs.len() > 1);
    let outputs = result.batches().unwrap();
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
    let run = Source::new(file).run(vec![]).unwrap();
    assert_eq!(run.columns().len(), 16_384);
    assert_eq!(run.columns().last().unwrap(), "XFD");
    let output = run.one_batch().unwrap();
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
        .run(vec![])
        .unwrap();
    assert_eq!(run.one_batch().unwrap().num_rows(), 3, "more rows fit");

    let text = workbook(|sheet| {
        sheet.write_row(0, 0, ["a", "b"]).unwrap();
        sheet.write(1, 0, "one").unwrap();
    });
    for (executed, problem) in [
        (file(["a", "c"], &["x"], 1), "other column names"),
        (file(["a", "b"], &["x", "y"], 1), "cell C2 is in no column"),
        (text, "cell A2 does not have the type"),
    ] {
        let error = Source::changing(planned(), executed).error(vec![]);
        assert!(
            error.contains("changed since the query was planned") && error.contains(problem),
            "{error}"
        );
    }
}

#[test]
fn wrong_arguments_are_errors() {
    let error = |arguments| Source::new(workbooks::orders()).error(arguments);
    let missing = error(vec![text("Sheet9")]);
    assert!(
        missing.contains(PATH) && missing.contains("no sheet 'Sheet9', only 'Orders', 'Report 2024'"),
        "{missing}"
    );
    // A planning error must leave the compiled component usable for another call.
    let retry = Source::sequential(workbooks::orders()).run(vec![]).unwrap();
    assert_eq!(retry.columns(), ["id", "customer", "price"]);
    assert_eq!(doubles(&retry.one_batch().unwrap(), 2), [Some(9.99), Some(0.5), None]);

    let range = error(vec![Argument::Null, text("B2-C3")]);
    assert!(range.contains("'B2-C3' is not a range"), "{range}");
    let empty = error(vec![Argument::Null, text("X1:Z9")]);
    assert!(empty.contains("sheet 'Orders' has no values in the range"), "{empty}");
    // The host converts no text to a boolean
    let header = error(vec![Argument::Null, Argument::Null, text("true")]);
    assert!(header.contains("header, is Utf8 and not Boolean"), "{header}");
    let sheet = error(vec![Argument::Integer(1)]);
    assert!(sheet.contains("sheet, is Int64 and not Utf8"), "{sheet}");
    let more = error(vec![Argument::Null, Argument::Null, Argument::Null, Argument::Null]);
    assert!(more.contains("takes 4 arguments"), "{more}");
}

#[test]
fn broken_files_are_errors() {
    // Small files are loaded at once, others in parts. This one is no archive
    for size in [9, 3_000_000] {
        for file in [ExternalSourceFile::new, ExternalSourceFile::sequential] {
            let error = Source::files(vec![file(PATH, vec![b'x'; size])]).error(vec![]);
            assert!(
                error.contains(PATH) && error.contains("cannot read the Excel file"),
                "{error}"
            );
        }
    }
    let mut file = workbooks::orders();
    file.truncate(file.len() / 2);
    let error = Source::new(file).error(vec![]);
    assert!(error.contains("cannot read the Excel file"), "{error}");
    let error = Source::files(vec![ExternalSourceFile::missing(PATH)]).error(vec![]);
    assert_eq!(error, format!("the source {PATH} does not exist"));
    let error = Source::files(vec![]).error(vec![]);
    assert!(error.contains("no file to read"), "{error}");
}

#[test]
fn only_the_needed_parts_of_a_file_are_read() {
    let file = workbooks::with_large_sheet();
    let size = file.len() as u64;
    assert!(size > 4 * 1024 * 1024, "{size} bytes");
    for sheet in ["Small", "Last"] {
        let run = Source::new(file.clone()).run(vec![text(sheet)]).unwrap();
        let read = run.source_bytes_read;
        assert_eq!(run.columns(), ["sheet"]);
        assert_eq!(texts(&run.one_batch().unwrap(), 0), [Some(sheet)]);
        // Planning and execution
        assert!(read < 2 * 400 * 1024, "{read} of {size} bytes");
    }
    let run = Source::new(file).run(vec![text("Large")]).unwrap();
    let read = run.source_bytes_read;
    let rows = run.row_count().unwrap();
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
    let run = Source::new(file).run(vec![]).unwrap();
    let read = run.source_bytes_read;
    assert_eq!(run.one_batch().unwrap().num_rows(), 3);
    assert!(read < 2 * 1_500_000, "the image is not read: {read} bytes");
}

#[test]
fn a_source_needs_no_random_access() {
    for (file, rows) in [(workbooks::orders(), 3), (workbooks::numbers(100_000), 100_000)] {
        let output = Source::sequential(file).run(vec![]).unwrap();
        assert_eq!(output.row_count().unwrap(), rows);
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
    let run = Source::files(vec![january(), file("feb.xlsx", "February", ["n", "t"], &[(3.0, "c")])]).run(vec![]);
    let run = run.unwrap();
    assert_eq!(run.columns(), ["n", "t"]);
    let outputs = run.batches().unwrap();
    let numbers: Vec<_> = outputs.iter().flat_map(|output| doubles(output, 0)).flatten().collect();
    assert_eq!(numbers, [1.0, 2.0, 3.0]);

    let other = || file("feb.xlsx", "February", ["n", "u"], &[(3.0, "c")]);
    let error = Source::files(vec![january(), other()]).error(vec![]);
    assert_eq!(error, "feb.xlsx: the file has other column names than the first one");
    let error = Source::files(vec![january(), other()]).error(vec![text("January")]);
    assert_eq!(error, "feb.xlsx: the file has no sheet 'January', only 'February'");

    // The types are those of all files
    let text = workbook(|sheet| {
        sheet.write_row(0, 0, ["n", "t"]).unwrap();
        sheet.write(1, 0, "none").unwrap();
    });
    let run = Source::files(vec![january(), ExternalSourceFile::new("text.xlsx", text)]).run(vec![]);
    let outputs = run.unwrap().batches().unwrap();
    let numbers: Vec<_> = outputs.iter().flat_map(|output| texts(output, 0)).flatten().collect();
    assert_eq!(numbers, ["1", "2", "none"]);
}

#[test]
fn files_can_be_large() {
    let file = workbooks::texts();
    assert!(file.len() > 16 * 1024 * 1024, "{} bytes", file.len());
    let run = Source::new(file).run(vec![]).unwrap();
    let outputs = run.batches().unwrap();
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
    let error = Source::new(file).error(vec![]);
    assert!(error.contains("too large for the memory"), "{error}");
}

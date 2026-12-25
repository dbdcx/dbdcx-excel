//! The Excel files of the tests.

use rust_xlsxwriter::{ExcelDateTime, Format, Formula, Workbook, Worksheet};

/// Orders in the first sheet, and a table below a title in the second one.
pub fn orders() -> Vec<u8> {
    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet().set_name("Orders").unwrap();
    sheet.write_row(0, 0, ["id", "customer", "price"]).unwrap();
    for (row, (id, customer, price)) in [(1, "Zoë", 9.99), (2, "Ann & Bob", 0.5)].into_iter().enumerate() {
        let row = row as u32 + 1;
        sheet.write(row, 0, id).unwrap();
        sheet.write(row, 1, customer).unwrap();
        sheet.write(row, 2, price).unwrap();
    }
    // A row without a price, after an empty row
    sheet.write(4, 0, 3).unwrap();
    sheet.write(4, 1, "Eve").unwrap();

    let sheet = workbook.add_worksheet().set_name("Report 2024").unwrap();
    sheet.write(0, 0, "Sales by region").unwrap();
    sheet.write_row(2, 1, ["region", "2023", "2024", "note"]).unwrap();
    for (row, region) in ["north", "south"].into_iter().enumerate() {
        let row = row as u32 + 3;
        sheet.write(row, 1, region).unwrap();
        sheet.write(row, 2, row * 10).unwrap();
        sheet.write(row, 3, row * 20).unwrap();
    }
    sheet.write(5, 1, "total").unwrap();
    sheet.write(5, 2, Formula::new("=SUM(C4:C5)").set_result("70")).unwrap();
    workbook.save_to_buffer().unwrap()
}

/// A column for every type, a row of values and a row without them.
pub fn types() -> Vec<u8> {
    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    let formats =
        ["yyyy-mm-dd", "hh:mm:ss", "yyyy-mm-dd hh:mm", "[h]:mm"].map(|code| Format::new().set_num_format(code));
    let [date, time, timestamp, duration] = &formats;
    let names = [
        "number",
        "text",
        "flag",
        "date",
        "time",
        "timestamp",
        "duration",
        "error",
    ];
    sheet.write_row(0, 0, names).unwrap();
    let write = |sheet: &mut Worksheet, column, value: f64, format| {
        sheet.write_with_format(1, column, value, format).unwrap();
    };
    sheet.write(1, 0, -0.5).unwrap();
    sheet.write(1, 1, "Zoë").unwrap();
    sheet.write(1, 2, true).unwrap();
    let day = ExcelDateTime::from_ymd(2020, 1, 1).unwrap();
    sheet.write_with_format(1, 3, &day, date).unwrap();
    write(sheet, 4, 0.5, time);
    let instant = day.and_hms(1, 2, 3.5).unwrap();
    sheet.write_with_format(1, 5, &instant, timestamp).unwrap();
    write(sheet, 6, 1.5, duration);
    sheet.write(1, 7, Formula::new("=NA()").set_result("#N/A")).unwrap();
    sheet.write(2, 1, "second").unwrap();
    workbook.save_to_buffer().unwrap()
}

/// The integers from 0 in the column `n` and a different text for each in the column `name`.
pub fn numbers(rows: u32) -> Vec<u8> {
    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write_row(0, 0, ["n", "name"]).unwrap();
    for n in 0..rows {
        sheet.write(n + 1, 0, n).unwrap();
        sheet.write(n + 1, 1, format!("the name of number {n}")).unwrap();
    }
    workbook.save_to_buffer().unwrap()
}

/// A file of about 23 MiB: the column `text` has 1,000 different texts of 32,000 characters that hardly compress.
#[allow(dead_code, reason = "the SQL tests in Hyper do not use it")]
pub fn texts() -> Vec<u8> {
    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write(0, 0, "text").unwrap();
    let mut random = 1u64;
    let mut character = || {
        // Xorshift
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        char::from(b'0' + (random >> 32) as u8 % 64)
    };
    for row in 1..=1000 {
        // Without < and &, which would need more space in XML
        let text: String = (0..32_000).map(|_| character()).collect();
        sheet.write(row, 0, text.replace(['<', '>', '&'], "-")).unwrap();
    }
    workbook.save_to_buffer().unwrap()
}

/// The rows of the sheet `Large` of [`with_large_sheet`], without the header.
#[allow(dead_code, reason = "the server of the browser tests does not use it")]
pub const LARGE_ROWS: u32 = 300_000;

/// A large sheet between two small ones, each with the column `sheet`. The small ones have their name in it.
#[allow(dead_code, reason = "the server of the browser tests does not use it")]
pub fn with_large_sheet() -> Vec<u8> {
    let mut workbook = Workbook::new();
    for name in ["Small", "Large", "Last"] {
        let sheet = workbook.add_worksheet().set_name(name).unwrap();
        sheet.write(0, 0, "sheet").unwrap();
        if name != "Large" {
            sheet.write(1, 0, name).unwrap();
            continue;
        }
        for row in 1..=LARGE_ROWS {
            // Digits that hardly compress
            sheet.write(row, 0, f64::from(row).sin()).unwrap();
        }
    }
    workbook.save_to_buffer().unwrap()
}

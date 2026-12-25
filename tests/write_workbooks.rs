//! Writes the Excel files of the SQL tests (tests/hyper) to a folder.

mod workbooks;

use std::path::PathBuf;

fn main() -> std::io::Result<()> {
    let folder = PathBuf::from(std::env::args().nth(1).expect("the folder"));
    std::fs::write(folder.join("orders.xlsx"), workbooks::orders())?;
    std::fs::write(folder.join("types.xlsx"), workbooks::types())?;
    std::fs::write(folder.join("numbers.xlsx"), workbooks::numbers(100_000))
}

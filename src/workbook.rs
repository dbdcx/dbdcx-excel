//! An Excel file, and the rows of its sheets while they are decompressed and parsed.

use calamine::{Reader, SheetType, Xlsx, XlsxCellReader, XlsxError};
use dbdcx::Error;
use dbdcx::functions::HostContext;
use dbdcx::runtime::external_sources::ExternalSource;

use crate::file::{File, Loader};
use crate::memory;
use crate::range::Range;
use crate::value::{NumberFormat, Value};

const SHARED_STRINGS: &str = "sharedstrings.xml";
/// The ends of the names of what every workbook is opened with, in lower case. Anything else is loaded when it is read,
/// and calamine then begins again.
const WORKBOOK: [&str; 6] = [
    SHARED_STRINGS,
    "styles.xml",
    "theme1.xml",
    "workbook.xml",
    "workbook.xml.rels",
    "_rels/.rels",
];
/// How many rows are read before the host is asked again whether it wants its thread back.
const ROWS_PER_QUESTION: u64 = 1024;

pub struct Workbook {
    xlsx: Xlsx<File>,
    loader: Loader,
}

/// The cells of a row that have a value.
pub struct Cells<'a> {
    /// The row of the sheet, from 0
    pub row: u32,
    /// Columns of the sheet, from 0, with their values
    pub values: Vec<(u32, Value<'a>)>,
}

/// The rows of a sheet in a range.
pub struct Rows<'a> {
    /// The rows read so far
    read: u64,
    reader: XlsxCellReader<'a, File>,
    range: Range,
    /// By the style of a cell
    formats: Vec<NumberFormat>,
    is_1904: bool,
    /// The first cell of the next row
    next: Option<(u32, u32, Value<'a>)>,
    done: bool,
}

fn invalid(error: XlsxError) -> Error {
    Error::new(format!("cannot read the Excel file: {error}"))
}

impl Workbook {
    pub async fn open(source: &ExternalSource, cx: &HostContext) -> Result<Self, Error> {
        let mut loader = Loader::open(source, cx).await?;
        // Errors of the archive are those of calamine, e.g. for encrypted files
        if let Some(archive) = loader.directory().await? {
            let entries = (0..archive.len()).filter_map(|entry| archive.by_index_data(entry).ok());
            let (mut texts, mut offsets) = (0, vec![]);
            for entry in entries {
                let name = entry.name().map(|name| name.to_ascii_lowercase()).unwrap_or_default();
                if name.ends_with(SHARED_STRINGS) {
                    texts = entry.size().max(texts);
                }
                if WORKBOOK.iter().any(|end| name.ends_with(end)) {
                    offsets.push(entry.header_start());
                }
            }
            loader.entries(offsets.into_iter()).await?;
            // Opening the workbook loads its texts
            memory::check(texts)?;
        }
        let xlsx = loader.read(Xlsx::new).await?.map_err(invalid)?;
        // The sheet is another part of the file
        loader.free();
        Ok(Self { xlsx, loader })
    }

    /// The name of a worksheet: the one with this name, which like in Excel can differ in case, or the first one.
    pub fn sheet(&self, name: Option<&str>) -> Result<String, Error> {
        let sheets = self.xlsx.sheets_metadata().iter();
        let mut sheets = sheets
            .filter(|sheet| sheet.typ == SheetType::WorkSheet)
            .map(|sheet| &sheet.name);
        let Some(name) = name else {
            return sheets
                .next()
                .cloned()
                .ok_or_else(|| Error::new("the file has no worksheet"));
        };
        let found = sheets.clone().find(|sheet| sheet.to_lowercase() == name.to_lowercase());
        found.cloned().ok_or_else(|| {
            let names: Vec<_> = sheets.map(|sheet| format!("'{sheet}'")).collect();
            Error::new(format!("the file has no sheet '{name}', only {}", names.join(", ")))
        })
    }

    /// Loads a sheet, whose rows are then read from memory.
    pub async fn rows(&mut self, sheet: &str, range: Range) -> Result<Rows<'_>, Error> {
        let is_1904 = self.xlsx.has_1904_epoch();
        // Opening the sheet misses it, and then all of it is loaded. Other errors occur again below
        loop {
            let _ = self.xlsx.worksheet_cells_reader(sheet);
            if !self.loader.load_missing().await? {
                break;
            }
        }
        let reader = self.xlsx.worksheet_cells_reader(sheet).map_err(invalid)?;
        let format = |style: &calamine::Style| {
            let format = style.number_format.as_ref();
            NumberFormat::new(format.map_or("", |format| &format.format_code))
        };
        Ok(Rows {
            read: 0,
            formats: reader.styles().iter().map(format).collect(),
            reader,
            range,
            is_1904,
            next: None,
            done: false,
        })
    }
}

impl Cells<'_> {
    pub fn new() -> Self {
        Self { row: 0, values: vec![] }
    }
}

impl<'a> Rows<'a> {
    /// Reads the next row that has a value in the range; false at the end.
    pub async fn next(&mut self, cells: &mut Cells<'a>, cx: &HostContext) -> Result<bool, Error> {
        cells.values.clear();
        while cells.values.is_empty() && !self.done {
            self.read += 1;
            if self.read.is_multiple_of(ROWS_PER_QUESTION) && cx.should_yield() {
                cx.yield_now().await;
            }
            self.read_row(cells)?;
        }
        // They are in order in the files of Excel
        cells.values.sort_by_key(|(column, _)| *column);
        Ok(!cells.values.is_empty())
    }

    /// Reads the cells until the next row begins, possibly none with a value.
    fn read_row(&mut self, cells: &mut Cells<'a>) -> Result<(), Error> {
        let mut current = None;
        if let Some((row, column, value)) = self.next.take() {
            current = Some(row);
            self.add(cells, row, column, value);
        }
        while let Some((cell, style)) = self.reader.next_cell_with_style_id().map_err(invalid)? {
            let (row, column) = cell.get_position();
            if self.range.rows.1.is_some_and(|last| row > last) {
                break;
            }
            let format = self.formats.get(style).copied().unwrap_or_default();
            let value = Value::new(cell.get_value(), format, self.is_1904);
            if current.is_some_and(|current| current != row) {
                self.next = Some((row, column, value));
                return Ok(());
            }
            current = Some(row);
            self.add(cells, row, column, value);
        }
        self.done = true;
        Ok(())
    }

    fn add(&self, cells: &mut Cells<'a>, row: u32, column: u32, value: Value<'a>) {
        let in_rows = self.range.rows.0.is_none_or(|first| row >= first);
        if in_rows && self.range.contains_column(column) && value != Value::Null {
            cells.row = row;
            cells.values.push((column, value));
        }
    }
}

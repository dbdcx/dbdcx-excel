//! An Excel file in memory, and the rows of its sheets while they are decompressed and parsed.

use std::hint::black_box;
use std::io::Cursor;

use calamine::{Reader, SheetType, Xlsx, XlsxCellReader, XlsxError};
use dbdcx::Error;
use dbdcx::functions::HostContext;
use dbdcx::runtime::http::Request;
use zip::ZipArchive;

use crate::range::Range;
use crate::value::{NumberFormat, Value};

const SHARED_STRINGS: &str = "sharedstrings.xml";
/// For everything besides the file and its texts, like batches.
const WORKING_MEMORY: u64 = 8 * 1024 * 1024;

type File = Cursor<Vec<u8>>;

pub struct Workbook(Xlsx<File>);

/// The cells of a row that have a value.
pub struct Cells<'a> {
    /// The row of the sheet, from 0
    pub row: u32,
    /// Columns of the sheet, from 0, with their values
    pub values: Vec<(u32, Value<'a>)>,
}

/// The rows of a sheet in a range.
pub struct Rows<'a> {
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

fn too_large() -> Error {
    Error::new("the file is too large for the memory of the extension")
}

/// Fails if the texts of a file would not fit into memory. How much there is depends on the host and on other queries, and
/// an allocation that fails while calamine loads the texts ends the runtime. The archive reads no more than `xml_bytes`.
fn check_memory(xml_bytes: u64) -> Result<(), Error> {
    // Short texts need the most: each has an allocation and an entry in a list, which is copied when it grows
    let bytes = (xml_bytes.saturating_mul(5) / 2).saturating_add(WORKING_MEMORY);
    let mut memory = Vec::<u8>::new();
    usize::try_from(bytes)
        .ok()
        .and_then(|bytes| memory.try_reserve_exact(bytes).ok())
        .ok_or_else(too_large)?;
    // Else the compiler may remove the allocation
    black_box(memory);
    Ok(())
}

impl Workbook {
    pub async fn download(url: &str, cx: &HostContext) -> Result<Self, Error> {
        let mut response = cx.http_stream(Request::get(url)).await?;
        if response.status != 200 {
            // Without the URL, which can be signed
            let status = response.status;
            return Err(Error::new(format!("downloading the file failed with HTTP {status}")));
        }
        let mut file = vec![];
        while let Some(piece) = response.next().await? {
            file.try_reserve(piece.len()).map_err(|_| too_large())?;
            file.extend_from_slice(&piece);
        }
        file.shrink_to_fit();
        Self::open(file)
    }

    fn open(file: Vec<u8>) -> Result<Self, Error> {
        let mut file = Cursor::new(file);
        // Opening the file loads its texts. Other errors of the archive are those of calamine, e.g. for encrypted files
        if let Ok(mut archive) = ZipArchive::new(&mut file) {
            let mut texts = 0;
            for entry in 0..archive.len() {
                if let Ok(entry) = archive.by_index_raw(entry)
                    && entry
                        .name()
                        .is_ok_and(|name| name.to_ascii_lowercase().ends_with(SHARED_STRINGS))
                {
                    texts = entry.size().max(texts);
                }
            }
            check_memory(texts)?;
        }
        file.set_position(0);
        Xlsx::new(file).map(Self).map_err(invalid)
    }

    /// The name of a worksheet: the one with this name, which like in Excel can differ in case, or the first one.
    pub fn sheet(&self, name: Option<&str>) -> Result<String, Error> {
        let sheets = self.0.sheets_metadata().iter();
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

    pub fn rows(&mut self, sheet: &str, range: Range) -> Result<Rows<'_>, Error> {
        let is_1904 = self.0.has_1904_epoch();
        let reader = self.0.worksheet_cells_reader(sheet).map_err(invalid)?;
        let format = |style: &calamine::Style| {
            let format = style.number_format.as_ref();
            NumberFormat::new(format.map_or("", |format| &format.format_code))
        };
        Ok(Rows {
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
            if cx.should_yield() {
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

//! The table function `read_xlsx(source, sheet, range, header)`: reads a worksheet of Excel files. The first argument is an
//! external source, so the host finds the files and reads them.
//!
//! Planning reads the sheet once, for the names and the types of the columns. Execution reads it again and emits the rows
//! while it parses them. docs/xlsx.md has the arguments and the types.

#![forbid(unsafe_code)]

mod columns;
mod file;
mod memory;
mod range;
mod value;
mod workbook;

use std::sync::Arc;

use dbdcx::Error;
use dbdcx::arrow_schema::SchemaRef;
use dbdcx::functions::{Context, Description, Function, HostContext, Metadata, Unit};
use dbdcx::runtime::external_sources::ExternalSource;
use dbdcx::serde::{Deserialize, Serialize};

use columns::{BatchBuilder, Column, Inference};
use range::Range;
use workbook::{Cells, Workbook};

/// The arguments of the call. All but the source can be missing or empty.
struct Arguments {
    /// At least one file
    files: Vec<ExternalSource>,
    /// The first worksheet by default
    sheet: Option<String>,
    range: Range,
    /// Whether the first row has the names of the columns; by default, whether it has only text
    header: Option<bool>,
}

/// What planning found out, for the execution.
#[derive(Deserialize, Serialize)]
#[serde(crate = "dbdcx::serde")]
struct Plan {
    /// The sheet of every file; None if it is the first one, with different names
    sheet: Option<String>,
    header: bool,
    /// The column of the sheet that the first output column is, from 0
    first_column: u32,
    columns: Vec<Column>,
    /// The rows without the header, an estimate for later executions
    rows: u64,
}

struct ReadXlsx;

/// Names the file in an error, unless the SDK did already.
fn in_file(file: &ExternalSource, error: Error) -> Error {
    match error.0.contains(&file.path) {
        true => error,
        false => Error::new(format!("{}: {error}", file.path)),
    }
}

impl Arguments {
    fn new(metadata: &Metadata) -> Result<Self, Error> {
        let count = metadata.root().arguments().map_or(0, |arguments| arguments.len());
        if count > 4 {
            return Err(Error::new(
                "read_xlsx has the arguments source, sheet, range and header",
            ));
        }
        let optional = |position: usize| match position < count {
            true => Ok(Some(metadata.string_argument(position)?).filter(|value| !value.is_empty())),
            false => Ok::<_, Error>(None),
        };
        let header = match optional(3)?.as_deref() {
            None => None,
            Some("true") => Some(true),
            Some("false") => Some(false),
            Some(other) => return Err(Error::new(format!("header is '{other}' instead of 'true' or 'false'"))),
        };
        let files = metadata.external_sources(0)?;
        if files.is_empty() {
            return Err(Error::new("there is no file to read"));
        }
        Ok(Self {
            files,
            sheet: optional(1)?,
            range: optional(2)?.map_or(Ok(Range::default()), |range| range.parse())?,
            header,
        })
    }
}

/// Reads the sheet of a file for the names and the types of the columns. The first file begins the inference.
async fn infer(
    inference: &mut Option<Inference>,
    file: &ExternalSource,
    arguments: &Arguments,
    cx: &HostContext,
) -> Result<String, Error> {
    let mut workbook = Workbook::open(file, cx).await?;
    let sheet = workbook.sheet(arguments.sheet.as_deref())?;
    let mut rows = workbook.rows(&sheet, arguments.range).await?;
    let mut cells = Cells::new();
    if !rows.next(&mut cells, cx).await? {
        return Err(Error::new(format!("sheet '{sheet}' has no values in the range")));
    }
    let inference = match inference {
        Some(inference) => {
            inference.add_file(&cells)?;
            inference
        }
        None => inference.insert(Inference::new(arguments.range, arguments.header, &cells)),
    };
    while rows.next(&mut cells, cx).await? {
        inference.add(&cells);
    }
    Ok(sheet)
}

impl Function for ReadXlsx {
    async fn describe_call(metadata: &Metadata, cx: &HostContext) -> Result<Description, Error> {
        let arguments = Arguments::new(metadata)?;
        let mut inference = None;
        let mut sheets = vec![];
        for file in &arguments.files {
            let sheet = infer(&mut inference, file, &arguments, cx).await;
            sheets.push(sheet.map_err(|error| in_file(file, error))?);
        }
        sheets.dedup();
        let sheet = sheets.pop().filter(|_| sheets.is_empty());
        let plan = inference.ok_or("there is no file to read")?.finish(sheet);
        let description = Description {
            progress: Unit::Rows,
            ..Description::from_schema(&columns::schema(&plan.columns))?
        };
        description.with_plan(&plan)
    }

    /// Reads the files one after the other, without tasks: a sheet is one compressed XML document, and the memory may only be
    /// enough for one file at a time.
    async fn run(metadata: &Metadata, cx: &mut Context) -> Result<(), Error> {
        let arguments = Arguments::new(metadata)?;
        let mut plan: Plan = metadata.plan()?;
        // With a sheet in the call, its name can still differ in case between the files
        plan.sheet = plan.sheet.or(arguments.sheet);
        cx.estimate(plan.rows);
        let schema = Arc::new(columns::schema(&plan.columns));
        for file in &arguments.files {
            let read = read(file, &plan, arguments.range, &schema, cx).await;
            read.map_err(|error| in_file(file, error))?;
        }
        Ok(())
    }
}

/// Emits the rows of the sheet of one file.
async fn read(
    file: &ExternalSource,
    plan: &Plan,
    range: Range,
    schema: &SchemaRef,
    cx: &mut Context,
) -> Result<(), Error> {
    let mut workbook = Workbook::open(file, cx).await?;
    let sheet = workbook.sheet(plan.sheet.as_deref())?;
    let mut rows = workbook.rows(&sheet, range).await?;
    let mut cells = Cells::new();
    if plan.header {
        rows.next(&mut cells, cx).await?;
        columns::check_header(plan, &cells)?;
    }
    let mut batch = BatchBuilder::new(plan, schema.clone());
    let mut more = true;
    while more {
        more = rows.next(&mut cells, cx).await?;
        if more {
            batch.add(&cells)?;
        }
        if batch.is_full() || !more {
            let output = batch.finish()?;
            if output.num_rows() > 0 {
                cx.emit_batch(&output).await?;
                cx.progress(output.num_rows() as u64);
            }
        }
    }
    Ok(())
}

dbdcx::export! {
    table "read_xlsx" => ReadXlsx,
}

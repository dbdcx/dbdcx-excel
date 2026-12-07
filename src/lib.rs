//! The table function `read_xlsx(url, sheet, range, header)`: reads a worksheet of an Excel file over HTTP.
//!
//! Planning downloads the file and reads the sheet once, for the names and the types of the columns. Execution downloads
//! it again and emits the rows while it parses them. docs/xlsx.md has the arguments and the types.

#![forbid(unsafe_code)]

mod columns;
mod range;
mod value;
mod workbook;

use std::sync::{Arc, Mutex, PoisonError};

use dbdcx::Error;
use dbdcx::arrow_schema::SchemaRef;
use dbdcx::functions::{
    BoxedWorkStep, Context, Description, Function, HostContext, Metadata, Morsel, StepOptions, Unit, WorkStep,
};
use serde::{Deserialize, Serialize};

use columns::{BatchBuilder, Column, Inference};
use range::Range;
use workbook::{Cells, Workbook};

/// The arguments of the call. All but the URL can be missing or empty.
struct Arguments {
    url: String,
    /// The first worksheet by default
    sheet: Option<String>,
    range: Range,
    /// Whether the first row has the names of the columns; by default, whether it has only text
    header: Option<bool>,
}

/// What planning found out, for the execution.
#[derive(Deserialize, Serialize)]
struct Plan {
    sheet: String,
    header: bool,
    /// The column of the sheet that the first output column is, from 0
    first_column: u32,
    columns: Vec<Column>,
    /// The rows without the header, an estimate for later executions
    rows: u64,
}

/// The function, and its only step.
struct ReadXlsx {
    plan: Plan,
    range: Range,
    schema: SchemaRef,
    /// The file until the only morsel takes it
    workbook: Mutex<Option<Workbook>>,
}

impl Arguments {
    fn new(metadata: &Metadata) -> Result<Self, Error> {
        let count = metadata.root().arguments().map_or(0, |arguments| arguments.len());
        if count > 4 {
            return Err(Error::new("read_xlsx has the arguments url, sheet, range and header"));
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
        Ok(Self {
            url: metadata.string_argument(0)?,
            sheet: optional(1)?,
            range: optional(2)?.map_or(Ok(Range::default()), |range| range.parse())?,
            header,
        })
    }
}

impl Function for ReadXlsx {
    async fn describe_call(metadata: &Metadata, cx: &HostContext) -> Result<Description, Error> {
        let arguments = Arguments::new(metadata)?;
        let mut workbook = Workbook::download(&arguments.url, cx).await?;
        let sheet = workbook.sheet(arguments.sheet.as_deref())?;
        let mut rows = workbook.rows(&sheet, arguments.range)?;
        let mut cells = Cells::new();
        if !rows.next(&mut cells, cx).await? {
            return Err(Error::new(format!("sheet '{sheet}' has no values in the range")));
        }
        let mut inference = Inference::new(arguments.range, arguments.header, &cells);
        while rows.next(&mut cells, cx).await? {
            inference.add(&cells);
        }
        let plan = inference.finish(sheet);
        let plan_data = serde_json::to_vec(&plan).map_err(|e| Error::new(e.to_string()))?;
        Ok(Description {
            plan_data: Some(plan_data),
            ..Description::from_schema(&columns::schema(&plan.columns))?
        })
    }

    async fn prepare_executor(metadata: &Metadata, cx: &HostContext) -> Result<Self, Error> {
        let arguments = Arguments::new(metadata)?;
        let plan = metadata.plan_data().ok_or("the call was not planned")?;
        let plan: Plan = serde_json::from_slice(plan).map_err(|e| Error::new(e.to_string()))?;
        let workbook = Workbook::download(&arguments.url, cx).await?;
        Ok(Self {
            range: arguments.range,
            schema: Arc::new(columns::schema(&plan.columns)),
            plan,
            workbook: Mutex::new(Some(workbook)),
        })
    }

    async fn begin_work(self, _: &HostContext) -> Result<Option<BoxedWorkStep>, Error> {
        Ok(Some(self.boxed()))
    }
}

impl WorkStep for ReadXlsx {
    type LocalState = ();

    /// Serial: a sheet is one compressed XML document.
    fn options(&self) -> StepOptions {
        StepOptions::new("read")
            .serial()
            .unit(Unit::Rows)
            .estimate(self.plan.rows)
    }

    /// Reads the whole sheet.
    async fn work(&self, _: &mut (), cx: &mut Context) -> Result<Morsel, Error> {
        let workbook = self.workbook.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(mut workbook) = workbook else {
            return Ok(Morsel::Done);
        };
        let plan = &self.plan;
        let mut rows = workbook.rows(&plan.sheet, self.range)?;
        let mut cells = Cells::new();
        if plan.header {
            rows.next(&mut cells, cx).await?;
            columns::check_header(plan, &cells)?;
        }
        let mut batch = BatchBuilder::new(plan, self.schema.clone());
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
        Ok(Morsel::Done)
    }
}

dbdcx::export! {
    table "read_xlsx" => ReadXlsx,
}

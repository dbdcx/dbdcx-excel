//! The columns of the output: their names and types from the cells, and batches of their values.

use std::collections::HashSet;
use std::sync::Arc;

use dbdcx::Error;
use dbdcx::arrow_array::builder::{
    BooleanBuilder, Date32Builder, Float64Builder, IntervalMonthDayNanoBuilder, StringBuilder,
    Time64MicrosecondBuilder, TimestampMicrosecondBuilder,
};
use dbdcx::arrow_array::types::IntervalMonthDayNano;
use dbdcx::arrow_array::{ArrayRef, RecordBatch};
use dbdcx::arrow_schema::{DataType, Field, IntervalUnit, Schema, SchemaRef, TimeUnit};
use dbdcx::serde::{Deserialize, Serialize};

use crate::Plan;
use crate::range::{Range, column_letters};
use crate::value::Value;
use crate::workbook::Cells;

/// The bytes of a batch, about. An output must not exceed 16 MiB, and a sheet can have 16,384 columns.
const BATCH_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(crate = "dbdcx::serde")]
pub enum ColumnType {
    Bool,
    Double,
    Varchar,
    Date,
    Time,
    Timestamp,
    Interval,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(crate = "dbdcx::serde")]
pub struct Column {
    name: String,
    column_type: ColumnType,
}

impl ColumnType {
    fn of(value: &Value) -> Option<Self> {
        Some(match value {
            Value::Null => return None,
            Value::Bool(_) => Self::Bool,
            Value::Number(_) => Self::Double,
            Value::Text(_) => Self::Varchar,
            Value::Date(_) => Self::Date,
            Value::Time(_) => Self::Time,
            Value::Timestamp(_) => Self::Timestamp,
            Value::Duration(_) => Self::Interval,
        })
    }

    /// The type of a column with values of both types.
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            _ if self == other => self,
            (Self::Date, Self::Timestamp) | (Self::Timestamp, Self::Date) => Self::Timestamp,
            _ => Self::Varchar,
        }
    }

    fn data_type(self) -> DataType {
        match self {
            Self::Bool => DataType::Boolean,
            Self::Double => DataType::Float64,
            Self::Varchar => DataType::Utf8,
            Self::Date => DataType::Date32,
            Self::Time => DataType::Time64(TimeUnit::Microsecond),
            Self::Timestamp => DataType::Timestamp(TimeUnit::Microsecond, None),
            Self::Interval => DataType::Interval(IntervalUnit::MonthDayNano),
        }
    }
}

pub fn schema(columns: &[Column]) -> Schema {
    let field = |column: &Column| Field::new(&column.name, column.column_type.data_type(), true);
    Schema::new(columns.iter().map(field).collect::<Vec<_>>())
}

/// The names of `count` columns from `first`: the text of the header, or the letters of the column. Later columns with
/// the same name get a number.
fn names(header: &[(u32, String)], first: u32, count: usize) -> Vec<String> {
    let mut names: Vec<_> = (first..).take(count).map(column_letters).collect();
    for (column, text) in header {
        let name = column
            .checked_sub(first)
            .and_then(|index| names.get_mut(index as usize));
        if let Some(name) = name {
            name.clone_from(text);
        }
    }
    let mut used = HashSet::new();
    for name in &mut names {
        let original = name.clone();
        let mut number = 0;
        while !used.insert(name.clone()) {
            number += 1;
            *name = format!("{original}_{number}");
        }
    }
    names
}

fn header_texts(cells: &Cells) -> Vec<(u32, String)> {
    let values = cells.values.iter();
    values.map(|(column, value)| (*column, value.to_string())).collect()
}

/// Finds the columns of the sheets. It sees every row, so no value of the files can contradict the types.
pub struct Inference {
    range: Range,
    /// The texts of the first row, if it is the header
    header: Option<Vec<(u32, String)>>,
    /// The first column with a value
    first: u32,
    /// By the column of the sheet up to the last one with a value
    types: Vec<Option<ColumnType>>,
    rows: u64,
}

impl Inference {
    /// Begins with the first row. Unless the caller knows it, the row is the header if it has only text.
    pub fn new(range: Range, header: Option<bool>, first_row: &Cells) -> Self {
        let is_text = |(_, value): &(u32, Value)| matches!(value, Value::Text(_));
        let is_header = header.unwrap_or_else(|| first_row.values.iter().all(is_text));
        let mut inference = Self {
            range,
            header: is_header.then(|| header_texts(first_row)),
            first: u32::MAX,
            types: vec![],
            rows: 0,
        };
        if is_header {
            first_row
                .values
                .iter()
                .for_each(|(column, _)| inference.extend(*column));
        } else {
            inference.add(first_row);
        }
        inference
    }

    /// Adds the first row of another file, which must have the same header.
    pub fn add_file(&mut self, first_row: &Cells) -> Result<(), Error> {
        match &self.header {
            Some(header) if *header != header_texts(first_row) => {
                Err(Error::new("the file has other column names than the first one"))
            }
            Some(_) => Ok(()),
            None => {
                self.add(first_row);
                Ok(())
            }
        }
    }

    fn extend(&mut self, column: u32) {
        self.first = self.first.min(column);
        if self.types.len() <= column as usize {
            self.types.resize(column as usize + 1, None);
        }
    }

    pub fn add(&mut self, cells: &Cells) {
        self.rows += 1;
        for (column, value) in &cells.values {
            self.extend(*column);
            let merged = &mut self.types[*column as usize];
            *merged = match (*merged, ColumnType::of(value)) {
                (Some(known), Some(new)) => Some(known.merge(new)),
                (known, new) => known.or(new),
            };
        }
    }

    /// The columns of the range; where it is open, up to the first and the last one with a value. Columns without values
    /// are Varchar.
    pub fn finish(self, sheet: Option<String>) -> Plan {
        let first = self.range.columns.0.unwrap_or(self.first);
        let end = self.range.columns.1.map_or(self.types.len() as u32, |last| last + 1);
        let names = names(
            self.header.as_deref().unwrap_or_default(),
            first,
            (end - first) as usize,
        );
        let column = |(name, column): (String, u32)| Column {
            name,
            column_type: self
                .types
                .get(column as usize)
                .copied()
                .flatten()
                .unwrap_or(ColumnType::Varchar),
        };
        Plan {
            sheet,
            header: self.header.is_some(),
            first_column: first,
            columns: names.into_iter().zip(first..).map(column).collect(),
            rows: self.rows,
        }
    }
}

fn changed(what: &str) -> Error {
    Error::new(format!("the file changed since the query was planned: {what}"))
}

/// Fails if the header has other names than when the query was planned.
pub fn check_header(plan: &Plan, cells: &Cells) -> Result<(), Error> {
    let names = names(&header_texts(cells), plan.first_column, plan.columns.len());
    let planned = plan.columns.iter().map(|column| &column.name);
    let last = plan.first_column + plan.columns.len() as u32;
    let inside = |(column, _): &(u32, Value)| (plan.first_column..last).contains(column);
    if names.iter().ne(planned) || !cells.values.iter().all(inside) {
        return Err(changed("it has other column names"));
    }
    Ok(())
}

enum Builder {
    Bool(BooleanBuilder),
    Double(Float64Builder),
    Varchar(StringBuilder),
    Date(Date32Builder),
    Time(Time64MicrosecondBuilder),
    Timestamp(TimestampMicrosecondBuilder),
    Interval(IntervalMonthDayNanoBuilder),
}

impl Builder {
    /// Without the default capacity of 1024 values: a sheet can have 16,384 columns.
    fn new(column_type: ColumnType) -> Self {
        match column_type {
            ColumnType::Bool => Self::Bool(BooleanBuilder::with_capacity(0)),
            ColumnType::Double => Self::Double(Float64Builder::with_capacity(0)),
            ColumnType::Varchar => Self::Varchar(StringBuilder::with_capacity(0, 0)),
            ColumnType::Date => Self::Date(Date32Builder::with_capacity(0)),
            ColumnType::Time => Self::Time(Time64MicrosecondBuilder::with_capacity(0)),
            ColumnType::Timestamp => Self::Timestamp(TimestampMicrosecondBuilder::with_capacity(0)),
            ColumnType::Interval => Self::Interval(IntervalMonthDayNanoBuilder::with_capacity(0)),
        }
    }

    /// Adds a value and returns the bytes of its text; None if the column has another type.
    fn append(&mut self, value: &Value) -> Option<usize> {
        match (self, value) {
            (Self::Bool(builder), Value::Bool(value)) => builder.append_value(*value),
            (Self::Double(builder), Value::Number(value)) => builder.append_value(*value),
            (Self::Varchar(builder), Value::Text(text)) => {
                builder.append_value(text);
                return Some(text.len());
            }
            (Self::Varchar(builder), value) => {
                let text = value.to_string();
                builder.append_value(&text);
                return Some(text.len());
            }
            (Self::Date(builder), Value::Date(days)) => builder.append_value(*days),
            (Self::Time(builder), Value::Time(microseconds)) => builder.append_value(*microseconds),
            (Self::Timestamp(builder), Value::Timestamp(microseconds)) => builder.append_value(*microseconds),
            (Self::Timestamp(builder), Value::Date(days)) => {
                builder.append_value(i64::from(*days) * 86_400_000_000);
            }
            (Self::Interval(builder), Value::Duration(microseconds)) => {
                builder.append_value(IntervalMonthDayNano::new(0, 0, *microseconds * 1000));
            }
            _ => return None,
        }
        Some(0)
    }

    fn append_null(&mut self) {
        match self {
            Self::Bool(builder) => builder.append_null(),
            Self::Double(builder) => builder.append_null(),
            Self::Varchar(builder) => builder.append_null(),
            Self::Date(builder) => builder.append_null(),
            Self::Time(builder) => builder.append_null(),
            Self::Timestamp(builder) => builder.append_null(),
            Self::Interval(builder) => builder.append_null(),
        }
    }

    fn finish(&mut self) -> ArrayRef {
        match self {
            Self::Bool(builder) => Arc::new(builder.finish()),
            Self::Double(builder) => Arc::new(builder.finish()),
            Self::Varchar(builder) => Arc::new(builder.finish()),
            Self::Date(builder) => Arc::new(builder.finish()),
            Self::Time(builder) => Arc::new(builder.finish()),
            Self::Timestamp(builder) => Arc::new(builder.finish()),
            Self::Interval(builder) => Arc::new(builder.finish()),
        }
    }
}

/// Collects rows into batches of the planned columns.
pub struct BatchBuilder {
    schema: SchemaRef,
    first_column: u32,
    builders: Vec<Builder>,
    bytes: usize,
}

impl BatchBuilder {
    pub fn new(plan: &Plan, schema: SchemaRef) -> Self {
        let columns = plan.columns.iter();
        Self {
            schema,
            first_column: plan.first_column,
            builders: columns.map(|column| Builder::new(column.column_type)).collect(),
            bytes: 0,
        }
    }

    /// Adds a row; columns without a cell are NULL.
    pub fn add(&mut self, cells: &Cells) -> Result<(), Error> {
        let mut values = cells.values.iter().peekable();
        for (column, builder) in (self.first_column..).zip(&mut self.builders) {
            let Some((_, value)) = values.next_if(|(c, _)| *c == column) else {
                builder.append_null();
                continue;
            };
            let text_bytes = builder.append(value).ok_or_else(|| {
                let cell = format!("{}{}", column_letters(column), cells.row + 1);
                changed(&format!("cell {cell} does not have the type of its column"))
            })?;
            self.bytes += text_bytes;
        }
        if let Some((column, _)) = values.next() {
            let cell = format!("{}{}", column_letters(*column), cells.row + 1);
            return Err(changed(&format!("cell {cell} is in no column")));
        }
        self.bytes += 8 * self.builders.len();
        Ok(())
    }

    pub fn is_full(&self) -> bool {
        self.bytes >= BATCH_BYTES
    }

    /// The rows since the last batch, possibly none.
    pub fn finish(&mut self) -> Result<RecordBatch, Error> {
        self.bytes = 0;
        let arrays = self.builders.iter_mut().map(Builder::finish).collect();
        RecordBatch::try_new(self.schema.clone(), arrays).map_err(|e| Error::new(e.to_string()))
    }
}

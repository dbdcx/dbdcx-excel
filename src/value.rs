//! The values of cells. Excel stores dates and times as numbers; only the number format of a cell tells them apart.

use std::borrow::Cow;
use std::fmt::{self, Display, Formatter};

use calamine::DataRef;
use dbdcx::arrow_array::temporal_conversions::{date32_to_datetime, time64us_to_time, timestamp_us_to_datetime};

const DAY_MILLISECONDS: f64 = 86_400_000.0;
/// 1970-01-01 as a number
const UNIX_EPOCH: i64 = 25_569;
/// The numbers of files that count from 1904 are smaller by this
const DAYS_TO_1904: i64 = 1_462;
/// The day after 9999-12-31, the last day of Excel
const MAX_DATE: f64 = 2_958_466.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Value<'a> {
    /// Also empty text and errors like #N/A
    Null,
    Bool(bool),
    Number(f64),
    Text(Cow<'a, str>),
    /// Days since 1970-01-01
    Date(i32),
    /// Microseconds since midnight
    Time(i64),
    /// Microseconds since 1970-01-01
    Timestamp(i64),
    /// Microseconds, e.g. of the format `[h]:mm`
    Duration(i64),
}

/// What the number format shows of a date.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NumberFormat {
    #[default]
    Date,
    Time,
    DateAndTime,
}

impl NumberFormat {
    /// The parts in the first section of the format, e.g. `yyyy-mm-dd;@`. `m` is the month, or the minute next to hours or
    /// seconds.
    pub fn new(code: &str) -> Self {
        let (mut date, mut time) = (false, false);
        let mut chars = code.chars();
        while let Some(c) = chars.next() {
            match c.to_ascii_lowercase() {
                // Literals, and widths of them
                '\\' | '_' | '*' => drop(chars.next()),
                '"' => drop(chars.find(|c| *c == '"')),
                // Locales and colors
                '[' => drop(chars.find(|c| *c == ']')),
                ';' => break,
                'y' | 'd' | 'e' | 'g' => date = true,
                'h' | 's' => time = true,
                _ => (),
            }
        }
        match (date, time) {
            (true, true) => Self::DateAndTime,
            (false, true) => Self::Time,
            _ => Self::Date,
        }
    }
}

impl<'a> Value<'a> {
    /// The value of a cell. The format matters only for dates.
    pub fn new(data: &DataRef<'a>, format: NumberFormat, is_1904: bool) -> Self {
        match data {
            DataRef::Empty | DataRef::Error(_) => Self::Null,
            DataRef::Bool(value) => Self::Bool(*value),
            DataRef::Int(value) => Self::Number(*value as f64),
            DataRef::Float(value) => Self::Number(*value),
            DataRef::SharedString(text) => Self::text(Cow::Borrowed(text)),
            DataRef::String(text) | DataRef::DateTimeIso(text) | DataRef::DurationIso(text) => {
                Self::text(Cow::Owned(text.clone()))
            }
            DataRef::DateTime(value) if value.is_duration() => Self::duration(value.as_f64()),
            DataRef::DateTime(value) => Self::date(value.as_f64(), format, is_1904),
        }
    }

    fn text(text: Cow<'a, str>) -> Self {
        if text.is_empty() { Self::Null } else { Self::Text(text) }
    }

    fn duration(days: f64) -> Self {
        // Nanoseconds of an interval end at 292 years
        if days.abs() > 100_000.0 {
            return Self::Number(days);
        }
        Self::Duration((days * DAY_MILLISECONDS).round() as i64 * 1000)
    }

    /// A number as a date, or the number if it is none. A date with a time is a timestamp, even if the format shows only a
    /// part of it.
    fn date(number: f64, format: NumberFormat, is_1904: bool) -> Self {
        if !(0.0..MAX_DATE).contains(&number) {
            return Self::Number(number);
        }
        // Excel has milliseconds
        let milliseconds = (number.fract() * DAY_MILLISECONDS).round() as i64;
        if format == NumberFormat::Time && number < 1.0 {
            return Self::Time(milliseconds.min(DAY_MILLISECONDS as i64 - 1) * 1000);
        }
        let mut days = number.trunc() as i64 - UNIX_EPOCH;
        if is_1904 {
            days += DAYS_TO_1904;
        } else if number < 60.0 {
            // Excel has a 1900-02-29, number 60, so the days before it count from one day later
            days += 1;
        }
        if format == NumberFormat::Date && milliseconds == 0 {
            return Self::Date(days as i32);
        }
        Self::Timestamp((days * DAY_MILLISECONDS as i64 + milliseconds) * 1000)
    }
}

/// The value as text, for columns of several types.
impl Display for Value<'_> {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            Self::Null => Ok(()),
            Self::Bool(value) => write!(f, "{value}"),
            Self::Number(value) => write!(f, "{value}"),
            Self::Text(text) => f.write_str(text),
            Self::Date(days) => match date32_to_datetime(*days) {
                Some(date) => write!(f, "{}", date.date()),
                None => Err(fmt::Error),
            },
            Self::Time(microseconds) => match time64us_to_time(*microseconds) {
                Some(time) => write!(f, "{time}"),
                None => Err(fmt::Error),
            },
            Self::Timestamp(microseconds) => match timestamp_us_to_datetime(*microseconds) {
                Some(timestamp) => write!(f, "{timestamp}"),
                None => Err(fmt::Error),
            },
            Self::Duration(microseconds) => {
                let sign = if *microseconds < 0 { "-" } else { "" };
                let milliseconds = microseconds.unsigned_abs() / 1000;
                let (seconds, milliseconds) = (milliseconds / 1000, milliseconds % 1000);
                write!(
                    f,
                    "{sign}{}:{:02}:{:02}",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                )?;
                match milliseconds {
                    0 => Ok(()),
                    _ => write!(f, ".{milliseconds:03}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_show_dates_or_times() {
        let cases = [
            ("yyyy-mm-dd;@", NumberFormat::Date),
            ("mmm", NumberFormat::Date),
            ("[$-409]mmm\\-yy", NumberFormat::Date),
            ("d\" days\"", NumberFormat::Date),
            ("h:mm AM/PM", NumberFormat::Time),
            ("mm:ss.0", NumberFormat::Time),
            ("m/d/yy h:mm", NumberFormat::DateAndTime),
        ];
        for (code, expected) in cases {
            assert_eq!(NumberFormat::new(code), expected, "{code}");
        }
    }

    #[test]
    fn numbers_are_dates() {
        let text = |number, format, is_1904| Value::date(number, format, is_1904).to_string();
        let cases = [
            // The wrong leap year of Excel
            (1.0, "1900-01-01"),
            (59.0, "1900-02-28"),
            (61.0, "1900-03-01"),
            (25_569.0, "1970-01-01"),
            (45_000.5, "2023-03-15 12:00:00"),
            (2_958_465.0, "9999-12-31"),
            // Not dates
            (2_958_466.0, "2958466"),
            (-1.5, "-1.5"),
        ];
        for (number, expected) in cases {
            assert_eq!(text(number, NumberFormat::Date, false), expected);
        }
        assert_eq!(text(0.0, NumberFormat::Date, true), "1904-01-01");
        assert_eq!(text(0.25, NumberFormat::Time, false), "06:00:00");
        assert_eq!(text(1.0 - 1e-12, NumberFormat::Time, false), "23:59:59.999");
        assert_eq!(text(45_000.25, NumberFormat::Time, false), "2023-03-15 06:00:00");
        assert_eq!(text(45_000.0, NumberFormat::DateAndTime, false), "2023-03-15 00:00:00");
        // Rounds up to the next day
        assert_eq!(
            text(45_001.0 - 1e-10, NumberFormat::DateAndTime, false),
            "2023-03-16 00:00:00"
        );
    }

    #[test]
    fn durations_can_exceed_a_day() {
        assert_eq!(Value::duration(1.5).to_string(), "36:00:00");
        assert_eq!(Value::duration(-0.000_011_574_074_074).to_string(), "-0:00:01");
    }
}

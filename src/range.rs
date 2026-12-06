//! Ranges of cells in the notation of Excel: `B2:F100`, `B:F`, `2:100`, `B2:F` and `B2`.

use std::str::FromStr;

use dbdcx::Error;

/// The limits of a sheet.
const MAX_ROWS: u32 = 1_048_576;
const MAX_COLUMNS: u32 = 16_384;

/// The first and the last row and column, from 0; None where the range is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Range {
    pub rows: (Option<u32>, Option<u32>),
    pub columns: (Option<u32>, Option<u32>),
}

impl Range {
    pub fn contains_column(&self, column: u32) -> bool {
        let (first, last) = self.columns;
        first.is_none_or(|first| column >= first) && last.is_none_or(|last| column <= last)
    }
}

impl FromStr for Range {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let corners = match text.split_once(':') {
            Some((first, last)) => corner(first).zip(corner(last)),
            None => corner(text)
                .filter(|(row, column)| row.is_some() && column.is_some())
                .map(|c| (c, c)),
        };
        corners
            .map(|((first_row, first_column), (last_row, last_column))| Self {
                rows: (first_row, last_row),
                columns: (first_column, last_column),
            })
            .filter(|range| {
                let ordered = |(first, last): (Option<u32>, Option<u32>)| {
                    first.zip(last).is_none_or(|(first, last)| first <= last)
                };
                ordered(range.rows) && ordered(range.columns)
            })
            .ok_or_else(|| Error::new(format!("'{text}' is not a range like B2:F100, B:F or 2:100")))
    }
}

/// The row and the column of a corner like `B2`, `B` or `2`.
fn corner(text: &str) -> Option<(Option<u32>, Option<u32>)> {
    let digits = text.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(text.len());
    let (letters, digits) = text.split_at(digits);
    // More could overflow
    if text.is_empty() || letters.len() > 3 || !digits.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let column = letters.bytes().fold(0, |column, letter| {
        column * 26 + u32::from(letter.to_ascii_uppercase() - b'A') + 1
    });
    let row = match digits {
        "" => 0,
        digits => digits.parse().ok().filter(|row| (1..=MAX_ROWS).contains(row))?,
    };
    (column <= MAX_COLUMNS).then(|| (row.checked_sub(1), column.checked_sub(1)))
}

/// The letters of a column.
pub fn column_letters(mut column: u32) -> String {
    let mut letters = vec![];
    loop {
        letters.insert(0, char::from(b'A' + (column % 26) as u8));
        if column < 26 {
            return letters.into_iter().collect();
        }
        column = column / 26 - 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_can_be_open() {
        let range = |rows, columns| Range { rows, columns };
        let cases = [
            ("B2:F100", range((Some(1), Some(99)), (Some(1), Some(5)))),
            ("b2:f", range((Some(1), None), (Some(1), Some(5)))),
            ("B:AA", range((None, None), (Some(1), Some(26)))),
            ("2:100", range((Some(1), Some(99)), (None, None))),
            (
                "XFD1048576",
                range((Some(1_048_575), Some(1_048_575)), (Some(16_383), Some(16_383))),
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(text.parse::<Range>().unwrap(), expected, "{text}");
        }
    }

    #[test]
    fn other_texts_are_errors() {
        for text in [
            "",
            ":",
            "A",
            "1",
            "A1:",
            "A0",
            "2A",
            "C1:B2",
            "A3:A2",
            "XFE1",
            "A1048577",
            "A1:B2:C3",
            "Ä1",
            "A-1",
            "ZZZZZZZZ1",
        ] {
            assert!(text.parse::<Range>().is_err(), "{text}");
        }
    }

    #[test]
    fn columns_have_letters() {
        for (column, letters) in [
            (0, "A"),
            (25, "Z"),
            (26, "AA"),
            (701, "ZZ"),
            (702, "AAA"),
            (16_383, "XFD"),
        ] {
            assert_eq!(column_letters(column), letters);
        }
    }
}

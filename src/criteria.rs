//! Turns `search` inputs into standard IMAP `UID SEARCH` criteria.
//!
//! Every search term is sent as a length-prefixed literal (`{n}` then the bytes), so a term
//! can never be read as IMAP syntax and needs no escaping. `CHARSET UTF-8` is added only when
//! a term is non-ASCII.

use crate::tools::{BrokerError, SearchInput};

#[derive(Debug, PartialEq, Eq)]
enum Part {
    Atom(String),
    Text(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Criteria {
    parts: Vec<Part>,
    needs_utf8: bool,
}

impl Criteria {
    /// Validates the inputs. Empty terms count as absent.
    pub fn build(input: &SearchInput) -> Result<Self, BrokerError> {
        let mut parts = Vec::new();
        for (key, value) in [
            ("FROM", &input.from),
            ("SUBJECT", &input.subject),
            ("TEXT", &input.text),
        ] {
            let Some(value) = value.as_deref().filter(|v| !v.is_empty()) else {
                continue;
            };
            if value.chars().any(char::is_control) {
                return Err(BrokerError::InvalidInput(
                    "search terms must not contain control characters",
                ));
            }
            parts.push(Part::Atom(key.into()));
            parts.push(Part::Text(value.into()));
        }
        if let Some(since) = input.since.as_deref().filter(|v| !v.is_empty()) {
            let date = parse_date(since).ok_or(BrokerError::InvalidInput(
                "since must be a date in YYYY-MM-DD form",
            ))?;
            parts.push(Part::Atom(format!("SINCE {date}")));
        }
        if let Some(before) = input.before.as_deref().filter(|v| !v.is_empty()) {
            let date = parse_date(before).ok_or(BrokerError::InvalidInput(
                "before must be a date in YYYY-MM-DD form",
            ))?;
            parts.push(Part::Atom(format!("BEFORE {date}")));
        }
        if input.unread_only == Some(true) {
            parts.push(Part::Atom("UNSEEN".into()));
        }
        let needs_utf8 = parts
            .iter()
            .any(|p| matches!(p, Part::Text(t) if !t.is_ascii()));
        Ok(Self { parts, needs_utf8 })
    }

    /// The command split at each literal: after sending one line, the client waits for the
    /// server's `+` before sending the next. The first line always starts with `UID SEARCH `.
    pub fn to_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut current = String::from("UID SEARCH");
        if self.needs_utf8 {
            current.push_str(" CHARSET UTF-8");
        }
        if self.parts.is_empty() {
            current.push_str(" ALL");
        }
        for part in &self.parts {
            match part {
                Part::Atom(atom) => {
                    current.push(' ');
                    current.push_str(atom);
                }
                Part::Text(text) => {
                    current.push_str(&format!(" {{{}}}", text.len()));
                    lines.push(std::mem::replace(&mut current, text.clone()));
                }
            }
        }
        lines.push(current);
        lines
    }
}

/// `YYYY-MM-DD` to the IMAP date form `D-Mon-YYYY`, or `None` if it is not a real date.
pub fn parse_date(input: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let bytes = input.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        let digits = &input[range];
        digits
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| digits.parse().ok())?
    };
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if year == 0 || day == 0 || day > days_in_month {
        return None;
    }
    Some(format!("{day}-{}-{year:04}", MONTHS[month as usize - 1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(input: SearchInput) -> Vec<String> {
        Criteria::build(&input).unwrap().to_lines()
    }

    #[test]
    fn no_criteria_searches_all() {
        assert_eq!(lines(SearchInput::default()), ["UID SEARCH ALL"]);
        let blank = SearchInput {
            from: Some(String::new()),
            ..Default::default()
        };
        assert_eq!(lines(blank), ["UID SEARCH ALL"]);
    }

    #[test]
    fn quotes_and_backslashes_go_verbatim_in_a_literal() {
        let input = SearchInput {
            from: Some(r#"a"b\c"#.into()),
            ..Default::default()
        };
        assert_eq!(lines(input), ["UID SEARCH FROM {5}", r#"a"b\c"#]);
    }

    #[test]
    fn non_ascii_adds_charset_and_counts_bytes() {
        let input = SearchInput {
            subject: Some("Café ☕".into()),
            ..Default::default()
        };
        assert_eq!(
            lines(input),
            ["UID SEARCH CHARSET UTF-8 SUBJECT {9}", "Café ☕"]
        );
    }

    #[test]
    fn control_characters_are_rejected() {
        for bad in ["a\r\nA1 DELETE INBOX", "nul\0", "tab\t"] {
            let input = SearchInput {
                text: Some(bad.into()),
                ..Default::default()
            };
            assert!(matches!(
                Criteria::build(&input),
                Err(BrokerError::InvalidInput(_))
            ));
        }
    }

    #[test]
    fn dates_are_validated_and_rendered() {
        assert_eq!(parse_date("2026-03-05").as_deref(), Some("5-Mar-2026"));
        assert_eq!(parse_date("2028-02-29").as_deref(), Some("29-Feb-2028"));
        assert_eq!(parse_date("2026-12-31").as_deref(), Some("31-Dec-2026"));
        for bad in [
            "2026-02-29",
            "2026-02-30",
            "2026-13-01",
            "2026-00-10",
            "05/03/2026",
            "2026-3-5",
            "+026-03-05",
            "",
        ] {
            assert_eq!(parse_date(bad), None, "{bad}");
        }
        let input = SearchInput {
            since: Some("2026-02-30".into()),
            ..Default::default()
        };
        assert_eq!(
            Criteria::build(&input),
            Err(BrokerError::InvalidInput(
                "since must be a date in YYYY-MM-DD form"
            ))
        );
    }

    #[test]
    fn all_fields_together() {
        let input = SearchInput {
            from: Some("Café".into()),
            subject: Some("foo".into()),
            text: Some("bar baz".into()),
            since: Some("2026-01-02".into()),
            before: Some("2026-02-01".into()),
            unread_only: Some(true),
            ..Default::default()
        };
        assert_eq!(
            lines(input),
            [
                "UID SEARCH CHARSET UTF-8 FROM {5}",
                "Café SUBJECT {3}",
                "foo TEXT {7}",
                "bar baz SINCE 2-Jan-2026 BEFORE 1-Feb-2026 UNSEEN",
            ]
        );
    }

    #[test]
    fn first_line_is_always_uid_search() {
        let inputs = [
            SearchInput::default(),
            SearchInput {
                unread_only: Some(true),
                ..Default::default()
            },
            SearchInput {
                text: Some("x".into()),
                ..Default::default()
            },
            SearchInput {
                subject: Some("ü".into()),
                before: Some("2026-01-01".into()),
                ..Default::default()
            },
        ];
        for input in inputs {
            assert!(lines(input)[0].starts_with("UID SEARCH "));
        }
    }
}

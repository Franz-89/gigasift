//! How sizes, dates, paths and results are written.

use std::path::Path;

use gigasift_app::display::{display_name, spell_name};
pub use gigasift_app::display::{printable, size};
use gigasift_app::text::{Locale, format_date};
use gigasift_win::display::local_date;
pub use gigasift_win::display::{disk, joined};
use serde_json::{Value, json};

/// The version of the JSON that the commands print.
const FORMAT: u32 = 1;

/// A path for JSON, as those of a scan are written: see [`spell_name`].
pub fn spelled(path: &Path) -> String {
    spell_name(path.as_os_str().as_encoded_bytes())
}

/// A path for the terminal.
pub fn path(path: &Path) -> String {
    display_name(path.as_os_str().as_encoded_bytes())
}

/// The local date and time of a moment in Unix seconds, or `-` if it has none.
pub fn date(unix_seconds: i64) -> String {
    match local_date(unix_seconds) {
        Some(local) => format_date(Locale::En, Some(local)),
        None => "-".to_owned(),
    }
}

/// What every command prints as JSON: an object of `fields`, the format and the command.
pub fn envelope<'a>(command: &str, fields: impl IntoIterator<Item = (&'a str, Value)>) -> Value {
    let head = [("format", json!(FORMAT)), ("command", json!(command))];
    let all = fields.into_iter().chain(head);
    Value::Object(all.map(|(name, value)| (name.to_string(), value)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_that_cannot_be_said_is_left_out() {
        for seconds in [i64::MIN, -11_644_473_601, i64::MAX / 2, i64::MAX] {
            assert_eq!(date(seconds), "-", "{seconds}");
        }
    }

    #[test]
    fn local_dates_have_one_shape() {
        let text = date(1_798_553_105);

        let shape: String = text
            .chars()
            .map(|c| if c.is_ascii_digit() { '9' } else { c })
            .collect();
        assert_eq!(shape, "9999-99-99 99:99", "{text}");
    }

    #[test]
    fn control_characters_in_paths_are_not_printed() {
        assert_eq!(path(Path::new("C:\\a\u{9b}b")), "C:\\a<U+009B>b");
    }

    #[test]
    fn every_result_names_its_format_and_command() {
        let value = envelope("volumes", [("volumes", json!([]))]);

        assert_eq!(
            value,
            json!({ "format": 1, "command": "volumes", "volumes": [] })
        );
    }

    #[test]
    fn a_typed_path_is_spelled_as_it_was_typed() {
        // What was typed is told as it was typed.
        assert_eq!(spelled(Path::new(r"D:\old.\a")), r"D:\old.\a");
    }
}

//! How sizes, dates, paths and results are written.

use std::path::{Component, Path, Prefix};

use serde_json::{Value, json};
use unhoard_win::locate::loses_a_name;
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx,
};

/// The version of the JSON that the commands print.
const FORMAT: u32 = 1;

/// Names come from the disk: control characters must not reach the terminal. They are shown by
/// their number, as are those that cannot be seen or that turn the direction of the text, so that
/// no two names look the same by them. No name on Windows has a `<` of its own.
pub fn printable(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    // The last one that is not a mere variant of the one before it.
    let mut base = None;
    while let Some(c) = chars.next() {
        let joins = c == '\u{200d}'
            && base.is_some_and(is_pictured)
            && chars.peek().copied().is_some_and(is_pictured);
        if !matches!(c, '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}') {
            base = Some(c);
        }
        if (c.is_control() || is_unseen(c)) && !joins {
            shown.push_str(&numbered(u32::from(c)));
        } else {
            shown.push(c);
        }
    }
    shown
}

fn numbered(c: u32) -> String {
    format!("<U+{c:04X}>")
}

/// Whether `c` leaves no trace on the screen of its own, or looks like a plain space.
fn is_unseen(c: char) -> bool {
    // The wide space of Chinese and Japanese text is seen as what it is, and a path copied
    // without its no-break spaces would name nothing.
    let space = c.is_whitespace() && !matches!(c, ' ' | '\u{3000}' | '\u{a0}' | '\u{202f}');
    space
        || matches!(
            c,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0e}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

/// Whether an emoji joiner can hold `c` to another: the blocks of the pictures.
fn is_pictured(c: char) -> bool {
    matches!(c, '\u{2194}'..='\u{2bff}' | '\u{1f000}'..='\u{1faff}')
}

/// What Windows gives as a name, in WTF-8. Half of a surrogate pair, which a name can have but
/// text cannot, is written by its number, as [`printable`] does.
fn text(name: &[u8]) -> String {
    let mut text = String::with_capacity(name.len());
    let mut rest = name;
    while !rest.is_empty() {
        let valid = match str::from_utf8(rest) {
            Ok(_) => rest.len(),
            Err(error) => error.valid_up_to(),
        };
        let (good, bad) = rest.split_at(valid);
        text.push_str(&String::from_utf8_lossy(good));
        rest = match *bad {
            [0xed, second @ 0xa0..=0xbf, third @ 0x80..=0xbf, ..] => {
                let low = u32::from(second & 0x3f) << 6 | u32::from(third & 0x3f);
                text.push_str(&numbered(0xd000 | low));
                &bad[3..]
            }
            [_, ..] => {
                text.push(char::REPLACEMENT_CHARACTER);
                &bad[1..]
            }
            [] => bad,
        };
    }
    text
}

/// A path for JSON, as those of a scan are written: see [`text`].
pub fn spelled(path: &Path) -> String {
    text(path.as_os_str().as_encoded_bytes())
}

/// A path of the disk, as [`spelled`] and ready to be typed back: see [`as_it_is`].
pub fn disk(path: &Path) -> String {
    as_it_is(spelled(path))
}

/// `path` with `\\?\` in front if Windows would read it as another one without: a name that
/// ends in a dot or a space, or that of a device. What is typed back is then what is meant.
fn as_it_is(path: String) -> String {
    let written = Path::new(&path);
    let Some(Component::Prefix(prefix)) = written.components().next() else {
        return path;
    };
    let share = match prefix.kind() {
        Prefix::Disk(_) => false,
        Prefix::UNC(..) => true,
        _ => return path,
    };
    let device = || {
        std::path::absolute(written)
            .is_ok_and(|read| read.as_os_str().as_encoded_bytes().starts_with(br"\\.\"))
    };
    if !written.is_absolute() || !(loses_a_name(written) || device()) {
        return path;
    }
    match share {
        true => format!(r"\\?\UNC\{}", &path[2..]),
        false => format!(r"\\?\{path}"),
    }
}

/// A path for the terminal.
pub fn path(path: &Path) -> String {
    printable(&spelled(path))
}

/// The names of a path, the root first, joined as Windows writes them.
pub fn joined<'a>(names: impl IntoIterator<Item = &'a [u8]>) -> String {
    let mut path = Vec::new();
    for name in names {
        if !path.is_empty() && !path.ends_with(b"\\") {
            path.push(b'\\');
        }
        path.extend_from_slice(name);
    }
    as_it_is(text(&path))
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 1023.95 and more would print as "1024.0".
    while value >= 1023.95 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// The local date and time of a moment in Unix seconds, or `-` if it has none.
pub fn date(unix_seconds: i64) -> String {
    date_in(std::ptr::null(), unix_seconds)
}

/// [`date`] in `zone`, which null leaves to be that of this PC.
fn date_in(zone: *const DYNAMIC_TIME_ZONE_INFORMATION, unix_seconds: i64) -> String {
    local_time(zone, unix_seconds).map_or_else(
        || "-".to_string(),
        |time| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute
            )
        },
    )
}

fn local_time(zone: *const DYNAMIC_TIME_ZONE_INFORMATION, unix_seconds: i64) -> Option<SYSTEMTIME> {
    /// Seconds from 1601, where Windows starts counting, to 1970.
    const EPOCH: i64 = 11_644_473_600;
    let ticks = u64::try_from(unix_seconds.checked_add(EPOCH)?)
        .ok()?
        .checked_mul(10_000_000)?;
    let time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut universal = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: every pointer is to a value of its type, and `zone` is null or one too.
    let converted = unsafe {
        FileTimeToSystemTime(&time, &mut universal) != 0
            && SystemTimeToTzSpecificLocalTimeEx(zone, &universal, &mut local) != 0
    };
    // Years of four digits. A zone behind UTC can also put the first day of 1601 before what
    // Windows can say.
    (converted && (1601..=9999).contains(&local.wYear)).then_some(local)
}

/// What every command prints as JSON: an object of `fields`, the format and the command.
pub fn envelope<'a>(command: &str, fields: impl IntoIterator<Item = (&'a str, Value)>) -> Value {
    let head = [("format", json!(FORMAT)), ("command", json!(command))];
    let all = fields.into_iter().chain(head);
    Value::Object(all.map(|(name, value)| (name.to_string(), value)).collect())
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Time::EnumDynamicTimeZoneInformation;

    use super::*;

    /// The zone of Windows that has this name in the registry.
    fn zone(name: &str) -> DYNAMIC_TIME_ZONE_INFORMATION {
        let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
        let wanted: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut index = 0;
        // SAFETY: `zone` is writable.
        while unsafe { EnumDynamicTimeZoneInformation(index, &mut zone) } == 0 {
            if zone.TimeZoneKeyName.starts_with(&wanted) {
                return zone;
            }
            index += 1;
        }
        panic!("no zone {name}");
    }

    #[test]
    fn dates_are_those_of_the_zone() {
        // Neither India nor Hawaii has had summer time since 1945.
        for (seconds, name, text) in [
            (0, "UTC", "1970-01-01 00:00"),
            (1_798_553_105, "UTC", "2026-12-29 14:05"),
            (1_798_553_105, "India Standard Time", "2026-12-29 19:35"),
            (1_798_553_105, "Hawaiian Standard Time", "2026-12-29 04:05"),
            (-1, "UTC", "1969-12-31 23:59"),
            (-11_644_473_600, "UTC", "1601-01-01 00:00"),
        ] {
            assert_eq!(date_in(&zone(name), seconds), text, "{seconds} {name}");
        }
    }

    #[test]
    fn a_date_that_cannot_be_said_is_left_out() {
        for seconds in [i64::MIN, -11_644_473_601, i64::MAX / 2, i64::MAX] {
            assert_eq!(date_in(&zone("UTC"), seconds), "-", "{seconds}");
            assert_eq!(date(seconds), "-", "{seconds}");
        }
        // The first moment of the year 10000, and one that Windows itself refuses.
        for seconds in [253_402_300_800, 1_000_000_000_000] {
            assert_eq!(date_in(&zone("UTC"), seconds), "-", "{seconds}");
        }
        assert_eq!(date_in(&zone("UTC"), 253_402_300_799), "9999-12-31 23:59");
        // Before 1601 in that zone only.
        let behind = zone("Hawaiian Standard Time");
        assert_eq!(date_in(&behind, -11_644_473_600), "-");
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
    fn sizes_use_binary_units() {
        for (bytes, text) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KiB"),
            (1536, "1.5 KiB"),
            (1_048_575, "1.0 MiB"),
            (500 << 30, "500.0 GiB"),
            (u64::MAX, "16.0 EiB"),
        ] {
            assert_eq!(size(bytes), text, "{bytes}");
        }
    }

    #[test]
    fn the_names_of_a_path_are_joined_after_a_root_that_ends_in_its_own_backslash() {
        let names: [&[u8]; 3] = [b"C:\\", b"a", b"b"];

        assert_eq!(joined(names), r"C:\a\b");
        assert_eq!(joined([&b"T:"[..], b"a"]), r"T:\a");
    }

    #[test]
    fn two_names_do_not_look_the_same_by_what_cannot_be_seen() {
        let unseen = [
            '\u{ad}',
            '\u{61c}',
            '\u{200b}',
            '\u{200d}',
            '\u{200e}',
            '\u{202a}',
            '\u{202b}',
            '\u{2060}',
            '\u{2066}',
            '\u{fe00}',
            '\u{feff}',
            '\u{e0061}',
        ];
        for c in unseen {
            let number = u32::from(c);
            assert_eq!(printable(&format!("a{c}b")), format!("a<U+{number:04X}>b"));
        }
        assert_eq!(printable("a b\u{3000}c"), "a b\u{3000}c");
    }

    #[test]
    fn half_a_surrogate_pair_in_a_name_is_told_from_another() {
        let names = [&b"C:\\"[..], b"\xed\xa0\x80 \xed\xbf\xbf \xe2\x82\xac"];
        assert_eq!(joined(names), "C:\\<U+D800> <U+DFFF> \u{20ac}");
        // Not even that is lost silently.
        assert_eq!(joined([&b"a\xff\xed\xa0"[..]]), "a\u{fffd}\u{fffd}\u{fffd}");
    }

    #[test]
    fn control_characters_in_names_are_not_printed() {
        assert_eq!(printable("a\x1b[2Jb\r\n"), "a<U+001B>[2Jb<U+000D><U+000A>");
        assert_eq!(printable("Dati é 東京"), "Dati é 東京");
        assert_eq!(
            printable("a\u{202e}txt.exe\u{2066}"),
            "a<U+202E>txt.exe<U+2066>"
        );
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
    fn a_path_that_windows_would_read_as_another_is_written_without_a_length_limit() {
        for (names, shown) in [
            (&[r"D:\", "old.", "a.bin"][..], r"\\?\D:\old.\a.bin"),
            (&[r"D:\", "old ", "a.bin"], r"\\?\D:\old \a.bin"),
            (&[r"D:\", "a.bin."], r"\\?\D:\a.bin."),
            // A device on every version of Windows.
            (&[r"D:\", "nul"], r"\\?\D:\nul"),
            (
                &[r"\\server\share", "old.", "a"],
                r"\\?\UNC\server\share\old.\a",
            ),
            // Read as it is written.
            (&[r"D:\", ".git", "a..b", " c"], r"D:\.git\a..b\ c"),
            (&[r"\\server.\share", "a"], r"\\server.\share\a"),
            (&[r"\\?\D:\old.", "a"], r"\\?\D:\old.\a"),
        ] {
            assert_eq!(joined(names.iter().map(|name| name.as_bytes())), shown);
        }
        // Whether this one is depends on the version, which is asked and not assumed.
        let plain = r"D:\old\CON";
        let read = std::path::absolute(plain).unwrap();
        let shown = match read.as_os_str() == plain {
            true => plain.to_owned(),
            false => format!(r"\\?\{plain}"),
        };
        assert_eq!(joined([&br"D:\"[..], b"old", b"CON"]), shown);
        assert_eq!(disk(Path::new(r"D:\old.\a")), r"\\?\D:\old.\a");
        assert_eq!(disk(Path::new(r"D:\old\a")), r"D:\old\a");
        // What was typed is told as it was typed.
        assert_eq!(spelled(Path::new(r"D:\old.\a")), r"D:\old.\a");
    }

    #[test]
    fn what_a_copied_path_needs_is_printed_as_it_is() {
        let kept = [
            "10\u{a0}GB",
            "10\u{202f}GB",
            "\u{2764}\u{fe0f}",
            // A family and a rainbow flag: emoji held together.
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f466}",
            "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}",
            "\u{1f469}\u{1f3fd}\u{200d}\u{2695}\u{fe0f}",
        ];
        for name in kept {
            assert_eq!(printable(name), name);
        }
        // The joiner that no emoji needs hides between letters.
        for (name, shown) in [
            ("a\u{200d}b", "a<U+200D>b"),
            ("\u{1f468}\u{200d}b", "\u{1f468}<U+200D>b"),
            ("a\u{200d}\u{1f468}", "a<U+200D>\u{1f468}"),
            ("\u{200d}", "<U+200D>"),
            ("a\u{202e}b\u{fe0e}", "a<U+202E>b<U+FE0E>"),
        ] {
            assert_eq!(printable(name), shown);
        }
    }
}

//! How sizes, dates, paths and results are written.

use std::path::{Component, Path, Prefix};

use serde_json::{Value, json};
use unhoard_app::display::{display_name, spell_name};
pub use unhoard_app::display::{printable, size};
use unhoard_win::locate::loses_a_name;
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx,
};

/// The version of the JSON that the commands print.
const FORMAT: u32 = 1;

/// A path for JSON, as those of a scan are written: see [`spell_name`].
pub fn spelled(path: &Path) -> String {
    spell_name(path.as_os_str().as_encoded_bytes())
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
    display_name(path.as_os_str().as_encoded_bytes())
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
    as_it_is(spell_name(&path))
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
    fn the_names_of_a_path_are_joined_after_a_root_that_ends_in_its_own_backslash() {
        let names: [&[u8]; 3] = [b"C:\\", b"a", b"b"];

        assert_eq!(joined(names), r"C:\a\b");
        assert_eq!(joined([&b"T:"[..], b"a"]), r"T:\a");
    }

    #[test]
    fn half_a_surrogate_pair_in_a_name_is_told_from_another() {
        let names = [&b"C:\\"[..], b"\xed\xa0\x80 \xed\xbf\xbf \xe2\x82\xac"];
        assert_eq!(joined(names), "C:\\<U+D800> <U+DFFF> \u{20ac}");
        // Not even that is lost silently.
        assert_eq!(joined([&b"a\xff\xed\xa0"[..]]), "a\u{fffd}\u{fffd}\u{fffd}");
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
}

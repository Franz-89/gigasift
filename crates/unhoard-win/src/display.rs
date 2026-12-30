//! How Windows paths and local dates are written.

use std::path::{Component, Path, Prefix};

use unhoard_app::display::{printable, spell_name};
use unhoard_app::host::{Host, LocalDateTime};
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx,
};

use crate::locate::loses_a_name;

/// The Windows host for paths and local dates.
pub struct WinHost;

impl Host for WinHost {
    fn display_path(&self, parts: &[Vec<u8>]) -> String {
        printable(&joined(parts))
    }

    fn local_date(&self, unix_seconds: i64) -> Option<LocalDateTime> {
        local_date(unix_seconds)
    }
}

/// A disk path spelled as in JSON, ready to be typed back.
pub fn disk(path: &Path) -> String {
    as_it_is(spell_name(path.as_os_str().as_encoded_bytes()))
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

/// Path parts, root first, joined as Windows writes them and spelled as in JSON.
pub fn joined<N: AsRef<[u8]>>(names: impl IntoIterator<Item = N>) -> String {
    let mut path = Vec::new();
    for name in names {
        let name = name.as_ref();
        if !path.is_empty() && !path.ends_with(b"\\") {
            path.push(b'\\');
        }
        path.extend_from_slice(name);
    }
    as_it_is(spell_name(&path))
}

/// The local date and time of a moment in Unix seconds, if it can be represented.
pub fn local_date(unix_seconds: i64) -> Option<LocalDateTime> {
    local_date_in(std::ptr::null(), unix_seconds)
}

/// The local date in the given zone. Null uses the zone of this PC.
fn local_date_in(
    zone: *const DYNAMIC_TIME_ZONE_INFORMATION,
    unix_seconds: i64,
) -> Option<LocalDateTime> {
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
    if !converted || !(1601..=9999).contains(&local.wYear) {
        return None;
    }
    Some(LocalDateTime {
        year: local.wYear,
        month: local.wMonth.try_into().ok()?,
        day: local.wDay.try_into().ok()?,
        hour: local.wHour.try_into().ok()?,
        minute: local.wMinute.try_into().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use unhoard_app::text::{Locale, format_date};
    use windows_sys::Win32::System::Time::EnumDynamicTimeZoneInformation;

    use super::*;

    fn date_in(zone: &DYNAMIC_TIME_ZONE_INFORMATION, seconds: i64) -> String {
        match local_date_in(zone, seconds) {
            Some(local) => format_date(Locale::En, Some(local)),
            None => "-".to_owned(),
        }
    }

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
            // The same zone uses different offsets in January and July.
            (1_767_225_600, "Eastern Standard Time", "2025-12-31 19:00"),
            (1_782_864_000, "Eastern Standard Time", "2026-06-30 20:00"),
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
        }
        // The first moment of the year 10000, and one that Windows itself refuses.
        for seconds in [253_402_300_800, 1_000_000_000_000] {
            assert_eq!(date_in(&zone("UTC"), seconds), "-", "{seconds}");
        }
        assert_eq!(date_in(&zone("UTC"), 253_402_300_799), "9999-12-31 23:59");
        // Before 1601 in that zone only.
        let behind = zone("Hawaiian Standard Time");
        assert_eq!(date_in(&behind, -11_644_473_600), "-");
        // A zone ahead of UTC is already in the year 10000.
        assert_eq!(date_in(&zone("India Standard Time"), 253_402_300_799), "-");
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
    }

    #[test]
    fn paths_for_people_show_invisible_characters() {
        let parts = [b"C:\\".to_vec(), b"a\x1b\xe2\x80\xaeb".to_vec()];
        let raw = "C:\\a\u{1b}\u{202e}b";
        let host: &dyn Host = &WinHost;

        assert_eq!(host.display_path(&parts), "C:\\a<U+001B><U+202E>b");
        assert_eq!(joined(&parts), raw);
        assert_eq!(disk(Path::new(raw)), raw);
    }

    #[test]
    fn the_host_leaves_out_dates_outside_the_windows_range() {
        let host: &dyn Host = &WinHost;

        for seconds in [i64::MIN, -11_644_473_601, 1_000_000_000_000, i64::MAX] {
            assert_eq!(local_date(seconds), None);
            assert_eq!(host.local_date(seconds), None);
        }
    }
}

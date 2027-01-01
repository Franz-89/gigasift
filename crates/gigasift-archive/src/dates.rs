//! The two dates of a zip entry: local time to two seconds, and UTC.

use std::time::{SystemTime, UNIX_EPOCH};

use zip::DateTime;

use crate::platform::Platform;

#[derive(Clone, Copy)]
pub(crate) struct Stamps {
    /// The standard field, moved to the nearest limit of its format if outside it.
    pub(crate) local: DateTime,
    /// The extended field, absent if the time does not fit its 32 bits.
    pub(crate) unix: Option<i32>,
}

impl Stamps {
    pub(crate) fn new(modified: SystemTime, platform: &dyn Platform) -> Self {
        let unix = unix_seconds(modified);
        let offset = i64::from(platform.utc_offset(unix));
        Self {
            local: dos_time(unix.saturating_add(offset)),
            unix: i32::try_from(unix).ok(),
        }
    }
}

/// Rounded down, also before 1970.
fn unix_seconds(time: SystemTime) -> i64 {
    let seconds = |count: u64| i64::try_from(count).unwrap_or(i64::MAX);
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => seconds(after.as_secs()),
        Err(before) => {
            let before = before.duration();
            -seconds(before.as_secs()) - i64::from(before.subsec_nanos() > 0)
        }
    }
}

fn dos_time(seconds: i64) -> DateTime {
    /// 1980-01-01 00:00:00 and 2107-12-31 23:59:58, as Unix times.
    const FIRST: i64 = 315_532_800;
    const LAST: i64 = 4_354_819_198;

    let seconds = seconds.clamp(FIRST, LAST);
    let (year, month, day) = civil_date(seconds / 86_400);
    let time = seconds % 86_400;
    DateTime::from_date_and_time(
        year,
        month,
        day,
        (time / 3600) as u8,
        (time / 60 % 60) as u8,
        (time % 60) as u8,
    )
    // Unreachable within the limits above.
    .unwrap_or_default()
}

/// The date `days` after 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil_date(days: i64) -> (u16, u8, u8) {
    let days = days + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    // Months counted from March.
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = if march_month < 10 {
        march_month + 3
    } else {
        march_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year as u16, month as u8, day as u8)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn parts(seconds: i64) -> [u16; 6] {
        let date = dos_time(seconds);
        [
            date.year(),
            date.month().into(),
            date.day().into(),
            date.hour().into(),
            date.minute().into(),
            date.second().into(),
        ]
    }

    #[test]
    fn converts_and_clamps() {
        assert_eq!(parts(981_173_107), [2001, 2, 3, 4, 5, 6]);
        assert_eq!(parts(951_782_400), [2000, 2, 29, 0, 0, 0]);
        assert_eq!(parts(i64::MIN), [1980, 1, 1, 0, 0, 0]);
        assert_eq!(parts(0), [1980, 1, 1, 0, 0, 0]);
        assert_eq!(parts(i64::MAX), [2107, 12, 31, 23, 59, 58]);
    }

    #[test]
    fn rounds_down_before_1970() {
        let time = UNIX_EPOCH - Duration::from_millis(1500);
        assert_eq!(unix_seconds(time), -2);
    }
}

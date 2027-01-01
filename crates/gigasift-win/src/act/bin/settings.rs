//! Whether the Bin of a volume is on, and how much it may hold.

use std::ffi::OsStr;
use std::io;
use std::mem;
use std::os::windows::ffi::OsStrExt;
use std::ptr;

use gigasift_actions::NoBin;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_READ, RRF_RT_REG_DWORD, RRF_SUBKEY_WOW6464KEY,
    RegCloseKey, RegGetValueW, RegOpenKeyExW,
};

const VOLUMES: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
const POLICIES: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
const MEGABYTE: u64 = 1 << 20;
/// The least that is left free, as something else may be filling the Bin.
const LEAST_MARGIN: u64 = 64 * MEGABYTE;

/// What the registry says, `None` for what it does not.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Settings {
    /// `NoRecycleFiles` for everybody.
    pub(super) machine_policy: Option<u32>,
    /// The same for this user.
    pub(super) user_policy: Option<u32>,
    /// `NukeOnDelete` of the volume.
    pub(super) off: Option<u32>,
    /// `MaxCapacity` of the volume.
    pub(super) megabytes: Option<u32>,
}

impl Settings {
    /// Of the account with this security id, for the volume with this GUID, in its braces. Fails if
    /// anything there cannot be read or is not a number.
    pub(super) fn read(account: &str, guid: &str) -> io::Result<Self> {
        let account = Hive::of(account)?;
        let policy = |hive| number(hive, POLICIES, "NoRecycleFiles");
        let volume = |name| number(account.0, &format!(r"{VOLUMES}\{guid}"), name);
        Ok(Self {
            machine_policy: policy(HKEY_LOCAL_MACHINE)?,
            user_policy: policy(account.0)?,
            off: volume("NukeOnDelete")?,
            megabytes: volume("MaxCapacity")?,
        })
    }

    /// The bytes that the Bin of a volume of `total` bytes may hold, or [`NoBin::Disabled`].
    pub(super) fn capacity(&self, total: u64) -> Result<u64, NoBin> {
        // The one for everybody wins, also when it says no.
        let forbidden = self.machine_policy.or(self.user_policy);
        let megabytes = self.megabytes.map_or_else(|| usual(total), u64::from);
        if forbidden.unwrap_or(0) != 0 || self.off.unwrap_or(0) != 0 || megabytes == 0 {
            return Err(NoBin::Disabled);
        }
        Ok(megabytes * MEGABYTE)
    }
}

/// The megabytes that Windows gives the Bin of a volume by itself: a tenth of the first 40 GB and
/// a twentieth of the rest.
fn usual(total: u64) -> u64 {
    let megabytes = total / MEGABYTE;
    (megabytes + megabytes.min(40 * 1024)) / 20
}

/// Whether `size` more bytes fit in a Bin that holds `taken`, with a margin. Beyond its capacity
/// Windows may drop what is in the Bin, the oldest or the newest, whenever it likes.
pub(super) fn has_room(capacity: u64, taken: u64, size: u64) -> bool {
    let margin = (capacity / 20).max(LEAST_MARGIN);
    let after = taken.saturating_add(size).saturating_add(margin);
    after <= capacity
}

/// The settings of one account, open. Not `HKEY_CURRENT_USER`: that stays for the whole process
/// those of whoever needed it first, maybe a thread that acted for somebody else.
struct Hive(HKEY);

impl Hive {
    /// By the security id of the account. Fails if its settings are not loaded.
    fn of(account: &str) -> io::Result<Self> {
        let account = wide(account);
        let mut hive = ptr::null_mut();
        // SAFETY: the name is null-terminated and `hive` is writable.
        let code = unsafe { RegOpenKeyExW(HKEY_USERS, account.as_ptr(), 0, KEY_READ, &mut hive) };
        match code {
            ERROR_SUCCESS => Ok(Self(hive)),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
}

impl Drop for Hive {
    fn drop(&mut self) {
        // SAFETY: opened by `Hive::of`, and nothing else owns it.
        unsafe { RegCloseKey(self.0) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain([0]).collect()
}

fn number(hive: HKEY, key: &str, name: &str) -> io::Result<Option<u32>> {
    let (key, name) = (wide(key), wide(name));
    let mut value = 0u32;
    let mut size = mem::size_of_val(&value) as u32;
    // SAFETY: both names are null-terminated and `value` is writable for `size` bytes, which is
    // what this type of value has.
    let code = unsafe {
        RegGetValueW(
            hive,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY,
            ptr::null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    match code {
        ERROR_SUCCESS => Ok(Some(value)),
        ERROR_FILE_NOT_FOUND => Ok(None),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::current_user;

    const GIGABYTE: u64 = 1 << 30;

    #[test]
    fn the_policy_for_everybody_wins_and_none_turns_a_bin_on() {
        let disabled = Err(NoBin::Disabled);
        let on = Ok(100 * MEGABYTE);
        for (machine_policy, user_policy, off, expected) in [
            (None, None, None, on),
            (None, None, Some(0), on),
            (None, None, Some(1), disabled),
            (Some(1), None, None, disabled),
            (None, Some(1), None, disabled),
            (Some(0), Some(1), None, on),
            (Some(1), Some(0), None, disabled),
            (Some(0), Some(0), Some(1), disabled),
        ] {
            let settings = Settings {
                machine_policy,
                user_policy,
                off,
                megabytes: Some(100),
            };
            assert_eq!(settings.capacity(4 * GIGABYTE), expected, "{settings:?}");
        }
    }

    #[test]
    fn a_bin_that_may_hold_nothing_is_off() {
        let with = |megabytes| Settings {
            megabytes,
            ..Settings::default()
        };
        assert_eq!(with(Some(0)).capacity(GIGABYTE), Err(NoBin::Disabled));
        assert_eq!(with(None).capacity(9 * MEGABYTE), Err(NoBin::Disabled));
        // More than Windows would give is taken as it is.
        let most = u64::from(u32::MAX) * MEGABYTE;
        assert_eq!(with(Some(u32::MAX)).capacity(GIGABYTE), Ok(most));
    }

    #[test]
    fn a_bin_without_a_capacity_has_that_of_windows() {
        let capacity = |total| Settings::default().capacity(total);
        assert_eq!(capacity(4 * GIGABYTE), Ok(409 * MEGABYTE));
        assert_eq!(capacity(40 * GIGABYTE), Ok(4_096 * MEGABYTE));
        assert_eq!(capacity(100 * GIGABYTE), Ok(7_168 * MEGABYTE));
        assert!(capacity(u64::MAX).is_ok());
    }

    #[test]
    fn room_is_judged_with_a_margin() {
        // The larger of a twentieth and 64 MB.
        for (capacity, most) in [
            (10 * GIGABYTE, 10 * GIGABYTE - 10 * GIGABYTE / 20),
            (GIGABYTE, GIGABYTE - 64 * MEGABYTE),
            (64 * MEGABYTE, 0),
        ] {
            assert!(has_room(capacity, 0, most), "{capacity}");
            assert!(!has_room(capacity, 0, most + 1), "{capacity}");
            assert!(has_room(capacity, most, 0), "{capacity}");
            assert!(!has_room(capacity, most, 1), "{capacity}");
        }
        assert!(!has_room(63 * MEGABYTE, 0, 0));
        assert!(!has_room(GIGABYTE, u64::MAX, 1));
        assert!(!has_room(GIGABYTE, 1, u64::MAX));
    }

    /// Only reads.
    #[test]
    fn a_number_is_read_from_the_registry_and_nothing_else_is_taken_for_one() {
        let windows = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        let read = |key, name| number(HKEY_LOCAL_MACHINE, key, name);
        let major = read(windows, "CurrentMajorVersionNumber").unwrap();
        assert!(major.is_some_and(|major| major >= 10), "{major:?}");
        assert_eq!(read(windows, "No such value").unwrap(), None);
        assert_eq!(read(r"SOFTWARE\No such key", "a").unwrap(), None);
        // Text.
        assert!(read(windows, "ProductName").is_err());

        let guid = "{00000000-0000-0000-0000-000000000000}";
        let nobody = Settings::read(&current_user().unwrap(), guid).unwrap();
        assert_eq!((nobody.off, nobody.megabytes), (None, None));
    }

    /// Those that Windows would use by itself may be other ones.
    #[test]
    fn an_account_whose_settings_are_not_there_has_none() {
        let nobody = Settings::read("S-1-5-21-1-2-3-1002", "{0}");
        assert_eq!(nobody.unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}

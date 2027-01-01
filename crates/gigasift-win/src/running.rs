//! How the installer knows that the program is open: a name that exists for as long as it runs.

use std::{
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr::null,
};

use windows_sys::{Win32::System::Threading::CreateMutexW, core::PCWSTR, w};

/// `AppMutex` in `packaging/installer.iss`. It is global because another user may have the program
/// open while it is installed.
const NAME: PCWSTR = w!("Global\\Gigasift.Running");

/// Kept until the program ends.
pub struct Running {
    _name: Option<OwnedHandle>,
}

/// The name may be held by a copy with more rights, which then tells the installer by itself.
pub fn announce() -> Running {
    // SAFETY: The name is terminated, and null attributes use the default security.
    let handle = unsafe { CreateMutexW(null(), 0, NAME) };
    Running {
        // SAFETY: A handle that is not null belongs to this call.
        _name: (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_installer_looks_for_the_same_name() {
        // SAFETY: The constant is a terminated string.
        let name: Vec<u16> = (0..)
            .map(|at| unsafe { *NAME.add(at) })
            .take_while(|unit| *unit != 0)
            .collect();
        let line = format!("AppMutex={}", String::from_utf16(&name).unwrap());
        let script = include_str!("../../../packaging/installer.iss");
        assert!(script.lines().any(|other| other == line), "{line}");
        assert!(announce()._name.is_some());
    }
}

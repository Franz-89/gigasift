//! Whose Bin it would be. A program started with the account of somebody else uses the Bin of that
//! account, where the person at the PC neither sees nor restores anything.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr;

use windows_sys::Win32::Foundation::ERROR_NO_TOKEN;
use windows_sys::Win32::Security::Authentication::Identity::{GetUserNameExW, NameSamCompatible};
use windows_sys::Win32::Security::TOKEN_QUERY;
use windows_sys::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_INFO_CLASS, WTSDomainName, WTSFreeMemory,
    WTSQuerySessionInformationW, WTSUserName,
};
use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

/// Whether this thread has taken on the rights of somebody else, as a server does for whoever asks
/// it. Then what Windows tells of the user, of the settings and of the disk may be of two accounts.
pub(super) fn acts_for_another() -> io::Result<bool> {
    let mut token = ptr::null_mut();
    // SAFETY: the pseudo handle of this thread is always valid and `token` is writable.
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } == 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(code) if code == ERROR_NO_TOKEN as i32 => Ok(false),
            _ => Err(error),
        };
    }
    // SAFETY: the call succeeded, so `token` is a handle that nothing else owns.
    drop(unsafe { OwnedHandle::from_raw_handle(token) });
    Ok(true)
}

/// Whether this process runs as the user who signed in to its session, with more rights or not. To
/// be asked by a thread that does not [act for another](acts_for_another).
pub(super) fn owns_the_session() -> io::Result<bool> {
    Ok(is_same(
        &of_session(WTSDomainName)?,
        &of_session(WTSUserName)?,
        &of_process()?,
    ))
}

/// Whether `account`, a domain and a name in it, is that of the session.
fn is_same(domain: &OsString, name: &OsString, account: &OsString) -> bool {
    // As for a session nobody has signed in to, that of the services.
    if domain.is_empty() || name.is_empty() {
        return false;
    }
    let mut session = domain.clone();
    session.push("\\");
    session.push(name);
    // Names of accounts are the same in any case. One that is no text is compared as it is.
    let lower = |text: &OsString| text.to_str().map(str::to_lowercase);
    session == *account || lower(&session).is_some_and(|text| Some(text) == lower(account))
}

fn of_session(what: WTS_INFO_CLASS) -> io::Result<OsString> {
    let mut text = ptr::null_mut();
    let mut bytes = 0;
    // SAFETY: this server and this session are always valid, and both outputs are writable.
    let read = unsafe {
        WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            what,
            &mut text,
            &mut bytes,
        )
    };
    if read == 0 || text.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Windows gave this many bytes of text there.
    let units = unsafe { std::slice::from_raw_parts(text, bytes as usize / 2) };
    let end = units.iter().position(|&unit| unit == 0);
    let copy = OsString::from_wide(&units[..end.unwrap_or(units.len())]);
    // SAFETY: allocated by the call above, and no longer used.
    unsafe { WTSFreeMemory(text.cast()) };
    Ok(copy)
}

fn of_process() -> io::Result<OsString> {
    // More than any domain, name and separator have.
    let mut name = [0u16; 1024];
    let mut length = name.len() as u32;
    // SAFETY: `name` is writable for the length passed.
    if unsafe { GetUserNameExW(NameSamCompatible, name.as_mut_ptr(), &mut length) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let name = name.get(..length as usize);
    Ok(OsString::from_wide(name.unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::Security::{ImpersonateSelf, RevertToSelf, SecurityImpersonation};

    use super::*;

    #[test]
    fn another_account_is_not_the_owner_of_the_session() {
        let same = |domain: &str, name: &str, account: &str| {
            is_same(&domain.into(), &name.into(), &account.into())
        };
        assert!(same("PC", "anna", r"PC\anna"));
        assert!(same("pc", "Émile", r"PC\émile"));
        for account in [
            r"PC\administrator",
            r"OTHER\anna",
            r"PC\anna2",
            "anna",
            r"NT AUTHORITY\SYSTEM",
            "",
        ] {
            assert!(!same("PC", "anna", account), "{account}");
        }
        // The session of the services has no user.
        assert!(!same("", "", ""));
        assert!(!same("", "", "\\"));
        assert!(!same("PC", "", "PC\\"));
    }

    /// Even for the same user: what it may do is then no longer what this process may.
    #[test]
    fn a_thread_that_acts_for_somebody_is_noticed() {
        assert!(!acts_for_another().unwrap());
        // SAFETY: the thread goes back to the user of the process below.
        assert_ne!(unsafe { ImpersonateSelf(SecurityImpersonation) }, 0);
        let acts = acts_for_another();
        // SAFETY: there is nothing to keep to.
        assert_ne!(unsafe { RevertToSelf() }, 0);
        assert!(acts.unwrap());
        assert!(!acts_for_another().unwrap());
    }

    #[test]
    fn whoever_runs_the_tests_has_signed_in() {
        let account = of_process().unwrap();
        assert!(account.to_str().unwrap().contains('\\'));
        assert!(owns_the_session().unwrap());
    }
}

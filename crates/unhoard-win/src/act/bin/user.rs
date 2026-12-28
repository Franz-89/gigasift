//! Whose Bin it would be. A program started with the account of somebody else uses the Bin of that
//! account, where the person at the PC neither sees nor restores anything.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::ptr;

use windows_sys::Win32::Security::Authentication::Identity::{GetUserNameExW, NameSamCompatible};
use windows_sys::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_INFO_CLASS, WTSDomainName, WTSFreeMemory,
    WTSQuerySessionInformationW, WTSUserName,
};

/// Whether this process runs as the user who signed in to its session, with more rights or not.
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

    #[test]
    fn whoever_runs_the_tests_has_signed_in() {
        let account = of_process().unwrap();
        assert!(account.to_str().unwrap().contains('\\'));
        assert!(owns_the_session().unwrap());
    }
}

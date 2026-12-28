//! Running a test again without the rights of the administrators, as the runners have no
//! standard user.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::Duration;
use std::{env, io, mem, ptr};

use windows_sys::Win32::Foundation::{GENERIC_ALL, WAIT_OBJECT_0};
use windows_sys::Win32::Security::{
    ACL_REVISION, AddAccessAllowedAce, CreateRestrictedToken, CreateWellKnownSid,
    DISABLE_MAX_PRIVILEGE, GetTokenInformation, InitializeAcl, LUA_TOKEN, SID_AND_ATTRIBUTES,
    SetTokenInformation, TOKEN_ALL_ACCESS, TOKEN_DEFAULT_DACL, TOKEN_USER, TokenDefaultDacl,
    TokenUser, WinBuiltinAdministratorsSid,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess,
    OpenProcessToken, PROCESS_INFORMATION, ResumeThread, STARTUPINFOW, TerminateProcess,
    WaitForSingleObject,
};

use crate::ci_disk::{done, wide};

/// The token of this process as an administrator who has not asked for elevation has it.
pub fn restricted_token() -> OwnedHandle {
    let mut process = ptr::null_mut();
    // SAFETY: the pseudo handle of this process is valid and `process` is writable.
    done(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut process) });
    // SAFETY: the call succeeded, so the handle is owned by nothing else.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };

    // Room for the longest identifier, aligned as one must be.
    let mut administrators = [0u32; 17];
    let mut length = mem::size_of_val(&administrators) as u32;
    // SAFETY: `administrators` is writable for `length` bytes.
    done(unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            ptr::null_mut(),
            administrators.as_mut_ptr().cast(),
            &mut length,
        )
    });
    let disabled = SID_AND_ATTRIBUTES {
        Sid: administrators.as_mut_ptr().cast(),
        Attributes: 0,
    };
    let mut restricted = ptr::null_mut();
    // SAFETY: one identifier is passed, the other lists are empty, `restricted` is writable.
    done(unsafe {
        CreateRestrictedToken(
            process.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE | LUA_TOKEN,
            1,
            &disabled,
            0,
            ptr::null(),
            0,
            ptr::null(),
            &mut restricted,
        )
    });
    // SAFETY: the call succeeded, so the handle is owned by nothing else.
    let restricted = unsafe { OwnedHandle::from_raw_handle(restricted) };
    let_in_the_user(&restricted);
    restricted
}

/// Gives the user what a process with this token creates. The token was made for administrators
/// alone, so without this the process could not open its own children.
fn let_in_the_user(token: &OwnedHandle) {
    let mut user = [0u64; 16];
    let mut list = [0u64; 32];
    let mut length = 0;
    // SAFETY: the buffers are aligned and writable for the sizes passed, and outlive the calls;
    // `user` starts with a `TOKEN_USER` once the first one has succeeded.
    unsafe {
        done(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut length,
        ));
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let access = list.as_mut_ptr().cast();
        done(InitializeAcl(
            access,
            size_of_val(&list) as u32,
            ACL_REVISION,
        ));
        done(AddAccessAllowedAce(access, ACL_REVISION, GENERIC_ALL, sid));
        let default = TOKEN_DEFAULT_DACL {
            DefaultDacl: access,
        };
        done(SetTokenInformation(
            token.as_raw_handle(),
            TokenDefaultDacl,
            (&raw const default).cast(),
            size_of_val(&default) as u32,
        ));
    }
}

/// Runs this test program once more with `token` and returns its exit code. The process is
/// ended if it takes longer than `limit`, and with this one if this one is ended first.
pub fn run_with_token(token: &OwnedHandle, arguments: &str, limit: Duration) -> u32 {
    // SAFETY: default security and no name.
    let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    assert!(!job.is_null(), "{}", io::Error::last_os_error());
    // SAFETY: the call succeeded, so the handle is owned by nothing else.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the handle is open and `limits` is readable for the size passed.
    done(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            mem::size_of_val(&limits) as u32,
        )
    });

    let program = env::current_exe().unwrap();
    let mut line = wide(format!("\"{}\" {arguments}", program.display()));
    let startup = STARTUPINFOW {
        cb: mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut started = PROCESS_INFORMATION::default();
    // SAFETY: the token is open with all access, `line` is null-terminated and writable,
    // `startup` and `started` outlive the call, and null stands for the defaults.
    done(unsafe {
        CreateProcessAsUserW(
            token.as_raw_handle(),
            ptr::null(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            CREATE_SUSPENDED,
            ptr::null(),
            ptr::null(),
            &startup,
            &mut started,
        )
    });
    // SAFETY: the call succeeded, so both handles are owned by nothing else.
    let (process, first_thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(started.hProcess),
            OwnedHandle::from_raw_handle(started.hThread),
        )
    };
    // SAFETY: both handles are open.
    let assigned =
        unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) };
    if assigned == 0 {
        let error = io::Error::last_os_error();
        // SAFETY: the handle is open; the process has not run yet.
        unsafe { TerminateProcess(process.as_raw_handle(), 1) };
        panic!("{error}");
    }
    let mut code = 0;
    // SAFETY: the handles are open and `code` is writable.
    unsafe {
        if ResumeThread(first_thread.as_raw_handle()) == u32::MAX {
            let error = io::Error::last_os_error();
            TerminateProcess(process.as_raw_handle(), 1);
            panic!("the process does not start: {error}");
        }
        let waited = WaitForSingleObject(process.as_raw_handle(), limit.as_millis() as u32);
        if waited != WAIT_OBJECT_0 {
            TerminateProcess(process.as_raw_handle(), 1);
            WaitForSingleObject(process.as_raw_handle(), 30_000);
            panic!("the process did not end in {limit:?} ({waited})");
        }
        done(GetExitCodeProcess(process.as_raw_handle(), &mut code));
    }
    code
}

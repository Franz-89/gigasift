//! The UI's per-user instance and administrator restart protocol.

use std::{
    ffi::{OsStr, OsString},
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
                EXPLICIT_ACCESS_W, GRANT_ACCESS, GetSecurityInfo, SDDL_REVISION_1,
                SE_KERNEL_OBJECT, SetEntriesInAclW, SetSecurityInfo, TRUSTEE_IS_SID,
                TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
            },
            DACL_SECURITY_INFORMATION, NO_INHERITANCE, SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
            ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, SYNCHRONIZE, WriteFile,
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            Pipes::*,
            RemoteDesktop::ProcessIdToSessionId,
            Threading::*,
        },
        UI::{
            Shell::{
                SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
                ShellExecuteExW,
            },
            WindowsAndMessaging::*,
        },
    },
    w,
};

use crate::store::current_user;

const RESTART: &str = "--restart-from";
const HANDOVER_TIMEOUT: Duration = Duration::from_secs(8);
const POLL: Duration = Duration::from_millis(25);
const READY: u8 = 1;
const ACCEPTED: u8 = 2;
const RECEIVED: u8 = 3;

pub struct Instance {
    _mutex: OwnedHandle,
    sid: String,
    class: Vec<u16>,
    handover: bool,
}

impl Instance {
    pub fn window_class(&self) -> &[u16] {
        &self.class
    }

    pub fn from_handover(&self) -> bool {
        self.handover
    }

    pub fn restart_args(&self) -> RestartArgs {
        RestartArgs {
            sid: self.sid.clone(),
        }
    }
}

#[derive(Clone)]
pub struct RestartArgs {
    sid: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartResult {
    Started,
    Cancelled,
}

pub type RestartError = io::Error;

/// Run before creating the window. A secondary launch has no window to run.
pub fn start_instance(args: impl IntoIterator<Item = OsString>) -> io::Result<Option<Instance>> {
    let args: Vec<_> = args.into_iter().take(3).collect();
    let args: Vec<_> = args.iter().map(OsString::as_os_str).collect();
    let sid = current_user()?;
    let class = wide(OsStr::new(&format!("Unhoard.MainWindow.{sid}")));
    let name = mutex_name(&sid);
    // SAFETY: The pseudo-handle is valid in this process.
    let ours = process_image(unsafe { GetCurrentProcess() })?;
    let handover = handover_arg(&args).and_then(|ticket| join_handover(ticket, &sid, &name, &ours));
    let replaced = handover.is_some();
    let reservation = match handover {
        Some((Handover::TimedOut, _)) => return Ok(None),
        Some((Handover::Ready, reservation)) => reservation,
        None => None,
    };
    let mutex = if let Some(reservation) = reservation {
        reservation
    } else {
        match instance_mutex(&sid, &name) {
            Ok((mutex, false)) => mutex,
            Ok((_, true)) => {
                activate_peer(&class, &ours);
                return Ok(None);
            }
            Err(error) if os_error(&error, ERROR_ACCESS_DENIED) => {
                activate_peer(&class, &ours);
                return Ok(None);
            }
            Err(error) => return Err(error),
        }
    };
    Ok(Some(Instance {
        _mutex: mutex,
        sid,
        class,
        handover: replaced,
    }))
}

/// Runs on the calling service thread. The UI can keep pumping messages during UAC.
pub fn restart_elevated(args: RestartArgs) -> Result<RestartResult, RestartError> {
    // SAFETY: The pseudo-handle is valid in this process.
    let created = creation_time(unsafe { GetCurrentProcess() })?;
    let ticket = Ticket {
        pid: std::process::id(),
        created,
        sid: args.sid,
    };
    let image = std::env::current_exe()?;
    if !image.is_absolute() {
        return Err(io::Error::other("The running image has no full path."));
    }
    let path = wide(image.as_os_str());
    let mut parameters = Vec::new();
    quote(OsStr::new(RESTART), &mut parameters);
    parameters.push(b' ' as u16);
    quote(OsStr::new(&ticket.encode()), &mut parameters);
    parameters.push(0);

    let pipe = handover_server(&ticket)?;
    let _access = ParentAccess::grant()?;
    let _com = Apartment::enter()?;
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("runas"),
        lpFile: path.as_ptr(),
        lpParameters: parameters.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: The structure and all its terminated strings live through the shell call.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let error = io::Error::last_os_error();
        return if os_error(&error, ERROR_CANCELLED) {
            Ok(RestartResult::Cancelled)
        } else {
            Err(error)
        };
    }
    let child = own(info.hProcess)?;
    // SAFETY: ShellExecuteExW gave us a live process handle.
    let pid = unsafe { GetProcessId(child.as_raw_handle()) };
    if pid == 0 {
        return Err(io::Error::last_os_error());
    }
    accept_child(&pipe, pid)?;
    Ok(RestartResult::Started)
}

struct Ticket {
    pid: u32,
    created: u64,
    sid: String,
}

impl Ticket {
    fn encode(&self) -> String {
        format!("{}:{}:{}", self.pid, self.created, self.sid)
    }

    fn pipe(&self) -> Vec<u16> {
        wide(OsStr::new(&format!(
            r"\\.\pipe\Unhoard.Restart.{}",
            self.encode()
        )))
    }
}

fn handover_arg(args: &[&OsStr]) -> Option<Ticket> {
    let [flag, value] = args else { return None };
    if *flag != RESTART {
        return None;
    }
    let (pid, rest) = value.to_str()?.split_once(':')?;
    let (created, sid) = rest.split_once(':')?;
    let ticket = Ticket {
        pid: pid.parse().ok()?,
        created: created.parse().ok()?,
        sid: sid.into(),
    };
    (ticket.pid != 0 && ticket.created != 0 && valid_sid(sid) && value.to_str()? == ticket.encode())
        .then_some(ticket)
}

fn valid_sid(sid: &str) -> bool {
    sid.len() <= 184
        && sid.strip_prefix("S-1-").is_some_and(|parts| {
            parts
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
}

fn matches_parent(ticket: &Ticket, pid: u32, created: u64, same_image: bool) -> bool {
    pid == ticket.pid && created == ticket.created && same_image
}

#[derive(Debug, PartialEq, Eq)]
enum Handover {
    Ready,
    TimedOut,
}

fn wait_for_parent(wait: impl FnOnce(Duration) -> bool) -> Handover {
    if wait(HANDOVER_TIMEOUT) {
        Handover::Ready
    } else {
        Handover::TimedOut
    }
}

fn join_handover(
    ticket: Ticket,
    sid: &str,
    name: &[u16],
    ours: &[u16],
) -> Option<(Handover, Option<OwnedHandle>)> {
    if ticket.pid == std::process::id() || !same_session(ticket.pid) {
        return None;
    }
    let process = open_process(ticket.pid, PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE).ok()?;
    let parent = process.as_raw_handle();
    // SAFETY: The process handle has query access and is held through the wait.
    let pid = unsafe { GetProcessId(parent) };
    let created = creation_time(parent).ok()?;
    let image = process_image(parent).ok()?;
    if !matches_parent(&ticket, pid, created, ours == image) {
        return None;
    }
    let deadline = Instant::now() + HANDOVER_TIMEOUT;
    let pipe = connect_to_parent(&ticket, deadline).ok()?;
    let mut server_pid = 0;
    // SAFETY: The client handle is live and the PID output is writable.
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server_pid) } == 0
        || server_pid != pid
    {
        return None;
    }
    let reservation = if ticket.sid == sid {
        // Keep the name occupied across the old process's exit.
        // SAFETY: The name is terminated and the parent still holds the mutex.
        Some(own(unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) }).ok()?)
    } else {
        None
    };
    send_byte(&pipe, READY).ok()?;
    expect_byte(&pipe, ACCEPTED, deadline).ok()?;
    let _ = send_byte(&pipe, RECEIVED);
    drop(pipe);
    // SAFETY: The verified process handle has SYNCHRONIZE and survives its process.
    let result = wait_for_parent(|timeout| unsafe {
        WaitForSingleObject(parent, timeout.as_millis() as u32) == WAIT_OBJECT_0
    });
    Some((result, reservation))
}

fn handover_server(ticket: &Ticket) -> io::Result<OwnedHandle> {
    let name = ticket.pipe();
    let descriptor = Local::descriptor(&format!("D:P(A;;GA;;;{})(A;;GA;;;BA)", ticket.sid))?;
    // SAFETY: The pipe name is terminated and the attributes live through creation.
    own(unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            16,
            16,
            0,
            &descriptor.attributes(),
        )
    })
}

fn connect_to_parent(ticket: &Ticket, deadline: Instant) -> io::Result<OwnedHandle> {
    let name = ticket.pipe();
    loop {
        // SAFETY: The terminated name identifies a local pipe and the other pointers are null.
        let pipe = own(unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        });
        match pipe {
            Ok(pipe) => {
                // SAFETY: The handle is live and the mode points to a valid flag.
                check(unsafe {
                    SetNamedPipeHandleState(pipe.as_raw_handle(), &PIPE_NOWAIT, null(), null())
                })?;
                return Ok(pipe);
            }
            Err(error) if os_error(&error, ERROR_PIPE_BUSY) && Instant::now() < deadline => {
                thread::sleep(POLL)
            }
            Err(error) => return Err(error),
        }
    }
}

fn accept_child(pipe: &OwnedHandle, pid: u32) -> io::Result<()> {
    let deadline = Instant::now() + HANDOVER_TIMEOUT;
    let raw = pipe.as_raw_handle();
    while Instant::now() < deadline {
        // SAFETY: The server handle uses nonblocking mode and needs no overlapped state.
        let connected = unsafe { ConnectNamedPipe(raw, null_mut()) };
        // SAFETY: GetLastError reads the calling thread's status.
        let error = unsafe { GetLastError() };
        if connected != 0 || error == ERROR_PIPE_CONNECTED {
            let mut client = 0;
            // SAFETY: The server handle is live and the PID output is writable.
            if unsafe { GetNamedPipeClientProcessId(raw, &mut client) } != 0 {
                if client == pid {
                    expect_byte(pipe, READY, deadline)?;
                    send_byte(pipe, ACCEPTED)?;
                    return expect_byte(pipe, RECEIVED, deadline);
                }
                // SAFETY: This process owns the server and can drop an unexpected client.
                unsafe { DisconnectNamedPipe(raw) };
            }
        } else if error == ERROR_NO_DATA {
            // SAFETY: The server must disconnect a closed client before reusing its handle.
            unsafe { DisconnectNamedPipe(raw) };
        } else if error != ERROR_PIPE_LISTENING {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        thread::sleep(POLL);
    }
    Err(io::ErrorKind::TimedOut.into())
}

fn send_byte(pipe: &OwnedHandle, byte: u8) -> io::Result<()> {
    let mut written = 0;
    // SAFETY: The live nonblocking pipe reads one byte and reports the count.
    check(unsafe { WriteFile(pipe.as_raw_handle(), &byte, 1, &mut written, null_mut()) })?;
    if written == 1 {
        Ok(())
    } else {
        Err(io::ErrorKind::WriteZero.into())
    }
}

fn expect_byte(pipe: &OwnedHandle, expected: u8, deadline: Instant) -> io::Result<()> {
    while Instant::now() < deadline {
        let (mut byte, mut read) = (0, 0);
        // SAFETY: The live nonblocking pipe can write one byte and its count.
        if unsafe { ReadFile(pipe.as_raw_handle(), &mut byte, 1, &mut read, null_mut()) } != 0
            && read == 1
        {
            return if byte == expected {
                Ok(())
            } else {
                Err(io::ErrorKind::InvalidData.into())
            };
        }
        let error = io::Error::last_os_error();
        if !os_error(&error, ERROR_NO_DATA) {
            return Err(error);
        }
        thread::sleep(POLL);
    }
    Err(io::ErrorKind::TimedOut.into())
}

fn quote(argument: &OsStr, quoted: &mut Vec<u16>) {
    const SLASH: u16 = b'\\' as u16;
    const QUOTE: u16 = b'"' as u16;
    quoted.push(QUOTE);
    let mut slashes = 0;
    for unit in argument.encode_wide() {
        if unit == SLASH {
            slashes += 1;
            continue;
        }
        quoted.extend(std::iter::repeat_n(
            SLASH,
            if unit == QUOTE {
                2 * slashes + 1
            } else {
                slashes
            },
        ));
        quoted.push(unit);
        slashes = 0;
    }
    quoted.extend(std::iter::repeat_n(SLASH, 2 * slashes));
    quoted.push(QUOTE);
}

fn mutex_name(sid: &str) -> Vec<u16> {
    wide(OsStr::new(&format!(r"Local\Unhoard.Instance.{sid}")))
}

fn instance_mutex(sid: &str, name: &[u16]) -> io::Result<(OwnedHandle, bool)> {
    let descriptor = Local::descriptor(&format!(
        "D:P(A;;0x00100000;;;{sid})(A;;GA;;;SY)S:(ML;;NW;;;ME)"
    ))?;
    // SAFETY: The name is terminated and the attributes live through creation.
    let handle =
        own(unsafe { CreateMutexExW(&descriptor.attributes(), name.as_ptr(), 0, SYNCHRONIZE) })?;
    // SAFETY: This reads the status of the mutex creation on this thread.
    let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    Ok((handle, exists))
}

pub fn activation_message() -> u32 {
    // SAFETY: The message name is a static, terminated string.
    unsafe { RegisterWindowMessageW(w!("Unhoard.ActivateInstance")) }
}

fn activate_peer(class: &[u16], image: &[u16]) {
    let deadline = Instant::now() + HANDOVER_TIMEOUT;
    while Instant::now() < deadline {
        let mut search = Search {
            class,
            image,
            target: None,
        };
        // SAFETY: EnumWindows runs synchronously with a live search context.
        unsafe { EnumWindows(Some(match_window), (&raw mut search) as LPARAM) };
        if let Some((hwnd, pid)) = search.target {
            let message = activation_message();
            // SAFETY: The window and PID came from the verified peer. No message carries pointers.
            unsafe {
                AllowSetForegroundWindow(pid);
                if message != 0 && PostMessageW(hwnd, message, 0, 0) != 0 {
                    return;
                }
                if IsIconic(hwnd) != 0 {
                    ShowWindowAsync(hwnd, SW_RESTORE);
                }
                SetForegroundWindow(hwnd);
            }
            return;
        }
        thread::sleep(POLL);
    }
}

struct Search<'a> {
    class: &'a [u16],
    image: &'a [u16],
    target: Option<(HWND, u32)>,
}

unsafe extern "system" fn match_window(hwnd: HWND, context: LPARAM) -> i32 {
    // SAFETY: EnumWindows passes the writable context supplied by activate_peer.
    let search = unsafe { &mut *(context as *mut Search<'_>) };
    let mut class = [0; 256];
    // SAFETY: The class buffer can hold the stated number of units.
    let len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
    if len <= 0 || &class[..=len as usize] != search.class {
        return 1;
    }
    let mut pid = 0;
    // SAFETY: The window comes from EnumWindows and the PID output is writable.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid != 0
        && same_session(pid)
        && let Ok(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)
        && process_image(process.as_raw_handle()).is_ok_and(|image| image == search.image)
    {
        search.target = Some((hwnd, pid));
        return 0;
    }
    1
}

fn same_session(pid: u32) -> bool {
    let (mut theirs, mut ours) = (0, 0);
    // SAFETY: The session outputs are writable.
    unsafe {
        ProcessIdToSessionId(pid, &mut theirs) != 0
            && ProcessIdToSessionId(std::process::id(), &mut ours) != 0
            && theirs == ours
    }
}

fn open_process(pid: u32, access: u32) -> io::Result<OwnedHandle> {
    // SAFETY: Windows checks the PID and requested access.
    own(unsafe { OpenProcess(access, 0, pid) })
}

fn process_image(process: HANDLE) -> io::Result<Vec<u16>> {
    let mut buffer = vec![0; 32_768];
    let mut len = buffer.len() as u32;
    // SAFETY: The handle has query access and the buffer has len writable units.
    check(unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_NATIVE, buffer.as_mut_ptr(), &mut len)
    })?;
    buffer.truncate(len as usize);
    Ok(buffer)
}

fn creation_time(process: HANDLE) -> io::Result<u64> {
    let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: The process has query access and all four outputs are writable.
    check(unsafe { GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user) })?;
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

struct Local(*mut std::ffi::c_void);

impl Local {
    fn descriptor(sddl: &str) -> io::Result<Self> {
        let sddl = wide(OsStr::new(sddl));
        let mut descriptor = null_mut();
        // SAFETY: The SDDL string is terminated and the output receives a LocalAlloc block.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        })?;
        Ok(Self(descriptor))
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: This guard owns the LocalAlloc block.
        unsafe { LocalFree(self.0) };
    }
}

struct ParentAccess {
    _descriptor: Local,
    original: *mut windows_sys::Win32::Security::ACL,
}

impl ParentAccess {
    // Alternate administrator credentials need query and wait access to this process.
    fn grant() -> io::Result<Self> {
        let (mut original, mut descriptor) = (null_mut(), null_mut());
        // SAFETY: The process pseudo-handle is valid and the outputs are writable.
        status(unsafe {
            GetSecurityInfo(
                GetCurrentProcess(),
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut original,
                null_mut(),
                &mut descriptor,
            )
        })?;
        let access = Self {
            _descriptor: Local(descriptor),
            original,
        };
        if original.is_null() {
            return Ok(access);
        }
        let mut administrators = null_mut();
        // SAFETY: The SID string is static and the output is writable.
        check(unsafe { ConvertStringSidToSidW(w!("S-1-5-32-544"), &mut administrators) })?;
        let administrators = Local(administrators);
        let entry = EXPLICIT_ACCESS_W {
            grfAccessPermissions: PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
            grfAccessMode: GRANT_ACCESS,
            grfInheritance: NO_INHERITANCE,
            Trustee: TRUSTEE_W {
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                ptstrName: administrators.0.cast(),
                ..Default::default()
            },
        };
        let mut acl = null_mut();
        // SAFETY: The trustee, original ACL and writable output live through the merge.
        status(unsafe { SetEntriesInAclW(1, &entry, original, &mut acl) })?;
        let acl = Local(acl.cast());
        // SAFETY: The merged ACL remains live while Windows copies it to this process object.
        status(unsafe {
            SetSecurityInfo(
                GetCurrentProcess(),
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                acl.0.cast(),
                null_mut(),
            )
        })?;
        Ok(access)
    }
}

impl Drop for ParentAccess {
    fn drop(&mut self) {
        if !self.original.is_null() {
            // SAFETY: The saved descriptor still owns the original ACL.
            unsafe {
                SetSecurityInfo(
                    GetCurrentProcess(),
                    SE_KERNEL_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    self.original,
                    null_mut(),
                )
            };
        }
    }
}

struct Apartment;

impl Apartment {
    fn enter() -> io::Result<Self> {
        // SAFETY: The reserved pointer is null and COM initializes the calling thread.
        let result = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        windows::core::HRESULT(result)
            .ok()
            .map_err(io::Error::other)?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: This balances one successful initialization on this thread.
        unsafe { CoUninitialize() };
    }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

fn own(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Callers pass an owned Win32 handle, never a pseudo-handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn status(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

fn os_error(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};

    fn ticket() -> Ticket {
        Ticket {
            pid: 40,
            created: 123,
            sid: "S-1-5-21-1-2-3-1001".into(),
        }
    }

    #[test]
    fn windows_quoting_round_trips() {
        let args = [
            "",
            "with spaces",
            "a\"b",
            r#"a\\"b"#,
            r"C:\a dir\",
            r"trail\\",
        ];
        let mut line: Vec<_> = OsStr::new("unhoard.exe").encode_wide().collect();
        for arg in args {
            line.push(b' ' as u16);
            quote(OsStr::new(arg), &mut line);
        }
        line.push(0);
        let mut count = 0;
        // SAFETY: The line is terminated and the output count is writable.
        let argv = unsafe { CommandLineToArgvW(line.as_ptr(), &mut count) };
        assert!(!argv.is_null());
        // SAFETY: The returned block has count pointers to terminated strings.
        let actual: Vec<_> = unsafe { std::slice::from_raw_parts(argv, count as usize) }
            .iter()
            .skip(1)
            // SAFETY: Each argument points into the live block from CommandLineToArgvW.
            .map(|&arg| unsafe { windows::core::PCWSTR(arg).to_string().unwrap() })
            .collect();
        // SAFETY: CommandLineToArgvW allocated the block for LocalFree.
        unsafe { LocalFree(argv.cast()) };
        assert_eq!(actual, args);
    }

    #[test]
    fn malformed_handover_arguments_are_ordinary() {
        for args in [
            vec!["--restart-from"],
            vec!["--restart-from", "0:123:S-1-5-21-1"],
            vec!["--restart-from", "40:0:S-1-5-21-1"],
            vec!["--restart-from", "40:123:S-1-5-21-1:extra"],
            vec!["--restart-from", "40:123:../S-1-5-21-1"],
            vec!["--restart-from", "40:123:S-1-5-21-1", "extra"],
        ] {
            assert!(handover_arg(&args.iter().map(OsStr::new).collect::<Vec<_>>()).is_none());
        }
        let arg = "40:123:S-1-5-21-1-2-3-1001";
        let parsed = handover_arg(&[OsStr::new("--restart-from"), OsStr::new(arg)]).unwrap();
        assert_eq!(
            (parsed.pid, parsed.created, parsed.sid),
            (40, 123, ticket().sid)
        );
    }

    #[test]
    fn forged_handover_does_not_match_the_parent() {
        let ticket = ticket();
        assert!(!matches_parent(&ticket, 41, 123, true));
        assert!(!matches_parent(&ticket, 40, 123, false));
        assert!(matches_parent(&ticket, 40, 123, true));
        assert!(join_handover(ticket, "", &[0], &[]).is_none());
    }

    #[test]
    fn a_reused_pid_does_not_match_the_parent() {
        assert!(!matches_parent(&ticket(), 40, 124, true));
    }

    #[test]
    fn an_authenticated_parent_already_gone_needs_no_more_waiting() {
        assert_eq!(wait_for_parent(|_| true), Handover::Ready);
    }

    #[test]
    fn a_handover_wait_is_bounded_and_timeout_cannot_open_another_window() {
        assert_eq!(
            wait_for_parent(|timeout| {
                assert!(timeout > Duration::ZERO && timeout <= Duration::from_secs(10));
                false
            }),
            Handover::TimedOut
        );
    }

    #[test]
    fn a_second_start_during_handover_cannot_create_a_new_mutex() {
        let sid = current_user().unwrap();
        let name: Vec<_> = OsStr::new(&format!(
            "Local\\Unhoard.Test.Handover.{}",
            std::process::id()
        ))
        .encode_wide()
        .chain([0])
        .collect();
        let (old, present) = instance_mutex(&sid, &name).unwrap();
        assert!(!present);
        // SAFETY: The mutex name is terminated and the old instance still holds its handle.
        let reservation = own(unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) }).unwrap();
        drop(old);
        let (second, present) = instance_mutex(&sid, &name).unwrap();
        assert!(present);
        drop((reservation, second));
        assert!(!instance_mutex(&sid, &name).unwrap().1);
    }

    #[test]
    fn the_local_handover_pipe_acknowledges_the_launched_pid() {
        let _access = ParentAccess::grant().unwrap();
        let pid = std::process::id();
        let ticket = Ticket {
            pid,
            created: 1,
            sid: current_user().unwrap(),
        };
        let server = handover_server(&ticket).unwrap();
        let client = thread::spawn(move || {
            let deadline = Instant::now() + HANDOVER_TIMEOUT;
            let pipe = connect_to_parent(&ticket, deadline).unwrap();
            let mut server_pid = 0;
            // SAFETY: The client handle is live and the PID output is writable.
            check(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server_pid) })
                .unwrap();
            assert_eq!(server_pid, pid);
            send_byte(&pipe, READY).unwrap();
            expect_byte(&pipe, ACCEPTED, deadline).unwrap();
            send_byte(&pipe, RECEIVED).unwrap();
        });
        accept_child(&server, pid).unwrap();
        client.join().unwrap();
    }
}

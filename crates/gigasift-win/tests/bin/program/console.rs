//! A program in a console of its own, as a person has it: what reaches the screen, and what is
//! typed. An answer that lets the program act is typed only on the virtual disks of CI.

use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, PipeWriter, Read, Write};
use std::mem;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

use crate::ci_disk::{done, drive, only_on_hosted_runners, wide};

/// Far longer than anything here takes, also on a slow runner.
const PATIENCE: Duration = Duration::from_secs(300);
/// A program throws away what was typed before its question was shown: the answer is typed only
/// once it has had time to do so.
const BEFORE_TYPING: Duration = Duration::from_secs(3);
/// Starts the program named in the first variable, with the arguments that are the lines of the
/// second, once the console holds a key. It only looks: what was typed stays for the program.
const ONCE_TYPED: &str = "while (-not [Console]::KeyAvailable) { Start-Sleep -Milliseconds 20 }; \
                          $a = $env:GIGASIFT_TEST_ARGUMENTS -split [char]10; \
                          & $env:GIGASIFT_TEST_STARTED @a; exit $LASTEXITCODE";

pub struct Console {
    screen: HPCON,
    keys: PipeWriter,
    process: OwnedHandle,
    shown: Arc<Mutex<Vec<u8>>>,
    reader: Option<JoinHandle<()>>,
    /// How much of the screen has been waited for.
    seen: usize,
}

impl Console {
    /// Starts the program, with the environment of this process. No argument may hold a quote or
    /// end in a backslash.
    pub fn start(program: &Path, arguments: &[&OsStr]) -> Self {
        Self::start_with(program, arguments, &[])
    }

    /// Starts the program with these variables set besides those of this process.
    pub fn start_with(program: &Path, arguments: &[&OsStr], variables: &[(&str, &OsStr)]) -> Self {
        let (their_keys, keys) = io::pipe().unwrap();
        let (mut output, their_output) = io::pipe().unwrap();
        // Wide, so that no path is broken over two lines.
        let size = COORD { X: 500, Y: 500 };
        let mut screen: HPCON = 0;
        // SAFETY: both handles are open and `screen` is writable.
        let made = unsafe {
            CreatePseudoConsole(
                size,
                their_keys.as_raw_handle(),
                their_output.as_raw_handle(),
                0,
                &mut screen,
            )
        };
        assert_eq!(made, 0, "no pseudoconsole: {made:#x}");
        // The console has its own handles now.
        drop((their_keys, their_output));
        let shown = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&shown);
        // Read all the time: a console that cannot write does not end.
        let reader = thread::spawn(move || {
            let mut piece = [0; 4096];
            while let Ok(length @ 1..) = output.read(&mut piece) {
                kept.lock().unwrap().extend_from_slice(&piece[..length]);
            }
        });
        let process = run(screen, program, arguments, variables);
        Self {
            screen,
            keys,
            process,
            shown,
            reader: Some(reader),
            seen: 0,
        }
    }

    /// Starts the program only once the console holds `line`, so that it was typed before the
    /// program ran, however long anything takes. Keys sent to a console that already runs it
    /// arrive on the console's own time, which can be after a question that was asked later.
    #[track_caller]
    pub fn start_after_typing(
        program: &Path,
        arguments: &[&OsStr],
        variables: &[(&str, &OsStr)],
        line: &str,
    ) -> Self {
        refuse_consent_elsewhere(line);
        let lines = arguments.join(OsStr::new("\n"));
        let mut all = variables.to_vec();
        all.push(("GIGASIFT_TEST_STARTED", program.as_os_str()));
        all.push(("GIGASIFT_TEST_ARGUMENTS", &lines));
        let shell = ["-NoProfile", "-NonInteractive", "-Command", ONCE_TYPED].map(OsStr::new);
        let mut console = Self::start_with(Path::new("powershell.exe"), &shell, &all);
        console.send(line);
        console
    }

    /// All that was written so far, without the sequences that move and paint.
    fn text(&self) -> String {
        plain(&self.shown.lock().unwrap())
    }

    /// Waits until `wanted` shows, in any case of letters, after what was waited for before, and
    /// returns the screen up to there.
    #[track_caller]
    pub fn wait_for(&mut self, wanted: &str) -> String {
        let wanted = wanted.to_lowercase();
        let start = Instant::now();
        loop {
            let ended = self.has_ended(Duration::from_millis(100));
            if ended {
                // The console may still be writing.
                thread::sleep(Duration::from_secs(1));
            }
            let text = self.text().to_lowercase();
            if let Some(at) = text.get(self.seen..).and_then(|new| new.find(&wanted)) {
                let end = self.seen + at + wanted.len();
                self.seen = end;
                return text[..end].to_owned();
            }
            assert!(
                !ended && start.elapsed() < PATIENCE,
                "no {wanted:?} on the screen:\n{}",
                self.text()
            );
        }
    }

    #[track_caller]
    pub fn type_line(&mut self, line: &str) {
        thread::sleep(BEFORE_TYPING);
        refuse_consent_elsewhere(line);
        self.send(line);
    }

    /// Says yes to the removal of a program, which the test made up.
    #[track_caller]
    #[allow(dead_code, reason = "only the tests of programs use it")]
    pub fn agree_to_uninstall(&mut self) {
        only_on_hosted_runners();
        thread::sleep(BEFORE_TYPING);
        self.send("yes");
    }

    fn send(&mut self, line: &str) {
        self.keys.write_all(format!("{line}\r").as_bytes()).unwrap();
    }

    /// Fails if the program ends within the time in which it would have acted on an answer.
    #[track_caller]
    pub fn assert_still_runs(&self) {
        if self.has_ended(BEFORE_TYPING) {
            // The console may still be writing.
            thread::sleep(Duration::from_secs(1));
            panic!("the program has ended:\n{}", self.text());
        }
    }

    pub fn press_ctrl_c(&mut self) {
        thread::sleep(BEFORE_TYPING);
        self.keys.write_all(&[3]).unwrap();
    }

    fn has_ended(&self, within: Duration) -> bool {
        let millis = within.as_millis() as u32;
        // SAFETY: the handle is open.
        unsafe { WaitForSingleObject(self.process.as_raw_handle(), millis) == WAIT_OBJECT_0 }
    }

    /// Waits for the program to end, and returns its exit code and all that it showed.
    #[track_caller]
    pub fn end(mut self) -> (i32, String) {
        assert!(
            self.has_ended(PATIENCE),
            "the program does not end:\n{}",
            self.text()
        );
        let mut code = 0;
        // SAFETY: the handle is open and `code` is writable.
        done(unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) });
        self.close();
        let text = self.text();
        println!("{text}");
        (code as i32, text)
    }

    fn close(&mut self) {
        if let Some(reader) = self.reader.take() {
            // SAFETY: the console is open, and closed only here. Its output is being read.
            unsafe { ClosePseudoConsole(self.screen) };
            _ = reader.join();
        }
    }
}

impl Drop for Console {
    /// A test that failed leaves no program behind.
    fn drop(&mut self) {
        if !self.has_ended(Duration::ZERO) {
            // SAFETY: the handle is open.
            unsafe { TerminateProcess(self.process.as_raw_handle(), 1) };
        }
        self.close();
    }
}

/// Refuses, unless this runs on the virtual disks of CI, an answer that lets the program act on
/// what it was given: whatever the test means it to act on, nothing of anyone's own PC is risked.
#[track_caller]
fn refuse_consent_elsewhere(line: &str) {
    // Nothing that edits the line, or `yes` could be typed in other keys.
    assert!(
        line.chars().all(|c| c == ' ' || c.is_ascii_graphic()),
        "{line:?} is not plain text"
    );
    let said = line.trim().to_ascii_lowercase();
    if said == "yes" || said == "delete forever" {
        drive();
    }
}

/// The variables of this process, with those given in their place, as a new process takes them.
fn environment(variables: &[(&str, &OsStr)]) -> Vec<u16> {
    let given = |name: &OsString| {
        let same = |(given, _): &(&str, &OsStr)| name.eq_ignore_ascii_case(given);
        variables.iter().any(same)
    };
    let mut all: Vec<(OsString, OsString)> =
        env::vars_os().filter(|(name, _)| !given(name)).collect();
    all.extend(
        variables
            .iter()
            .map(|&(name, value)| (name.into(), value.to_owned())),
    );
    let mut block = Vec::new();
    for (mut line, value) in all {
        line.push("=");
        line.push(value);
        block.extend(wide(line));
    }
    block.push(0);
    block
}

fn run(
    screen: HPCON,
    program: &Path,
    arguments: &[&OsStr],
    variables: &[(&str, &OsStr)],
) -> OwnedHandle {
    let mut line = vec![u16::from(b'"')];
    line.extend(wide(program).into_iter().take_while(|&unit| unit != 0));
    line.push(u16::from(b'"'));
    for argument in arguments {
        line.extend([u16::from(b' '), u16::from(b'"')]);
        line.extend(wide(argument).into_iter().take_while(|&unit| unit != 0));
        line.push(u16::from(b'"'));
    }
    line.push(0);

    let mut length = 0;
    // SAFETY: with no list, only the length that one needs is written.
    unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut length) };
    let mut list = vec![0u64; length.div_ceil(8)];
    let attributes = list.as_mut_ptr().cast();
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = mem::size_of::<STARTUPINFOEXW>() as u32;
    // No handle: or the child gets the redirected ones of this process, not those of its console.
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.lpAttributeList = attributes;
    let mut started = PROCESS_INFORMATION::default();
    let block = environment(variables);
    // SAFETY: `list` is aligned and of the length asked for, and outlives the process creation.
    // `line` is null-terminated and writable, `block` ends with an empty string, and the console
    // is open.
    unsafe {
        done(InitializeProcThreadAttributeList(
            attributes,
            1,
            0,
            &mut length,
        ));
        done(UpdateProcThreadAttribute(
            attributes,
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
            screen as *const _,
            mem::size_of::<HPCON>(),
            ptr::null_mut(),
            ptr::null(),
        ));
        // A runner may have switched Ctrl+C off, which a child would inherit.
        done(SetConsoleCtrlHandler(None, 0));
        done(CreateProcessW(
            ptr::null(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            block.as_ptr().cast(),
            ptr::null(),
            &startup.StartupInfo,
            &mut started,
        ));
        DeleteProcThreadAttributeList(attributes);
        drop(OwnedHandle::from_raw_handle(started.hThread));
        OwnedHandle::from_raw_handle(started.hProcess)
    }
}

/// The text of what a console writes: moves to the right are spaces, moves elsewhere are new
/// lines, and the rest of the sequences is left out.
fn plain(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut chars = text.chars();
    let mut plain = String::new();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            plain.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                let mut number = 0;
                for c in chars.by_ref() {
                    if let Some(digit) = c.to_digit(10) {
                        number = number * 10 + digit as usize;
                    } else if ('@'..='~').contains(&c) {
                        match c {
                            'C' => plain.extend(std::iter::repeat_n(' ', number.max(1))),
                            'H' => plain.push('\n'),
                            _ => {}
                        }
                        break;
                    }
                }
            }
            // A title, up to its end.
            Some(']') => {
                for c in chars.by_ref() {
                    if c == '\u{7}' || c == '\\' && plain.ends_with('\u{1b}') {
                        break;
                    }
                    if c == '\u{1b}' {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    plain
}

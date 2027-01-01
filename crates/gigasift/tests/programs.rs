//! The whole of `programs uninstall`, with a made-up program. It runs only in the job of
//! `virtual-disk.yml` with `only=programs`.
#![cfg(windows)]

#[allow(dead_code, reason = "the tests on the virtual disks use the rest")]
#[path = "../../gigasift-win/tests/support/ci_disk.rs"]
mod ci_disk;
#[allow(dead_code, reason = "the tests on the virtual disks use the rest")]
#[path = "../../gigasift-win/tests/bin/program/console.rs"]
mod console;

use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

use console::Console;

const KEY: &str = r"HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\GigasiftTestWhole";
const NAME: &str = "Gigasift Test Whole";

struct Registered;

impl Registered {
    fn new(uninstaller: &str) -> Self {
        ci_disk::only_on_hosted_runners();
        for (value, text) in [("DisplayName", NAME), ("UninstallString", uninstaller)] {
            let arguments = ["add", KEY, "/v", value, "/d", text, "/f"];
            let output = Command::new("reg").args(arguments).output().unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        Self
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        drop(Command::new("reg").args(["delete", KEY, "/f"]).output());
    }
}

fn uninstall() -> Console {
    let program = Path::new(env!("CARGO_BIN_EXE_gigasift"));
    let mut console = Console::start(program, &["programs", "uninstall", NAME].map(OsStr::new));
    console.wait_for("type yes");
    console
}

#[test]
#[ignore = "changes what is installed"]
fn a_program_is_uninstalled_from_the_command_line() {
    let _registered = Registered::new(&format!(r#""C:\Windows\System32\reg.exe" delete {KEY} /f"#));
    let mut declined = uninstall();
    declined.type_line("no");
    let (code, screen) = declined.end();
    assert_eq!(code, 4, "{screen}");

    let mut console = uninstall();
    console.agree_to_uninstall();
    let (code, screen) = console.end();
    assert_eq!(code, 0, "{screen}");
    assert!(
        screen.contains("Uninstalled: Gigasift Test Whole"),
        "{screen}"
    );

    let log = Command::new(env!("CARGO_BIN_EXE_gigasift"))
        .args(["log", "--top", "1"])
        .output()
        .unwrap();
    let log = String::from_utf8(log.stdout).unwrap();
    assert!(log.contains("uninstall: uninstalled"), "{log}");
}

#[test]
#[ignore = "changes what is installed"]
fn ctrl_c_stops_waiting_for_an_uninstaller_that_was_closed() {
    let _registered = Registered::new(r#""C:\Windows\System32\where.exe" cmd"#);
    let mut console = uninstall();
    console.agree_to_uninstall();
    console.wait_for("stop waiting");
    console.press_ctrl_c();
    let (code, screen) = console.end();
    assert_eq!(code, 3, "{screen}");
    assert!(screen.contains("Still installed"), "{screen}");
}

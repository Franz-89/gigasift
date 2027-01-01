//! Uninstalls made-up programs for real. They write to the registry and need a desktop, so they
//! run only in the job of `virtual-disk.yml` with `only=programs`.
#![cfg(windows)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use unhoard_app::programs::{Program, ProgramKind, Programs, RemovalWay, UninstallError, Waited};
use unhoard_win::programs::WinPrograms;

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const SYSTEM: &str = r"C:\Windows\System32";

/// Never on the computer of a person.
fn only_in_the_job() {
    assert!(
        std::env::var_os("GITHUB_ACTIONS").is_some(),
        "this changes what is installed"
    );
}

fn run(program: &str, args: &[&str]) {
    let output = Command::new(program).args(args).output().unwrap();
    assert!(output.status.success(), "{program} {args:?}: {output:?}");
}

/// A program in the registry, taken out at the end whatever happens.
struct Registered {
    name: &'static str,
    key: String,
}

impl Registered {
    fn new(hive: &str, name: &'static str, uninstaller: impl Fn(&str) -> String) -> Self {
        only_in_the_job();
        let key = format!(r"{hive}\{UNINSTALL}\{name}");
        let registered = Self { name, key };
        registered.write("DisplayName", name);
        registered.write("UninstallString", &uninstaller(&registered.key));
        registered
    }

    fn write(&self, value: &str, text: &str) {
        run("reg", &["add", &self.key, "/v", value, "/d", text, "/f"]);
    }

    fn listed(&self) -> Option<Program> {
        listed(self.name)
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        let gone = Command::new("reg")
            .args(["delete", &self.key, "/f"])
            .output();
        drop(gone);
    }
}

fn listed(name: &str) -> Option<Program> {
    let programs = WinPrograms::default()
        .list(&AtomicBool::new(false))
        .unwrap();
    programs.into_iter().find(|program| program.name == name)
}

fn start(program: &Program) -> Result<WinPrograms, UninstallError> {
    let mut programs = WinPrograms::default();
    programs.start(&program.id).map(|()| programs)
}

/// Waits for at most `most`.
fn wait(programs: &mut WinPrograms, program: &Program, most: Duration) -> Waited {
    let stop = AtomicBool::new(false);
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            let started = Instant::now();
            while !done.load(Ordering::Relaxed) && started.elapsed() < most {
                thread::sleep(Duration::from_millis(50));
            }
            stop.store(true, Ordering::Relaxed);
        });
        let waited = programs.wait(&program.id, &stop);
        done.store(true, Ordering::Relaxed);
        waited
    })
}

fn removes_itself(key: &str) -> String {
    format!(r#""{SYSTEM}\reg.exe" delete {key} /f"#)
}

const LONG: Duration = Duration::from_secs(60);

#[test]
#[ignore = "changes what is installed"]
fn a_program_of_the_user_and_one_of_all_users_go() {
    for (hive, name) in [("HKCU", "UnhoardTestUser"), ("HKLM", "UnhoardTestAll")] {
        let registered = Registered::new(hive, name, removes_itself);
        let program = registered.listed().expect("it is listed");
        assert_eq!(program.removal, RemovalWay::Own);

        let mut programs = start(&program).unwrap();

        assert_eq!(wait(&mut programs, &program, LONG), Waited::Gone, "{hive}");
        assert_eq!(registered.listed(), None);
        assert!(matches!(start(&program), Err(UninstallError::Missing)));
    }
}

#[test]
#[ignore = "changes what is installed"]
fn an_uninstaller_that_goes_on_from_a_copy_is_waited_for() {
    let registered = Registered::new("HKCU", "UnhoardTestCopy", |key| {
        format!(
            r#""{SYSTEM}\cmd.exe" /c start "" /min cmd /c "ping -n 6 127.0.0.1 >nul & reg delete {key} /f""#
        )
    });
    let program = registered.listed().expect("it is listed");
    let started = Instant::now();
    let mut programs = start(&program).unwrap();
    assert_eq!(wait(&mut programs, &program, LONG), Waited::Gone);
    assert!(started.elapsed() > Duration::from_secs(4));
}

#[test]
#[ignore = "changes what is installed"]
fn an_uninstaller_that_was_closed_leaves_the_program() {
    let registered = Registered::new("HKCU", "UnhoardTestClosed", |_| {
        format!(r#""{SYSTEM}\where.exe" cmd"#)
    });
    let program = registered.listed().expect("it is listed");
    let mut programs = start(&program).unwrap();
    let waited = wait(&mut programs, &program, Duration::from_secs(5));
    assert_eq!(waited, Waited::StillThere);
    assert!(registered.listed().is_some());
}

#[test]
#[ignore = "changes what is installed"]
fn a_program_that_changed_since_it_was_listed_is_not_started() {
    let registered = Registered::new("HKCU", "UnhoardTestChanged", removes_itself);
    let program = registered.listed().expect("it is listed");
    registered.write("DisplayVersion", "2");
    assert!(matches!(start(&program), Err(UninstallError::Changed)));
    thread::sleep(Duration::from_secs(3));
    assert!(registered.listed().is_some());
}

const MANIFEST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
  xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
  xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
  IgnorableNamespaces="uap rescap">
  <Identity Name="Unhoard.TestKite" Publisher="CN=Unhoard Test" Version="1.0.0.0" ProcessorArchitecture="x64"/>
  <Properties>
    <DisplayName>UnhoardTestStore</DisplayName>
    <PublisherDisplayName>Unhoard Test</PublisherDisplayName>
    <Logo>logo.png</Logo>
  </Properties>
  <Dependencies>
    <TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.17763.0" MaxVersionTested="10.0.26100.0"/>
  </Dependencies>
  <Resources><Resource Language="en-us"/></Resources>
  <Applications>
    <Application Id="App" Executable="kite.exe" EntryPoint="Windows.FullTrustApplication">
      <uap:VisualElements DisplayName="UnhoardTestStore" Description="Test"
        BackgroundColor="transparent" Square150x150Logo="logo.png" Square44x44Logo="logo.png"/>
    </Application>
  </Applications>
  <Capabilities><rescap:Capability Name="runFullTrust"/></Capabilities>
</Package>
"#;

#[test]
#[ignore = "changes what is installed"]
fn a_store_app_goes() {
    only_in_the_job();
    let folder = tempfile::tempdir().unwrap();
    let at = |name: &str| folder.path().join(name);
    fs::write(at("AppxManifest.xml"), MANIFEST).unwrap();
    fs::write(at("logo.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    fs::copy(Path::new(SYSTEM).join("where.exe"), at("kite.exe")).unwrap();
    // Without which only signed apps are taken.
    let unlock = r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock";
    let value = "AllowDevelopmentWithoutDevLicense";
    run(
        "reg",
        &[
            "add",
            unlock,
            "/v",
            value,
            "/t",
            "REG_DWORD",
            "/d",
            "1",
            "/f",
        ],
    );
    let register = format!(
        "$ErrorActionPreference='Stop'; Add-AppxPackage -Register '{}'",
        at("AppxManifest.xml").display()
    );
    run("powershell", &["-NoProfile", "-Command", &register]);

    let program = listed("UnhoardTestStore").expect("it is listed");
    assert_eq!(program.kind, ProgramKind::StoreApp);
    assert_eq!(program.removal, RemovalWay::System);
    let mut programs = start(&program).unwrap();
    assert_eq!(wait(&mut programs, &program, LONG), Waited::Gone);
    assert_eq!(listed("UnhoardTestStore"), None);
    assert!(matches!(start(&program), Err(UninstallError::Missing)));
}

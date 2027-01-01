//! The programs, listed and removed beside the scan.

use std::sync::mpsc::Sender;

use super::support::{Call, Harness, opened, target, tree};
use gigasift_app::host::HostError;
use gigasift_app::programs::{
    Listing, Outcome, Program, ProgramId, ProgramKind, ProgramsView, RemovalWay, Space, Told,
    Waited,
};
use gigasift_app::removal::RemovalMode;
use gigasift_app::{Command, Event, Submit};

type Listed = Result<Vec<Program>, HostError>;

fn program(name: &str) -> Program {
    Program {
        id: ProgramId::new(name.into(), 1),
        name: name.into(),
        publisher: None,
        version: None,
        folder: None,
        declared: Some(5),
        installed: None,
        last_used: None,
        kind: ProgramKind::Program,
        removal: RemovalWay::Own,
    }
}

fn listing(h: &Harness) -> Sender<Listed> {
    let Call::Listing(send) = h.calls.recv().unwrap() else {
        panic!("expected a list of programs");
    };
    send
}

fn waiting(h: &Harness) -> Sender<Waited> {
    let Call::Waiting(send) = h.calls.recv().unwrap() else {
        panic!("expected a wait for an uninstaller");
    };
    send
}

fn until(h: &mut Harness, wanted: &Listing) -> ProgramsView {
    h.until(|event| {
        matches!(event, Event::Programs(Told::Programs { listing, .. }) if listing == wanted)
    })
    .programs
}

fn ended(h: &mut Harness) -> ProgramsView {
    h.until(|event| matches!(event, Event::Programs(Told::Uninstalled(_))))
        .programs
}

fn listed() -> Harness {
    let mut h = Harness::new();
    h.submit(Command::ListPrograms);
    let list = vec![program("Atelier"), program("Kite")];
    listing(&h).send(Ok(list)).unwrap();
    until(&mut h, &Listing::Ready);
    h
}

fn uninstall(name: &str) -> Command {
    Command::Uninstall(program(name).id)
}

fn names(view: &ProgramsView) -> Vec<&str> {
    let programs = view.programs.iter();
    programs.map(|it| it.program.name.as_str()).collect()
}

#[test]
fn programs_are_shown_before_they_are_measured() {
    let mut h = Harness::new();
    h.submit(Command::ListPrograms);
    assert_eq!(h.app.view().programs.listing, Listing::Reading);
    assert_eq!(h.app.submit(Command::ListPrograms), Submit::Ignored);
    listing(&h).send(Ok(vec![program("Kite")])).unwrap();
    let first = until(&mut h, &Listing::Measuring);
    assert_eq!(first.programs[0].space, Space::Declared(5));
    let then = until(&mut h, &Listing::Ready);
    assert_eq!(then.programs[0].space, Space::Measured(7));
}

#[test]
fn a_failed_list_keeps_the_one_from_before() {
    let mut h = listed();
    h.submit(Command::ListPrograms);
    let error = HostError::ReadFailed("fixture".into());
    listing(&h).send(Err(error.clone())).unwrap();
    let view = until(&mut h, &Listing::Failed(error));
    assert_eq!(names(&view), ["Atelier", "Kite"]);
    h.submit(Command::ListPrograms);
    // A fault of the one who lists is told too, and does not stop what comes after.
    drop(listing(&h));
    h.until(|event| {
        matches!(event, Event::Programs(Told::Programs { listing, .. })
            if matches!(listing, Listing::Failed(_)))
    });
    h.submit(Command::ListPrograms);
    listing(&h).send(Ok(Vec::new())).unwrap();
    assert!(until(&mut h, &Listing::Ready).programs.is_empty());
}

#[test]
fn a_removed_program_leaves_the_list_and_it_is_read_again() {
    let mut h = listed();
    h.submit(uninstall("Kite"));
    assert!(h.app.view().programs.is_waiting());
    assert_eq!(h.app.submit(uninstall("Atelier")), Submit::Ignored);
    assert_eq!(h.app.submit(Command::ListPrograms), Submit::Ignored);
    assert_eq!(h.app.submit(Command::DismissUninstall), Submit::Ignored);
    waiting(&h).send(Waited::Gone).unwrap();
    // To tell what it left behind.
    listing(&h).send(Ok(vec![program("Atelier")])).unwrap();
    let view = ended(&mut h);
    assert_eq!(names(&view), ["Atelier"]);
    let end = view.removal.unwrap().end.unwrap();
    let left = Some(vec!["left".to_owned()]);
    assert_eq!(end.outcome, Outcome::Gone { left });
    listing(&h).send(Ok(vec![program("Atelier")])).unwrap();
    let view = until(&mut h, &Listing::Ready);
    assert!(view.removal.is_some());
    h.submit(Command::DismissUninstall);
    assert_eq!(h.app.view().programs.removal, None);
}

#[test]
fn opening_another_drive_does_not_lose_the_wait() {
    let mut h = listed();
    h.submit(uninstall("Kite"));
    let release = waiting(&h);
    let drive = target(1);
    let (_, open) = h.open(&drive);
    let scanned = tree(&[(2, 1, b"file", false, 9)]);
    open.send(Ok(opened(drive, scanned, false))).unwrap();
    let view = h.ready();
    assert!(view.programs.is_waiting());

    // Nothing else is removed meanwhile.
    let review = Command::Review {
        generation: view.scan.unwrap().generation,
        mode: RemovalMode::Recycle,
        limit: 9,
        row_if_empty: Some(h.row("file").key),
    };
    assert_eq!(h.app.submit(review), Submit::Ignored);

    release.send(Waited::Failed("busy".into())).unwrap();
    let end = ended(&mut h).removal.unwrap().end.unwrap();
    assert_eq!(end.outcome, Outcome::Failed("busy".into()));
}

#[test]
fn stopping_to_wait_leaves_the_program() {
    let mut h = listed();
    assert_eq!(h.app.submit(Command::StopWaiting), Submit::Ignored);
    h.submit(uninstall("Kite"));
    let _release = waiting(&h);
    h.submit(Command::StopWaiting);
    let view = ended(&mut h);
    assert_eq!(names(&view), ["Atelier", "Kite"]);
    let end = view.removal.unwrap().end.unwrap();
    assert_eq!(end.outcome, Outcome::StillThere);
}

#[test]
fn a_fault_while_waiting_is_not_taken_for_a_removal() {
    let mut h = listed();
    h.submit(uninstall("Kite"));
    drop(waiting(&h));
    let view = ended(&mut h);
    assert_eq!(names(&view), ["Atelier", "Kite"]);
    let end = view.removal.unwrap().end.unwrap();
    assert_eq!(end.outcome, Outcome::Unknown);
}

#[test]
fn what_is_not_listed_or_has_no_clear_uninstaller_is_not_started() {
    let mut h = Harness::new();
    h.submit(Command::ListPrograms);
    let unclear = Program {
        removal: RemovalWay::SettingsOnly,
        ..program("Kite")
    };
    listing(&h).send(Ok(vec![unclear])).unwrap();
    until(&mut h, &Listing::Ready);
    assert_eq!(h.app.submit(uninstall("Kite")), Submit::Ignored);
    assert_eq!(h.app.submit(uninstall("Lantern")), Submit::Ignored);
}

#[test]
fn closing_the_window_ends_the_wait() {
    let mut h = listed();
    h.submit(uninstall("Kite"));
    let _release = waiting(&h);
    let Harness { app, calls, .. } = h;
    drop(app);
    let stopped = |call| matches!(call, Call::WaitStopped);
    assert!(calls.iter().any(stopped));
}

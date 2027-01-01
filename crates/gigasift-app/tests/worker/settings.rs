//! Settings changed while the worker does something else.

use std::io;
use std::sync::mpsc::{self, Receiver, Sender};

use super::support::{Harness, opened, target, tree};
use gigasift_app::Event;
use gigasift_app::settings::{
    SettingChange, Settings, SettingsNotice, SettingsStore, Theme, Unusable,
};

struct FakeStore {
    loaded: Result<Settings, Unusable>,
    saves: Sender<(Settings, Sender<io::Result<()>>)>,
}

impl SettingsStore for FakeStore {
    fn load(&mut self) -> Result<Settings, Unusable> {
        self.loaded.clone()
    }

    fn save(&mut self, settings: &Settings) -> io::Result<()> {
        let (send, receive) = mpsc::channel();
        self.saves.send((settings.clone(), send)).unwrap();
        receive.recv().unwrap()
    }
}

type Saves = Receiver<(Settings, Sender<io::Result<()>>)>;

fn start(loaded: Result<Settings, Unusable>) -> (Harness, Saves) {
    let (saves, receive) = mpsc::channel();
    let store = Box::new(FakeStore { loaded, saves });
    (Harness::with_settings(store), receive)
}

fn themed(theme: Theme) -> Settings {
    let mut settings = Settings::default();
    settings.change(SettingChange::Theme(theme));
    settings
}

fn notice(h: &mut Harness) -> Option<SettingsNotice> {
    h.until(|event| matches!(event, Event::SettingsSaved(_)))
        .settings_notice
}

#[test]
fn saved_settings_are_there_from_the_start() {
    let (h, _saves) = start(Ok(themed(Theme::Light)));
    let view = h.app.view();
    assert_eq!(*view.settings, themed(Theme::Light));
    assert_eq!(view.settings_notice, None);
}

#[test]
fn a_change_does_not_wait_for_the_scan() {
    let (mut h, saves) = start(Ok(Settings::default()));
    let drive = target(1);
    let (_, release) = h.open(&drive);

    h.app.change_setting(SettingChange::Theme(Theme::Dark));
    assert_eq!(h.app.view().settings.theme, Theme::Dark);
    let (saved, end) = saves.recv().unwrap();
    assert_eq!(saved, themed(Theme::Dark));
    end.send(Ok(())).unwrap();
    assert_eq!(notice(&mut h), None);

    let sample = tree(&[(2, 1, b"file", false, 1)]);
    release.send(Ok(opened(drive, sample, false))).unwrap();
    h.ready();
    assert_eq!(h.app.view().settings.theme, Theme::Dark);
}

#[test]
fn a_change_to_the_same_value_saves_nothing() {
    let (mut h, saves) = start(Ok(Settings::default()));
    h.app.change_setting(SettingChange::Theme(Theme::System));
    h.app.change_setting(SettingChange::Reset);
    drop(h);
    assert!(saves.recv().is_err());
}

#[test]
fn the_window_is_told_when_settings_were_unusable_or_not_saved() {
    let (mut h, saves) = start(Err(Unusable));
    let view = h.app.view();
    assert_eq!(*view.settings, Settings::default());
    assert_eq!(view.settings_notice, Some(SettingsNotice::StartedAnew));

    h.app.change_setting(SettingChange::AskForRights(false));
    let (_, end) = saves.recv().unwrap();
    end.send(Err(io::ErrorKind::StorageFull.into())).unwrap();
    assert_eq!(notice(&mut h), Some(SettingsNotice::NotSaved));
    assert!(!h.app.view().settings.ask_for_rights, "still in force");

    h.app.change_setting(SettingChange::AskForRights(true));
    let (_, end) = saves.recv().unwrap();
    end.send(Ok(())).unwrap();
    assert_eq!(notice(&mut h), None);
}

#[test]
fn closing_waits_for_the_last_change() {
    let (mut h, saves) = start(Ok(Settings::default()));
    h.app.change_setting(SettingChange::Theme(Theme::Light));
    let (_, end) = saves.recv().unwrap();
    // These two pile up behind the first save.
    h.app.change_setting(SettingChange::Theme(Theme::System));
    h.app.change_setting(SettingChange::Theme(Theme::Dark));
    let rest = std::thread::spawn(move || {
        end.send(Ok(())).unwrap();
        let mut all = Vec::new();
        while let Ok((saved, end)) = saves.recv() {
            all.push(saved);
            end.send(Ok(())).unwrap();
        }
        all
    });
    drop(h);
    assert_eq!(rest.join().unwrap(), [themed(Theme::Dark)]);
}

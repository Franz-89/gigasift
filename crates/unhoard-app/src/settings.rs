//! What the user chose for the window, and how it is kept between runs.
//!
//! The saved text is JSON that a person can read. What is wrong in one value costs only that
//! value, which goes back to where it started.

#[cfg(test)]
mod tests;

use std::io;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};

use serde_json::{Map, Value, json};
use unhoard_dupes::Options;
use unhoard_rules::Thresholds;

const VERSION: u64 = 1;
const KIB: u64 = 1 << 10;
const MIB: u64 = 1 << 20;
const TIB: u64 = 1 << 40;
/// Ten years.
const MOST_DAYS: u64 = 3650;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Theme {
    /// As the system has it.
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    const fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// A size in bytes, or a number of days, from which something is looked at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Amount {
    DuplicateSize,
    LargeFileSize,
    LargeFileDays,
    OldDownloadSize,
    OldDownloadDays,
    InstallerDays,
    ProjectDays,
    StillFolderSize,
    StillFolderDays,
}

impl Amount {
    pub const ALL: [Self; 9] = [
        Self::DuplicateSize,
        Self::LargeFileSize,
        Self::LargeFileDays,
        Self::OldDownloadSize,
        Self::OldDownloadDays,
        Self::InstallerDays,
        Self::ProjectDays,
        Self::StillFolderSize,
        Self::StillFolderDays,
    ];

    pub const fn is_size(self) -> bool {
        matches!(
            self,
            Self::DuplicateSize
                | Self::LargeFileSize
                | Self::OldDownloadSize
                | Self::StillFolderSize
        )
    }

    /// The value of a new installation, the same as that of the command line.
    pub fn initial(self) -> u64 {
        let rules = Thresholds::default();
        match self {
            Self::DuplicateSize => Options::default().min_size,
            Self::LargeFileSize => rules.large_file_bytes,
            Self::LargeFileDays => rules.large_file_days.into(),
            Self::OldDownloadSize => rules.old_download_bytes,
            Self::OldDownloadDays => rules.old_download_days.into(),
            Self::InstallerDays => rules.installer_days.into(),
            Self::ProjectDays => rules.project_still_days.into(),
            Self::StillFolderSize => rules.still_folder_bytes,
            Self::StillFolderDays => rules.still_folder_days.into(),
        }
    }

    pub fn limits(self) -> RangeInclusive<u64> {
        match self {
            Self::DuplicateSize => KIB..=TIB,
            // What a still project can make again is proposed as safe: the wait before that can
            // grow, and never shrink.
            Self::ProjectDays => self.initial()..=MOST_DAYS,
            _ if self.is_size() => MIB..=TIB,
            _ => 1..=MOST_DAYS,
        }
    }

    const fn key(self) -> &'static str {
        match self {
            Self::DuplicateSize => "duplicate_bytes",
            Self::LargeFileSize => "large_file_bytes",
            Self::LargeFileDays => "large_file_days",
            Self::OldDownloadSize => "old_download_bytes",
            Self::OldDownloadDays => "old_download_days",
            Self::InstallerDays => "installer_days",
            Self::ProjectDays => "project_still_days",
            Self::StillFolderSize => "still_folder_bytes",
            Self::StillFolderDays => "still_folder_days",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Settings {
    pub theme: Theme,
    /// Whether to ask for the rights of an administrator when the program starts.
    pub ask_for_rights: bool,
    amounts: [u64; Amount::ALL.len()],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            ask_for_rights: true,
            amounts: Amount::ALL.map(Amount::initial),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingChange {
    Theme(Theme),
    AskForRights(bool),
    /// Brought within [`Amount::limits`].
    Amount(Amount, u64),
    /// Everything as in a new installation.
    Reset,
}

/// The saved text is not that of the settings of this version.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Unusable;

impl Settings {
    pub const fn amount(&self, amount: Amount) -> u64 {
        self.amounts[amount as usize]
    }

    pub fn change(&mut self, change: SettingChange) {
        match change {
            SettingChange::Theme(theme) => self.theme = theme,
            SettingChange::AskForRights(ask) => self.ask_for_rights = ask,
            SettingChange::Amount(amount, value) => {
                let limits = amount.limits();
                self.amounts[amount as usize] = value.clamp(*limits.start(), *limits.end());
            }
            SettingChange::Reset => *self = Self::default(),
        }
    }

    pub fn to_json(&self) -> String {
        let mut values = Map::new();
        values.insert("version".into(), json!(VERSION));
        values.insert("theme".into(), json!(self.theme.key()));
        values.insert("ask_for_rights".into(), json!(self.ask_for_rights));
        for amount in Amount::ALL {
            values.insert(amount.key().into(), json!(self.amount(amount)));
        }
        format!("{:#}\n", Value::Object(values))
    }

    /// A value that is missing, of another kind or out of its limits is the initial one.
    pub fn from_json(text: &[u8]) -> Result<Self, Unusable> {
        let values: Map<String, Value> = serde_json::from_slice(text).map_err(|_| Unusable)?;
        if values.get("version").and_then(Value::as_u64) != Some(VERSION) {
            return Err(Unusable);
        }
        let mut settings = Self::default();
        if let Some(name) = values.get("theme").and_then(Value::as_str)
            && let Some(theme) = Theme::ALL.into_iter().find(|theme| theme.key() == name)
        {
            settings.theme = theme;
        }
        if let Some(ask) = values.get("ask_for_rights").and_then(Value::as_bool) {
            settings.ask_for_rights = ask;
        }
        for amount in Amount::ALL {
            if let Some(value) = values.get(amount.key()).and_then(Value::as_u64)
                && amount.limits().contains(&value)
            {
                settings.amounts[amount as usize] = value;
            }
        }
        Ok(settings)
    }
}

/// Where the settings are kept between runs.
pub trait SettingsStore: Send + 'static {
    /// The initial settings if nothing was saved. Called once, before any save.
    fn load(&mut self) -> Result<Settings, Unusable>;

    /// Replaces what was saved in one step. What [`Self::load`] could not use is put aside
    /// first, and if that fails nothing is replaced.
    fn save(&mut self, settings: &Settings) -> io::Result<()>;
}

/// Keeps nothing.
pub struct NoStore;

impl SettingsStore for NoStore {
    fn load(&mut self) -> Result<Settings, Unusable> {
        Ok(Settings::default())
    }

    fn save(&mut self, _: &Settings) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsNotice {
    /// What was saved could not be used, so the initial settings are in force.
    StartedAnew,
    /// The settings in force will be lost when the program ends.
    NotSaved,
}

/// Saves on a thread of its own: a disk can take long, and the worker may be busy scanning.
pub(crate) struct Saver {
    /// `None` only while closing.
    queue: Option<Sender<Arc<Settings>>>,
    thread: Option<JoinHandle<()>>,
}

impl Saver {
    /// `saved` is told how each save ended, on that thread.
    pub fn start(
        mut store: Box<dyn SettingsStore>,
        saved: impl Fn(bool) + Send + 'static,
    ) -> io::Result<Self> {
        let (queue, waiting) = mpsc::channel::<Arc<Settings>>();
        let thread = thread::Builder::new()
            .name("unhoard-settings".into())
            .spawn(move || {
                while let Ok(mut settings) = waiting.recv() {
                    // Only the last ones count.
                    while let Ok(newer) = waiting.try_recv() {
                        settings = newer;
                    }
                    saved(store.save(&settings).is_ok());
                }
            })?;
        Ok(Self {
            queue: Some(queue),
            thread: Some(thread),
        })
    }

    /// Whether the thread is there to save them.
    pub fn save(&self, settings: Arc<Settings>) -> bool {
        self.queue
            .as_ref()
            .is_some_and(|queue| queue.send(settings).is_ok())
    }
}

impl Drop for Saver {
    /// Waits for the last save.
    fn drop(&mut self) {
        self.queue = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

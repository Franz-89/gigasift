//! What the user chose for the window, and how it is kept between runs.
//!
//! The saved text is JSON that a person can read. What is wrong in one value costs only that
//! value, which goes back to where it started.

mod ignored;
#[cfg(test)]
mod tests;

use std::io;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};

use gigasift_core::tree::{NodeId, Tree};
use gigasift_dupes::Options;
use gigasift_rules::Thresholds;
use serde_json::{Map, Value, json};

use crate::programs::LittleUse;
use crate::shrink::advice::Least;

pub use ignored::nodes_at;
pub(crate) use ignored::path_of;

const VERSION: u64 = 1;
const KIB: u64 = 1 << 10;
const MIB: u64 = 1 << 20;
const TIB: u64 = 1 << 40;
/// The most items that can be ignored: each is looked for in every scan.
pub const MOST_IGNORED: usize = 1000;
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
    ProgramSize,
    ProgramDays,
    ShrinkSize,
    /// What compressing a folder has to save, of what it takes.
    ShrinkPercent,
}

/// What an [`Amount`] counts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unit {
    Bytes,
    Days,
    Percent,
}

impl Amount {
    pub const ALL: [Self; 13] = [
        Self::DuplicateSize,
        Self::LargeFileSize,
        Self::LargeFileDays,
        Self::OldDownloadSize,
        Self::OldDownloadDays,
        Self::InstallerDays,
        Self::ProjectDays,
        Self::StillFolderSize,
        Self::StillFolderDays,
        Self::ProgramSize,
        Self::ProgramDays,
        Self::ShrinkSize,
        Self::ShrinkPercent,
    ];

    pub const fn unit(self) -> Unit {
        match self {
            Self::DuplicateSize
            | Self::LargeFileSize
            | Self::OldDownloadSize
            | Self::StillFolderSize
            | Self::ProgramSize
            | Self::ShrinkSize => Unit::Bytes,
            Self::LargeFileDays
            | Self::OldDownloadDays
            | Self::InstallerDays
            | Self::ProjectDays
            | Self::StillFolderDays
            | Self::ProgramDays => Unit::Days,
            Self::ShrinkPercent => Unit::Percent,
        }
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
            Self::ProgramSize => LittleUse::default().bytes,
            Self::ProgramDays => LittleUse::default().days.into(),
            Self::ShrinkSize => Least::default().bytes,
            Self::ShrinkPercent => Least::default().percent,
        }
    }

    pub fn limits(self) -> RangeInclusive<u64> {
        match self {
            Self::DuplicateSize => KIB..=TIB,
            // What a still project can make again is proposed as safe: the wait before that can
            // grow, and never shrink.
            Self::ProjectDays => self.initial()..=MOST_DAYS,
            _ => match self.unit() {
                Unit::Bytes => MIB..=TIB,
                Unit::Days => 1..=MOST_DAYS,
                Unit::Percent => 5..=90,
            },
        }
    }

    /// The next round value after `value`, or before it, within the limits.
    pub fn step(self, value: u64, up: bool) -> Option<u64> {
        const DAYS: [u64; 15] = [
            1, 3, 7, 14, 30, 60, 90, 120, 180, 270, 365, 730, 1095, 1825, MOST_DAYS,
        ];
        let sizes = [KIB, MIB, 1 << 30, TIB]
            .into_iter()
            .flat_map(|unit| [1, 2, 5, 10, 20, 50, 100, 200, 500].map(|count| count * unit));
        let rounds: Vec<_> = match self.unit() {
            Unit::Bytes => sizes.collect(),
            Unit::Days => DAYS.into(),
            Unit::Percent => (1..=20).map(|step| step * 5).collect(),
        };
        let limits = self.limits();
        let mut within = rounds.into_iter().filter(|round| limits.contains(round));
        if up {
            within.find(|&round| round > value)
        } else {
            within.rfind(|&round| round < value)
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
            Self::ProgramSize => "program_bytes",
            Self::ProgramDays => "program_days",
            Self::ShrinkSize => "compress_bytes",
            Self::ShrinkPercent => "compress_percent",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Settings {
    pub theme: Theme,
    /// Whether to ask for the rights of an administrator when the program starts.
    pub ask_for_rights: bool,
    amounts: [u64; Amount::ALL.len()],
    /// Full paths, in the order they were chosen.
    ignored: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            ask_for_rights: true,
            amounts: Amount::ALL.map(Amount::initial),
            ignored: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SettingChange {
    Theme(Theme),
    AskForRights(bool),
    /// Brought within [`Amount::limits`].
    Amount(Amount, u64),
    /// A full path, never suggested again. Nothing changes past [`MOST_IGNORED`].
    Ignore(String),
    StopIgnoring(String),
    /// Everything as in a new installation, but for what is ignored.
    Reset,
}

/// What a search is to keep to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Limits {
    pub rules: Thresholds,
    /// The smallest duplicates.
    pub duplicate_bytes: u64,
    /// In the tree that is searched. What they hold is ignored too.
    pub ignored: Vec<NodeId>,
}

impl Default for Limits {
    /// Those of a new installation.
    fn default() -> Self {
        Self {
            rules: Thresholds::default(),
            duplicate_bytes: Amount::DuplicateSize.initial(),
            ignored: Vec::new(),
        }
    }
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
            SettingChange::Ignore(path) => {
                if self.ignored.len() < MOST_IGNORED && !self.ignored.contains(&path) {
                    self.ignored.push(path);
                }
            }
            SettingChange::StopIgnoring(path) => self.ignored.retain(|ignored| *ignored != path),
            SettingChange::Reset => {
                *self = Self {
                    ignored: std::mem::take(&mut self.ignored),
                    ..Self::default()
                };
            }
        }
    }

    /// Whether [`SettingChange::Reset`] would change nothing.
    pub fn is_initial(&self) -> bool {
        let initial = Self::default();
        (self.theme, self.ask_for_rights, self.amounts)
            == (initial.theme, initial.ask_for_rights, initial.amounts)
    }

    pub fn ignored(&self) -> &[String] {
        &self.ignored
    }

    pub fn thresholds(&self) -> Thresholds {
        // Within the limits, and so within the type.
        let days = |amount| u32::try_from(self.amount(amount)).unwrap_or(u32::MAX);
        Thresholds {
            large_file_bytes: self.amount(Amount::LargeFileSize),
            large_file_days: days(Amount::LargeFileDays),
            old_download_bytes: self.amount(Amount::OldDownloadSize),
            old_download_days: days(Amount::OldDownloadDays),
            installer_days: days(Amount::InstallerDays),
            project_still_days: days(Amount::ProjectDays),
            still_folder_bytes: self.amount(Amount::StillFolderSize),
            still_folder_days: days(Amount::StillFolderDays),
            ..Thresholds::default()
        }
    }

    /// From where on a program is pointed out.
    pub fn little_use(&self) -> LittleUse {
        LittleUse {
            bytes: self.amount(Amount::ProgramSize),
            days: u32::try_from(self.amount(Amount::ProgramDays)).unwrap_or(u32::MAX),
        }
    }

    /// From where on a folder is worth compressing.
    pub fn least_shrunk(&self) -> Least {
        Least {
            bytes: self.amount(Amount::ShrinkSize),
            percent: self.amount(Amount::ShrinkPercent),
        }
    }

    pub(crate) fn limits(&self, tree: &Tree) -> Limits {
        Limits {
            rules: self.thresholds(),
            duplicate_bytes: self.amount(Amount::DuplicateSize),
            ignored: self.ignored_in(tree),
        }
    }

    pub(crate) fn ignored_in(&self, tree: &Tree) -> Vec<NodeId> {
        let paths = self.ignored.iter();
        paths.flat_map(|path| nodes_at(tree, path)).collect()
    }

    pub fn to_json(&self) -> String {
        let mut values = Map::new();
        values.insert("version".into(), json!(VERSION));
        values.insert("theme".into(), json!(self.theme.key()));
        values.insert("ask_for_rights".into(), json!(self.ask_for_rights));
        for amount in Amount::ALL {
            values.insert(amount.key().into(), json!(self.amount(amount)));
        }
        values.insert("ignored".into(), json!(self.ignored));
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
        if let Some(paths) = values.get("ignored").and_then(Value::as_array) {
            for path in paths.iter().filter_map(Value::as_str) {
                settings.change(SettingChange::Ignore(path.to_owned()));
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
    /// An item could not be ignored: its name is not text, or too many already are.
    NotIgnored,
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
            .name("gigasift-settings".into())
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

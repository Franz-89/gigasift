//! The programs installed on the computer, for the command line and the window.

use std::cmp::Ordering;

use gigasift_actions::{Ending, Ticket};
use gigasift_core::scan::Progress;

use crate::display::printable;
use crate::host::{HostError, LocalDateTime};

mod advice;
pub(crate) mod desk;
pub(crate) mod known;
mod leftovers;
mod page;
mod size;
#[cfg(test)]
mod tests;
mod uninstall;

pub use advice::{LittleUse, little_used};
pub use desk::{Listing, ProgramsView, Removal, Told};
pub use leftovers::leftovers;
pub use page::{ProgramRow, ProgramsFilter, program_rows};
pub use size::{measure, measure_with};
pub use uninstall::{Outcome, Uninstalled, uninstall};

/// Goes to the thread that reads the programs, away from the [`Host`](crate::host::Host).
pub trait Programs: Send {
    /// In any order, each once. What cannot be removed from here in any way is left out.
    /// Cancelling `progress` gives [`HostError::Cancelled`].
    fn list(&mut self, progress: &Progress) -> Result<Vec<Program>, HostError>;

    /// The space of each, in the same order, as [`measure_with`] shares it out. `None` if
    /// `progress` was cancelled.
    fn measure(&mut self, programs: &[Program], progress: &Progress) -> Option<Vec<Space>>;

    /// As [`Host::local_date`](crate::host::Host::local_date).
    fn local_date(&self, unix_seconds: i64) -> Option<LocalDateTime>;

    /// Starts to remove a program that was listed, unless it has changed since. An uninstaller
    /// asks the user on its own, with the normal rights of the user.
    fn start(&mut self, id: &ProgramId) -> Result<(), UninstallError>;

    /// Waits for a program that [`start`](Self::start) was called for, for as long as it takes:
    /// nobody tells when the user closes an uninstaller. Cancelling `stop` ends the wait and
    /// nothing else.
    fn wait(&mut self, id: &ProgramId, stop: &Progress) -> Waited;

    /// Writes in the log of operations that a program is about to be removed, or says why it cannot.
    fn log_start(&mut self, listed: &ListedProgram) -> Result<Ticket, String>;

    fn log_end(&mut self, ticket: Ticket, ending: &Ending) -> Result<(), String>;

    /// [`leftovers`] of a program that is gone. `others` are those that are there now. `None` if it
    /// cannot be told.
    fn left_behind(&mut self, program: &Program, others: &[Program]) -> Option<Vec<String>>;
}

/// Nothing was started.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UninstallError {
    /// It is not installed any more.
    Missing,
    /// It is not as it was listed, such as after an update.
    Changed,
    /// How to start its uninstaller is not clear.
    Unsupported,
    /// The desktop, which starts it with the normal rights of the user, is not running.
    NoDesktop,
    /// The system does not let it be removed.
    Refused,
    /// What the system said.
    System(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Waited {
    Gone,
    /// The wait was stopped, and the program is still there.
    StillThere,
    /// The system could not remove it, and why.
    Failed(String),
    /// Whether it is still there cannot be told.
    Unknown,
}

pub(crate) struct NoPrograms;

impl Programs for NoPrograms {
    fn list(&mut self, _: &Progress) -> Result<Vec<Program>, HostError> {
        Err(HostError::Unsupported("no list of programs".into()))
    }

    fn start(&mut self, _: &ProgramId) -> Result<(), UninstallError> {
        Err(UninstallError::Unsupported)
    }

    fn measure(&mut self, _: &[Program], _: &Progress) -> Option<Vec<Space>> {
        None
    }

    fn wait(&mut self, _: &ProgramId, _: &Progress) -> Waited {
        Waited::Unknown
    }

    fn local_date(&self, _: i64) -> Option<LocalDateTime> {
        None
    }

    fn log_start(&mut self, _: &ListedProgram) -> Result<Ticket, String> {
        Err("no log".into())
    }

    fn log_end(&mut self, _: Ticket, _: &Ending) -> Result<(), String> {
        Ok(())
    }

    fn left_behind(&mut self, _: &Program, _: &[Program]) -> Option<Vec<String>> {
        None
    }
}

/// A program as it was when it was listed, meaningful only to the host that issued it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ProgramId {
    /// Where the host finds it again.
    key: String,
    /// Of all that the system said about it: another one means that it has changed since.
    fingerprint: u64,
}

impl ProgramId {
    pub fn new(key: String, fingerprint: u64) -> Self {
        Self { key, fingerprint }
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgramKind {
    Program,
    /// From the store of the system.
    StoreApp,
    /// What other programs need to work, such as a shared library or a driver.
    Component,
}

/// Who removes a program.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemovalWay {
    /// Its own uninstaller, with its own windows.
    Own,
    /// The system, asked by Gigasift.
    System,
    /// Only the settings of the system, as how to start its uninstaller is not clear.
    SettingsOnly,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Program {
    pub id: ProgramId,
    pub name: String,
    pub publisher: Option<String>,
    pub version: Option<String>,
    /// The full path of its own folder, spelled as in the tree of a scan. `None` also where it is
    /// not all text.
    pub folder: Option<String>,
    /// The size in bytes that the program says to have, often wrong.
    pub declared: Option<u64>,
    /// Unix seconds.
    pub installed: Option<i64>,
    /// Unix seconds, from the traces that the system keeps. `None` means that there is none, not
    /// that the program was never used.
    pub last_used: Option<i64>,
    pub kind: ProgramKind,
    pub removal: RemovalWay,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Space {
    /// Allocated on the disk by the folder of the program.
    Measured(u64),
    /// Only what the program says.
    Declared(u64),
    #[default]
    Unknown,
}

impl Space {
    pub fn bytes(self) -> Option<u64> {
        match self {
            Self::Measured(bytes) | Self::Declared(bytes) => Some(bytes),
            Self::Unknown => None,
        }
    }
}

/// A program with what was found out about it, ready to be shown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListedProgram {
    pub program: Program,
    pub space: Space,
    /// In the time of the PC, where they are to be shown in a window.
    pub used_on: Option<LocalDateTime>,
    pub installed_on: Option<LocalDateTime>,
}

impl ListedProgram {
    /// Texts come from whoever made the program, so what cannot be seen in them is spelled out.
    pub fn new(mut program: Program, space: Space) -> Self {
        program.name = printable(program.name.trim());
        for text in [&mut program.publisher, &mut program.version] {
            *text = text
                .take()
                .map(|text| printable(text.trim()))
                .filter(|text| !text.is_empty());
        }
        Self {
            program,
            space,
            used_on: None,
            installed_on: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ProgramColumn {
    Name,
    Publisher,
    Space,
    LastUsed,
    Installed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProgramOrder {
    pub column: ProgramColumn,
    pub descending: bool,
}

impl Default for ProgramOrder {
    fn default() -> Self {
        Self {
            column: ProgramColumn::Space,
            descending: true,
        }
    }
}

/// As [`compare_programs`].
pub fn sort_programs(programs: &mut [ListedProgram], order: ProgramOrder) {
    programs.sort_by(|a, b| compare_programs(a, b, order));
}

/// What is not known comes last in both directions. Equal ones go by name, from A to Z.
fn compare_programs(a: &ListedProgram, b: &ListedProgram, order: ProgramOrder) -> Ordering {
    let name = |listed: &ListedProgram| listed.program.name.to_lowercase();
    let directed = |ordering: Ordering| {
        if order.descending {
            ordering.reverse()
        } else {
            ordering
        }
    };
    let (one, other) = (&a.program, &b.program);
    let by_column = match order.column {
        ProgramColumn::Name => directed(name(a).cmp(&name(b))),
        ProgramColumn::Publisher => {
            let publisher = |program: &Program| {
                let publisher = program.publisher.as_ref();
                publisher.map(|text| text.to_lowercase())
            };
            known_first(publisher(one), publisher(other), directed)
        }
        ProgramColumn::Space => known_first(a.space.bytes(), b.space.bytes(), directed),
        ProgramColumn::LastUsed => known_first(one.last_used, other.last_used, directed),
        ProgramColumn::Installed => known_first(one.installed, other.installed, directed),
    };
    by_column
        .then_with(|| name(a).cmp(&name(b)))
        .then_with(|| one.id.key.cmp(&other.id.key))
}

fn known_first<T: Ord>(
    a: Option<T>,
    b: Option<T>,
    directed: impl Fn(Ordering) -> Ordering,
) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => directed(a.cmp(&b)),
        (a, b) => b.is_some().cmp(&a.is_some()),
    }
}

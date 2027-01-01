//! The programs in the window, on a thread of their own: an uninstaller can stay open for long, and
//! nothing of this depends on what was scanned.

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Weak};
use std::thread;

use gigasift_core::scan::Progress;

use super::{ListedProgram, Outcome, Program, Programs, Space, Uninstalled, uninstall};
use crate::host::HostError;
use crate::session::Event;
use crate::worker::Publisher;

/// What the window shows of the programs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProgramsView {
    pub listing: Listing,
    /// In no order. Those from before stay while they are read again.
    pub programs: Arc<[ListedProgram]>,
    /// The last one that was asked for, until it is dismissed.
    pub removal: Option<Removal>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Listing {
    #[default]
    None,
    Reading,
    /// They are all there, with the size that they say until it is measured.
    Measuring,
    Ready,
    Failed(HostError),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Removal {
    pub listed: ListedProgram,
    /// `None` while it is waited for.
    pub end: Option<Uninstalled>,
}

impl ProgramsView {
    pub fn is_waiting(&self) -> bool {
        self.removal.as_ref().is_some_and(|it| it.end.is_none())
    }

    pub(crate) fn is_reading(&self) -> bool {
        matches!(self.listing, Listing::Reading | Listing::Measuring)
    }

    /// Takes in what the thread tells.
    pub(crate) fn follow(&mut self, told: &Told) {
        match told {
            Told::Programs { listing, programs } => {
                self.listing = listing.clone();
                if let Some(programs) = programs {
                    self.programs = Arc::clone(programs);
                }
            }
            Told::Uninstalled(end) => {
                let Some(removal) = &mut self.removal else {
                    return;
                };
                if matches!(end.outcome, Outcome::Gone { .. }) {
                    let gone = &removal.listed.program.id;
                    let left = self.programs.iter().filter(|it| it.program.id != *gone);
                    self.programs = left.cloned().collect();
                }
                removal.end = Some(end.clone());
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Told {
    Programs {
        listing: Listing,
        /// If they are others than before.
        programs: Option<Arc<[ListedProgram]>>,
    },
    Uninstalled(Uninstalled),
}

enum Ask {
    List,
    Uninstall(Box<ListedProgram>, Arc<Progress>),
}

/// Dropping it stops to wait, and the thread ends on its own.
pub(crate) struct Desk {
    asks: Sender<Ask>,
    reading: Arc<Progress>,
    waiting: Option<Arc<Progress>>,
}

impl Desk {
    pub fn start(programs: Box<dyn Programs>, events: Weak<Publisher>) -> io::Result<Self> {
        let (asks, asked) = mpsc::channel();
        let reading = Arc::new(Progress::default());
        let stop = Arc::clone(&reading);
        thread::Builder::new()
            .name("gigasift-programs".into())
            .spawn(move || run(programs, &asked, &stop, &events))?;
        Ok(Self {
            asks,
            reading,
            waiting: None,
        })
    }

    /// Whether there is still someone to ask.
    pub fn list(&self) -> bool {
        self.asks.send(Ask::List).is_ok()
    }

    pub fn uninstall(&mut self, listed: ListedProgram) -> bool {
        let stop = Arc::new(Progress::default());
        self.waiting = Some(Arc::clone(&stop));
        self.asks.send(Ask::Uninstall(listed.into(), stop)).is_ok()
    }

    pub fn stop_waiting(&self) {
        if let Some(waiting) = &self.waiting {
            waiting.cancel();
        }
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.reading.cancel();
        self.stop_waiting();
    }
}

fn run(
    mut programs: Box<dyn Programs>,
    asked: &Receiver<Ask>,
    stop: &Progress,
    events: &Weak<Publisher>,
) {
    let tell = |told: Told| {
        if let Some(events) = events.upgrade() {
            events.emit(0, Event::Programs(told));
        }
    };
    while let Ok(ask) = asked.recv() {
        if stop.is_cancelled() {
            return;
        }
        if let Ask::Uninstall(listed, waiting) = ask {
            let end = guarded(|| uninstall(programs.as_mut(), &listed, &waiting, || {}));
            let end = end.unwrap_or(Uninstalled {
                outcome: Outcome::Unknown,
                unlogged: None,
                freed: None,
            });
            tell(Told::Uninstalled(end));
        }
        // After a removal too: it can take others with it.
        if guarded(|| list(programs.as_mut(), stop, &tell)).is_none() {
            let error = HostError::ReadFailed("internal error".into());
            tell(Told::Programs {
                listing: Listing::Failed(error),
                programs: None,
            });
        }
    }
}

/// `None` after a fault, which must not leave the window waiting forever.
fn guarded<T>(act: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(act)).ok()
}

fn list(programs: &mut dyn Programs, stop: &Progress, tell: &impl Fn(Told)) {
    tell(Told::Programs {
        listing: Listing::Reading,
        programs: None,
    });
    let found = match programs.list(stop) {
        Ok(found) => found,
        Err(error) => {
            return tell(Told::Programs {
                listing: Listing::Failed(error),
                programs: None,
            });
        }
    };
    let declared = found
        .iter()
        .map(|program| program.declared.map_or(Space::Unknown, Space::Declared));
    tell(Told::Programs {
        listing: Listing::Measuring,
        programs: Some(listed(programs, &found, declared)),
    });
    if let Some(spaces) = programs.measure(&found, stop) {
        tell(Told::Programs {
            listing: Listing::Ready,
            programs: Some(listed(programs, &found, spaces)),
        });
    }
}

fn listed(
    programs: &dyn Programs,
    found: &[Program],
    spaces: impl IntoIterator<Item = Space>,
) -> Arc<[ListedProgram]> {
    let all = found.iter().cloned().zip(spaces);
    let day = |time: Option<i64>| time.and_then(|time| programs.local_date(time));
    all.map(|(program, space)| ListedProgram {
        used_on: day(program.last_used),
        installed_on: day(program.installed),
        ..ListedProgram::new(program, space)
    })
    .collect()
}

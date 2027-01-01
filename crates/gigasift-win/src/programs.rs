//! The programs installed on this PC. Nothing here changes any of them.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gigasift_actions::{Ending, Ticket};
use gigasift_app::display::printable;
use gigasift_app::host::{HostError, LocalDateTime};
use gigasift_app::programs::{
    ListedProgram, Program, ProgramId, Programs, Space, UninstallError, Waited,
};
use gigasift_core::scan::Progress;

use windows_sys::Win32::UI::Shell::{
    FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX64, FOLDERID_ProgramFilesX86,
    FOLDERID_UserProgramFiles,
};

use self::folder::{General, below, look, own_folder};
use self::last_use::{Traces, Used, program_names};
use self::store_apps::{Removed, is_app};
use crate::act::places::system::{known_folder, known_folders};
use crate::shell::Apartment;

mod command;
mod folder;
mod last_use;
mod left;
mod measure;
mod registered;
mod start;
mod store_apps;

use crate::act::{log_uninstall, log_uninstalled};
use crate::display::local_date;
use measure::measure_folders;

#[derive(Default)]
pub struct WinPrograms {
    /// The Store app that Windows is removing.
    removing: Option<(ProgramId, Receiver<Removed>)>,
}

/// A program with what tells its traces.
struct Found {
    program: Program,
    folder: Option<PathBuf>,
    family: Option<String>,
}

/// The folders that hold an installed program in each of theirs: those of the PC, and the one of
/// this user. What Windows does not tell is left out.
pub fn program_folders() -> Vec<String> {
    let folders = [
        &FOLDERID_ProgramFiles,
        &FOLDERID_ProgramFilesX86,
        &FOLDERID_ProgramFilesX64,
        &FOLDERID_UserProgramFiles,
    ];
    let folders = folders.into_iter().filter_map(|id| known_folder(id).ok()?);
    let mut folders: Vec<_> = folders
        .filter_map(|path| path.into_os_string().into_string().ok())
        .collect();
    folders.sort();
    folders.dedup();
    folders
}

/// How often to look whether a program is gone.
const LOOK: Duration = Duration::from_millis(500);
/// An update removes the entry and puts it back.
const SETTLED: u32 = 6;

impl Programs for WinPrograms {
    fn start(&mut self, id: &ProgramId) -> Result<(), UninstallError> {
        let system = |error: io::Error| UninstallError::System(printable(&error.to_string()));
        let _apartment = Apartment::enter().map_err(system)?;
        if is_app(id.key()) {
            self.removing = Some((id.clone(), store_apps::remove(id.key())?));
            return Ok(());
        }
        let entry = registered::entry(id.key());
        start::start(id, entry, &|path| path.is_file(), start::through_explorer)
    }

    fn measure(&mut self, programs: &[Program], progress: &Progress) -> Option<Vec<Space>> {
        measure_folders(programs, progress)
    }

    fn local_date(&self, unix_seconds: i64) -> Option<LocalDateTime> {
        local_date(unix_seconds)
    }

    fn log_start(&mut self, listed: &ListedProgram) -> Result<Ticket, String> {
        log_uninstall(&listed.program.name, listed.space.bytes().unwrap_or(0))
            .map_err(|error| printable(&error.to_string()))
    }

    fn log_end(&mut self, ticket: Ticket, ending: &Ending) -> Result<(), String> {
        log_uninstalled(ticket, ending).map_err(|error| printable(&error.to_string()))
    }

    fn left_behind(&mut self, program: &Program, others: &[Program]) -> Option<Vec<String>> {
        left::left_behind(program, others).ok()
    }

    fn wait(&mut self, id: &ProgramId, stop: &Progress) -> Waited {
        let stopped = || stop.is_cancelled();
        if !is_app(id.key()) {
            return wait_until_gone(|| is_registered(id.key()), stopped, || thread::sleep(LOOK));
        }
        let told = self.removing.take().filter(|(removing, _)| removing == id);
        while let Some((_, told)) = &told
            && !stopped()
        {
            match told.recv_timeout(LOOK) {
                Ok(Err(why)) => return Waited::Failed(why),
                Ok(Ok(())) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        match store_apps::is_there(id.key()) {
            Ok(true) => Waited::StillThere,
            Ok(false) => Waited::Gone,
            Err(_) => Waited::Unknown,
        }
    }

    fn list(&mut self, progress: &Progress) -> Result<Vec<Program>, HostError> {
        let cancelled = || progress.is_cancelled();
        let failed = |error: io::Error| {
            if cancelled() {
                HostError::Cancelled
            } else {
                HostError::ReadFailed(printable(&error.to_string()))
            }
        };
        let _apartment = Apartment::enter().map_err(failed)?;
        let go_on = || {
            if cancelled() {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(())
            }
        };
        let general = General::read().map_err(failed)?;
        let entries = registered::entries(go_on).map_err(failed)?;
        let is_file = |path: &Path| path.is_file();
        let mut found = Vec::new();
        for (program, entry) in registered::programs(&entries, &is_file) {
            go_on().map_err(failed)?;
            let command = entry.command(&is_file);
            found.push(Found {
                program,
                folder: own_folder(&entry, command.as_ref(), &general, &look),
                family: None,
            });
        }
        // Some editions of Windows have no store: the others are still worth listing.
        for app in store_apps::store_apps(|| !cancelled()).unwrap_or_default() {
            found.push(Found {
                program: app.program,
                folder: app.folder.as_deref().and_then(look),
                family: Some(app.family),
            });
        }
        add_last_use(&mut found, go_on).map_err(failed)?;
        go_on().map_err(failed)?;
        Ok(found
            .into_iter()
            .map(|found| Program {
                folder: found
                    .folder
                    .and_then(|path| path.into_os_string().into_string().ok()),
                ..found.program
            })
            .collect())
    }
}

/// Some uninstallers leave a key with nothing to show in it.
fn is_registered(key: &str) -> io::Result<bool> {
    let entry = registered::entry(key)?;
    Ok(entry.is_some_and(|entry| entry.is_shown()))
}

/// The end of the uninstaller says nothing: many go on from a copy of themselves.
fn wait_until_gone(
    mut is_there: impl FnMut() -> io::Result<bool>,
    stopped: impl Fn() -> bool,
    mut pause: impl FnMut(),
) -> Waited {
    let mut gone = 0;
    loop {
        let found = is_there();
        gone = match found {
            Ok(false) => gone + 1,
            // It can be out of reach while it is being removed.
            Ok(true) | Err(_) => 0,
        };
        if gone == SETTLED {
            return Waited::Gone;
        }
        if stopped() {
            return match found {
                Ok(true) => Waited::StillThere,
                Ok(false) => Waited::Gone,
                Err(_) => Waited::Unknown,
            };
        }
        pause();
    }
}

fn add_last_use(found: &mut [Found], go_on: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |now| now.as_secs() as i64);
    let traces = Traces::read(&known_folders(&known_folder)?.windows);
    let mut names = vec![HashSet::new(); found.len()];
    if traces.has_names() {
        for (names, found) in names.iter_mut().zip(&*found) {
            go_on()?;
            *names = found
                .folder
                .as_deref()
                .map(program_names)
                .unwrap_or_default();
        }
    }
    let mut owners: HashMap<String, usize> = HashMap::new();
    for name in names.iter().flatten() {
        *owners.entry(name.clone()).or_default() += 1;
    }
    let own = std::env::current_exe().ok();
    for (names, found) in names.iter_mut().zip(found) {
        names.retain(|name| owners[name] == 1);
        found.program.last_used = traces.last(
            &Used {
                folder: found.folder.as_deref(),
                family: found.family.as_deref(),
                own_names: names,
            },
            now,
        );
        // This very program is being used.
        if let (Some(own), Some(folder)) = (&own, &found.folder)
            && below(own, folder)
        {
            found.program.last_used = Some(now);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads this PC and prints only how many there are of each.
    #[test]
    #[ignore = "reads what is installed on this PC"]
    fn count_the_programs_of_this_pc() {
        use gigasift_app::programs::{ProgramKind, RemovalWay};

        let started = std::time::Instant::now();
        let programs = WinPrograms::default().list(&Progress::default()).unwrap();
        let took = started.elapsed();
        for kind in [
            ProgramKind::Program,
            ProgramKind::StoreApp,
            ProgramKind::Component,
        ] {
            let these = || programs.iter().filter(|program| program.kind == kind);
            println!(
                "{kind:?}: {} listed, {} with a folder, {} with a size, {} with a date, {} with a \
                 last use, {} only from the settings",
                these().count(),
                these().filter(|program| program.folder.is_some()).count(),
                these().filter(|program| program.declared.is_some()).count(),
                these()
                    .filter(|program| program.installed.is_some())
                    .count(),
                these()
                    .filter(|program| program.last_used.is_some())
                    .count(),
                these()
                    .filter(|program| program.removal == RemovalWay::SettingsOnly)
                    .count(),
            );
        }
        println!("read in {took:?}");
    }

    /// Looks at `seen` one after the other, and stops the wait once they are over.
    fn waited(seen: &[io::Result<bool>]) -> (Waited, usize) {
        let looks = std::cell::Cell::new(0);
        let waited = wait_until_gone(
            || match &seen[looks.replace(looks.get() + 1)] {
                Ok(there) => Ok(*there),
                Err(error) => Err(error.kind().into()),
            },
            || looks.get() == seen.len(),
            || {},
        );
        (waited, looks.get())
    }

    #[test]
    fn a_cancelled_uninstall_keeps_the_program() {
        assert_eq!(waited(&[Ok(true), Ok(true)]), (Waited::StillThere, 2));
        let unreadable = Err(io::ErrorKind::PermissionDenied.into());
        assert_eq!(waited(&[Ok(true), unreadable]), (Waited::Unknown, 2));
        assert_eq!(waited(&[Ok(true), Ok(false)]), (Waited::Gone, 2));
    }

    #[test]
    fn an_update_is_not_the_end_of_a_program() {
        let gone = || (0..SETTLED).map(|_| Ok(false));
        let mut seen: Vec<_> = gone().skip(1).collect();
        seen.push(Ok(true));
        let before = seen.len();
        seen.extend(gone());
        seen.push(Ok(true));
        let looks = before + SETTLED as usize;
        assert_eq!(waited(&seen), (Waited::Gone, looks));
    }

    #[test]
    fn a_cancelled_list_says_so() {
        let progress = Progress::default();
        progress.cancel();
        let cancelled = WinPrograms::default().list(&progress);
        assert_eq!(cancelled, Err(HostError::Cancelled));
    }
}

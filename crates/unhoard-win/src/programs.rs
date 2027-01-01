//! The programs installed on this PC. Nothing here changes any of them.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use unhoard_app::display::printable;
use unhoard_app::host::HostError;
use unhoard_app::programs::{Program, Programs};

use self::folder::{General, below, look, own_folder};
use self::last_use::{Traces, Used, program_names};
use crate::act::places::system::{known_folder, known_folders};
use crate::shell::Apartment;

mod command;
mod folder;
mod last_use;
mod measure;
mod registered;
mod store_apps;

pub use measure::measure_folders;

pub struct WinPrograms;

/// A program with what tells its traces.
struct Found {
    program: Program,
    folder: Option<PathBuf>,
    family: Option<String>,
}

impl Programs for WinPrograms {
    fn list(&mut self, cancel: &AtomicBool) -> Result<Vec<Program>, HostError> {
        let cancelled = || cancel.load(Ordering::Relaxed);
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
        use unhoard_app::programs::{ProgramKind, RemovalWay};

        let started = std::time::Instant::now();
        let programs = WinPrograms.list(&AtomicBool::new(false)).unwrap();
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

    #[test]
    fn a_cancelled_list_says_so() {
        let cancelled = WinPrograms.list(&AtomicBool::new(true));
        assert_eq!(cancelled, Err(HostError::Cancelled));
    }
}

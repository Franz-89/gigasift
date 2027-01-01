//! The command line: which command, and how it ends.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use gigasift_core::scan::ScanError;
use gigasift_win::locate;

use crate::show::{path, printable};
use args::{Command, USAGE};

mod args;
mod duplicates;
mod log;
mod programs;
mod remove;
mod scan;
mod suggest;
mod volumes;

/// How a command ended, as the number the program exits with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Done = 0,
    Failed = 1,
    /// The command was wrong.
    Usage = 2,
    Partly = 3,
    /// Cancelled, or not confirmed.
    NotConfirmed = 4,
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> Self {
        Self::from(exit as u8)
    }
}

#[derive(Debug)]
enum Failure {
    Output(io::Error),
    /// Only where the save is part of what was asked.
    Save(String),
    Scan(PathBuf, ScanError),
    /// What was to be scanned is a file.
    File(PathBuf),
    /// The log of operations cannot be read.
    Log(String),
    /// What the command was asked cannot be done here.
    Usage(&'static str),
    /// A path with `*` or `?`, which no command takes.
    Wildcard(PathBuf),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Output(error)
    }
}

pub fn run(args: impl Iterator<Item = OsString>) -> ExitCode {
    let command = match args::parse(args) {
        Ok(command) => command,
        Err(complaint) => {
            let complaint = printable(&complaint);
            // Nothing is left to report to if standard error is gone.
            let _ = write!(io::stderr(), "gigasift: {complaint}\n\n{USAGE}");
            return Exit::Usage.into();
        }
    };
    let exit = match execute(command, &mut io::stdout().lock()) {
        Ok(exit) => exit,
        Err(failure) => {
            let (complaint, exit) = explain(failure);
            if let Some(complaint) = complaint {
                // Nothing is left to report to if standard error is gone.
                let _ = writeln!(io::stderr(), "gigasift: {complaint}");
            }
            exit
        }
    };
    exit.into()
}

/// What to say of a command that failed, and how it ends.
fn explain(failure: Failure) -> (Option<String>, Exit) {
    let (complaint, exit) = match failure {
        // The reader has all it wanted, as in `gigasift volumes | more`.
        Failure::Output(error) if error.kind() == io::ErrorKind::BrokenPipe => {
            return (None, Exit::Done);
        }
        Failure::Output(error) => {
            let error = printable(&error.to_string());
            (format!("cannot write the output: {error}"), Exit::Failed)
        }
        Failure::Save(complaint) => {
            let complaint = printable(&complaint);
            (format!("the scan was not saved: {complaint}"), Exit::Failed)
        }
        Failure::Log(complaint) => {
            let complaint = printable(&complaint);
            (format!("cannot read the log: {complaint}"), Exit::Failed)
        }
        Failure::Usage(complaint) => (complaint.to_string(), Exit::Usage),
        Failure::Wildcard(typed) => {
            let why = locate::Refusal::Wildcard;
            (format!("{}: {why}", path(&typed)), Exit::Usage)
        }
        Failure::File(target) => {
            let target = path(&target);
            let complaint =
                format!("cannot scan {target}: it is a file, scan the folder that holds it");
            (complaint, Exit::Failed)
        }
        Failure::Scan(target, error) => {
            let exit = match error {
                ScanError::Cancelled => Exit::NotConfirmed,
                _ => Exit::Failed,
            };
            let target = path(&target);
            // The reason can name the path again.
            let error = printable(&error.to_string());
            (format!("cannot scan {target}: {error}"), exit)
        }
    };
    (Some(complaint), exit)
}

fn execute(command: Command, out: &mut impl Write) -> Result<Exit, Failure> {
    match command {
        Command::Help => out.write_all(USAGE.as_bytes())?,
        Command::Version => writeln!(out, "gigasift {}", env!("CARGO_PKG_VERSION"))?,
        Command::Volumes { json } => volumes::run(json, out)?,
        Command::Scan(args) => scan::run(&args, out)?,
        Command::Delete(args) | Command::Zip(args) => return remove::run(&args, out),
        Command::InPlace(args) => return remove::in_place::run(&args, out),
        Command::Duplicates(args) => return duplicates::run(&args, out),
        Command::Suggest(args) => return suggest::run(&args, out),
        Command::Programs(args) => return programs::run(&args, out),
        Command::Uninstall { name } => return programs::run_uninstall(&name, out),
        Command::Log { json, top } => log::run(json, top, out)?,
        Command::BenchRead(drive) => scan::bench_read(&drive, out)?,
    }
    Ok(Exit::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancelled_scan_and_a_closed_output_have_their_codes() {
        for (failure, exit) in [
            (
                Failure::Scan(PathBuf::from("T:"), ScanError::Cancelled),
                Exit::NotConfirmed,
            ),
            (
                Failure::Scan(PathBuf::from("T:"), ScanError::NotFound),
                Exit::Failed,
            ),
            (
                Failure::Output(io::ErrorKind::BrokenPipe.into()),
                Exit::Done,
            ),
            (Failure::Usage("no"), Exit::Usage),
        ] {
            assert_eq!(explain(failure).1, exit);
        }
    }
}

//! The arguments and the help.

use std::ffi::OsString;
use std::path::PathBuf;

use lexopt::{Arg, Parser};

pub const USAGE: &str = "\
Usage:
  unhoard volumes [--json]   list the drives and how full they are
  unhoard scan <drive or folder> [--json] [--top N] [--full] [--no-save]
                             measure what takes up the space
  unhoard delete <paths> [--dry-run] [--yes] [--permanently] [--json]
                             move files and folders to the Recycle Bin
  unhoard zip <folders> [--dry-run] [--yes] [--permanently] [--json]
                             zip folders, then move them to the Recycle Bin
  unhoard log [--top N] [--json]
                             list what was done, the newest first
  unhoard --help             show this help
  unhoard --version          show the version

Options of scan:
  --json      print the result as JSON
  --top N     list the N largest entries, files and folders (default 10)
  --full      scan from the start, ignoring a saved scan
  --no-save   do not save the scan

Options of delete, which first lists what it would move and asks:
  --dry-run      only show the list
  --yes          do not ask, and do nothing if a path is missing, refused or
                 has a warning
  --permanently  after the move, ask whether to delete for good what was moved
                 and what the Recycle Bin did not take
  --json         print the result as JSON

Options of zip are those of delete. Each folder becomes a zip beside it, which
is checked before the folder goes to the Recycle Bin.

Options of log:
  --json      print the result as JSON
  --top N     list the N newest operations (default 50)
";

const DEFAULT_TOP: usize = 10;
const DEFAULT_LOG_TOP: usize = 50;

pub enum Command {
    Help,
    Version,
    Volumes {
        json: bool,
    },
    Scan(ScanArgs),
    Delete(RemoveArgs),
    Zip(RemoveArgs),
    Log {
        json: bool,
        top: usize,
    },
    /// Not in the help: part of the benchmarks.
    BenchRead(PathBuf),
}

pub struct ScanArgs {
    pub target: PathBuf,
    pub json: bool,
    pub top: usize,
    pub full: bool,
    pub no_save: bool,
    /// Not in the help. The saved scan goes in this folder instead of the user's, and is
    /// written before the result so that the result can say how long it took.
    pub bench_store: Option<PathBuf>,
}

/// Which command takes the paths away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Verb {
    #[default]
    Delete,
    Zip,
}

impl Verb {
    pub fn name(self) -> &'static str {
        match self {
            Self::Delete => "delete",
            Self::Zip => "zip",
        }
    }
}

pub struct RemoveArgs {
    pub verb: Verb,
    /// At least one.
    pub paths: Vec<PathBuf>,
    pub json: bool,
    pub dry_run: bool,
    pub yes: bool,
    /// Never with `yes`.
    pub permanently: bool,
}

pub fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let Some(first) = args.next() else {
        return Err("no command".to_string());
    };
    let mut rest = Parser::from_args(args);
    match first.to_str() {
        Some("volumes") => volumes(rest),
        Some("scan") => scan(rest),
        Some("delete") => removal(rest, Verb::Delete),
        Some("zip") => removal(rest, Verb::Zip),
        Some("log") => log(rest),
        Some("bench-read") => {
            let mut raw = rest.raw_args().map_err(complaint)?;
            match (raw.next(), raw.next()) {
                (Some(drive), None) => Ok(Command::BenchRead(drive.into())),
                _ => Err("bench-read takes one drive".to_string()),
            }
        }
        Some("-h" | "--help") => nothing_after(rest, Command::Help),
        Some("-V" | "--version") => nothing_after(rest, Command::Version),
        _ => Err(format!("unknown command '{}'", first.display())),
    }
}

fn volumes(mut args: Parser) -> Result<Command, String> {
    let mut json = false;
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
            Arg::Short('h') | Arg::Long("help") => return nothing_after(args, Command::Help),
            Arg::Long("json") => json = true,
            other => return Err(unexpected(other)),
        }
    }
    Ok(Command::Volumes { json })
}

fn log(mut args: Parser) -> Result<Command, String> {
    let (mut json, mut top) = (false, DEFAULT_LOG_TOP);
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
            Arg::Short('h') | Arg::Long("help") => return nothing_after(args, Command::Help),
            Arg::Long("json") => json = true,
            Arg::Long("top") => top = number(&mut args)?,
            other => return Err(unexpected(other)),
        }
    }
    Ok(Command::Log { json, top })
}

/// The value of `--top`.
fn number(args: &mut Parser) -> Result<usize, String> {
    args.value()
        .ok()
        .and_then(|number| number.to_str()?.parse().ok())
        .ok_or_else(|| "--top needs a number".to_string())
}

fn scan(mut args: Parser) -> Result<Command, String> {
    let mut target = None;
    let (mut json, mut full, mut no_save, mut top) = (false, false, false, DEFAULT_TOP);
    let mut bench_store = None;
    let mut first = true;
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
            // Help on a command; nothing may follow it.
            Arg::Short('h') | Arg::Long("help") if first => {
                return nothing_after(args, Command::Help);
            }
            Arg::Long("json") => json = true,
            Arg::Long("full") => full = true,
            Arg::Long("no-save") => no_save = true,
            Arg::Long("bench-store") => {
                let folder = args.value().map_err(|_| "--bench-store needs a folder")?;
                bench_store = Some(folder.into());
            }
            Arg::Long("top") => top = number(&mut args)?,
            Arg::Value(path) if target.is_none() => target = Some(PathBuf::from(path)),
            other => return Err(unexpected(other)),
        }
        first = false;
    }
    let target = target.ok_or("nothing to scan")?;
    Ok(Command::Scan(ScanArgs {
        target,
        json,
        top,
        full,
        no_save,
        bench_store,
    }))
}

fn removal(mut args: Parser, verb: Verb) -> Result<Command, String> {
    let mut paths = Vec::new();
    let (mut json, mut dry_run, mut yes, mut permanently) = (false, false, false, false);
    let mut first = true;
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
            Arg::Short('h') | Arg::Long("help") if first => {
                return nothing_after(args, Command::Help);
            }
            Arg::Long("json") => json = true,
            Arg::Long("dry-run") => dry_run = true,
            Arg::Long("yes") => yes = true,
            Arg::Long("permanently") => permanently = true,
            Arg::Value(path) => paths.push(PathBuf::from(path)),
            other => return Err(unexpected(other)),
        }
        first = false;
    }
    if paths.is_empty() {
        return Err(format!("nothing to {}", verb.name()));
    }
    if yes && permanently {
        return Err("--permanently always asks, so it cannot be used with --yes".to_string());
    }
    let args = RemoveArgs {
        verb,
        paths,
        json,
        dry_run,
        yes,
        permanently,
    };
    Ok(match verb {
        Verb::Delete => Command::Delete(args),
        Verb::Zip => Command::Zip(args),
    })
}

/// `command`, if nothing else was written.
fn nothing_after(mut args: Parser, command: Command) -> Result<Command, String> {
    match args.raw_args().map_err(complaint)?.next() {
        None => Ok(command),
        Some(extra) => Err(unexpected(Arg::Value(extra))),
    }
}

fn unexpected(arg: Arg<'_>) -> String {
    let arg = match arg {
        Arg::Short(option) => format!("-{option}"),
        Arg::Long(option) => format!("--{option}"),
        Arg::Value(value) => value.display().to_string(),
    };
    format!("unexpected argument '{arg}'")
}

fn complaint(error: lexopt::Error) -> String {
    match error {
        // A value given to an option that takes none.
        lexopt::Error::UnexpectedValue { option, value } => {
            // Letters written after a short option come back as its value.
            let joint = if option.starts_with("--") { "=" } else { "" };
            format!("unexpected argument '{option}{joint}{}'", value.display())
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan_of(line: &[&str]) -> ScanArgs {
        match parse(line.iter().map(OsString::from)) {
            Ok(Command::Scan(args)) => args,
            _ => panic!("not a scan: {line:?}"),
        }
    }

    #[test]
    fn a_value_can_be_joined_to_its_option() {
        let args = scan_of(&["scan", "--top=5", "--bench-store=a=b", "x"]);

        assert_eq!((args.top, args.target), (5, PathBuf::from("x")));
        assert_eq!(args.bench_store, Some(PathBuf::from("a=b")));
    }

    #[test]
    fn delete_takes_paths_and_options_in_any_order() {
        let line = [
            "delete",
            "a",
            "--json",
            "--yes",
            "b c",
            "--dry-run",
            "--",
            "--yes",
        ];
        let Ok(Command::Delete(args)) = parse(line.iter().map(OsString::from)) else {
            panic!("not a removal");
        };

        assert_eq!(args.paths, ["a", "b c", "--yes"].map(PathBuf::from));
        assert!(args.json && args.yes && args.dry_run && !args.permanently);
    }

    #[test]
    fn options_can_be_repeated_and_come_before_or_after_the_path() {
        let args = scan_of(&["scan", "--json", "--top", "1", "x", "--json", "--top=2"]);

        assert!(args.json && !args.full && !args.no_save);
        assert_eq!((args.top, args.target), (2, PathBuf::from("x")));
    }
}

//! The arguments and the help.

use std::ffi::OsString;
use std::path::PathBuf;

use lexopt::{Arg, Parser};

pub const USAGE: &str = "\
Usage:
  unhoard volumes [--json]   list the drives and how full they are
  unhoard scan <drive or folder> [--json] [--top N] [--full] [--no-save]
                             measure what takes up the space
  unhoard suggest <drive or folder> [--top N] [--json]
                             tell what could be removed and why, removes nothing
  unhoard log [--top N] [--json]
                             list what was done, the newest first
  unhoard --help             show this help
  unhoard --version          show the version

Options of scan:
  --json      print the result as JSON
  --top N     list the N largest entries, files and folders (default 10)
  --full      scan from the start, ignoring a saved scan
  --no-save   do not save the scan

Options of suggest:
  --json      print the result as JSON
  --top N     name the N largest paths of each suggestion (default 5)

Options of log:
  --json      print the result as JSON
  --top N     list the N newest operations (default 50)
";

const DEFAULT_TOP: usize = 10;
const DEFAULT_LOG_TOP: usize = 50;
const DEFAULT_PATHS: usize = 5;

pub enum Command {
    Help,
    Version,
    Volumes {
        json: bool,
    },
    Scan(ScanArgs),
    Suggest(SuggestArgs),
    Log {
        json: bool,
        top: usize,
    },
    /// Not in the help: part of the benchmarks.
    BenchRead(PathBuf),
}

pub struct SuggestArgs {
    pub target: PathBuf,
    pub json: bool,
    pub top: usize,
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

pub fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let Some(first) = args.next() else {
        return Err("no command".to_string());
    };
    let mut rest = Parser::from_args(args);
    match first.to_str() {
        Some("volumes") => volumes(rest),
        Some("scan") => scan(rest),
        Some("suggest") => suggestions(rest),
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

fn suggestions(mut args: Parser) -> Result<Command, String> {
    let (mut target, mut json, mut top) = (None, false, DEFAULT_PATHS);
    let mut first = true;
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
            Arg::Short('h') | Arg::Long("help") if first => {
                return nothing_after(args, Command::Help);
            }
            Arg::Long("json") => json = true,
            Arg::Long("top") => top = number(&mut args)?,
            Arg::Value(path) if target.is_none() => target = Some(PathBuf::from(path)),
            other => return Err(unexpected(other)),
        }
        first = false;
    }
    let target = target.ok_or("nothing to look at")?;
    Ok(Command::Suggest(SuggestArgs { target, json, top }))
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
    fn suggest_names_five_paths_unless_told_otherwise() {
        let of = |line: &[&str]| match parse(line.iter().map(OsString::from)) {
            Ok(Command::Suggest(args)) => Ok((args.target, args.top, args.json)),
            Ok(_) => Err("another command".to_string()),
            Err(complaint) => Err(complaint),
        };

        assert_eq!(of(&["suggest", "x"]), Ok((PathBuf::from("x"), 5, false)));
        assert_eq!(
            of(&["suggest", "--json", "x", "--top=0"]),
            Ok((PathBuf::from("x"), 0, true))
        );
        for wrong in [
            &["suggest"][..],
            &["suggest", "x", "y"],
            &["suggest", "x", "--all"],
            &["suggest", "x", "--top"],
        ] {
            assert!(of(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn a_value_can_be_joined_to_its_option() {
        let args = scan_of(&["scan", "--top=5", "--bench-store=a=b", "x"]);

        assert_eq!((args.top, args.target), (5, PathBuf::from("x")));
        assert_eq!(args.bench_store, Some(PathBuf::from("a=b")));
    }

    #[test]
    fn options_can_be_repeated_and_come_before_or_after_the_path() {
        let args = scan_of(&["scan", "--json", "--top", "1", "x", "--json", "--top=2"]);

        assert!(args.json && !args.full && !args.no_save);
        assert_eq!((args.top, args.target), (2, PathBuf::from("x")));
    }
}

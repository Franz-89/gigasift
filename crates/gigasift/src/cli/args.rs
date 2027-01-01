//! The arguments and the help.

use std::ffi::OsString;
use std::path::PathBuf;

use gigasift_actions::Way;
use lexopt::{Arg, Parser};

use crate::words;

pub const USAGE: &str = "\
Usage:
  gigasift volumes [--json]   list the drives and how full they are
  gigasift scan <drive or folder> [--json] [--top N] [--full] [--no-save]
                             measure what takes up the space
  gigasift delete <paths> [--dry-run] [--yes] [--permanently] [--json]
                             move files and folders to the Recycle Bin
  gigasift zip <folders> [--dry-run] [--yes] [--permanently] [--json]
                             zip folders, then move them to the Recycle Bin
  gigasift compress <folders> [--dry-run] [--yes] [--json]
                             compress files where they are: they open as before
                             and take less space
  gigasift decompress <folders> [--dry-run] [--yes] [--json]
                             bring compressed files back to their full size
  gigasift duplicates <drive or folder> [--min-size N] [--top N] [--delete] [--json]
                             find files and folders with the same content
  gigasift suggest <drive or folder> [--top N] [--json]
                             tell what could be removed and why, removes nothing
  gigasift programs [--top N] [--components] [--little-used] [--json]
                             list the installed programs with their space and
                             last use, removes nothing
  gigasift programs uninstall <name>
                             start the uninstaller of a program, by its whole
                             name, after a question, and wait for it
  gigasift log [--top N] [--json]
                             list what was done, the newest first
  gigasift --help             show this help, also with --help or -h anywhere
  gigasift --version          show the version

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
With --permanently, a folder that the Recycle Bin does not take is not asked
about: it stays. With --yes, nothing is done if a drive lacks room for the zips.

Options of compress and decompress, which first list what would change and ask:
  --dry-run   only show the list
  --yes       do not ask, and do nothing if a path is missing or refused
  --json      print the result as JSON
Nothing of Windows is compressed, nor what is synced with a cloud.

Options of duplicates:
  --json         print the result as JSON
  --min-size N   leave out smaller files (default 1MB): bytes, or as in 10MB
                 and 1.5GiB; KB, MB and GB count 1024, like the sizes shown
  --top N        show the N groups that give back the most (default 20)
  --delete       ask which copy of each group shown stays, then list the others
                 and ask before moving them to the Recycle Bin
  --dry-run, --permanently
                 with --delete, as in delete

Options of suggest:
  --json      print the result as JSON
  --top N     name the N largest paths of each suggestion (default 5); with
              --json all paths are there

Options of programs:
  --json         print the result as JSON
  --top N        list the N largest (default 20)
  --components   list also what other programs need, such as shared libraries
                 and drivers
  --little-used  list only large programs that were not used for long

Options of log:
  --json      print the result as JSON
  --top N     list the N newest operations (default 50)
";

const DEFAULT_TOP: usize = 10;
const DEFAULT_GROUPS: usize = 20;
const DEFAULT_PROGRAMS: usize = 20;
const DEFAULT_LOG_TOP: usize = 50;
const DEFAULT_PATHS: usize = 5;

pub enum Command {
    Help,
    Version,
    Volumes {
        json: bool,
    },
    Scan(ScanArgs),
    Delete(RemoveArgs),
    Zip(RemoveArgs),
    InPlace(InPlaceArgs),
    Duplicates(DuplicatesArgs),
    Suggest(SuggestArgs),
    Programs(ProgramsArgs),
    Uninstall {
        /// The whole name of a program.
        name: String,
    },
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

pub struct ProgramsArgs {
    pub json: bool,
    pub top: usize,
    pub components: bool,
    pub little_used: bool,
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

pub struct DuplicatesArgs {
    /// With `--delete`, how what is chosen is taken away; `paths` is empty.
    pub delete: Option<RemoveArgs>,
    pub target: PathBuf,
    pub json: bool,
    /// `None` for the usual smallest size.
    pub min_size: Option<u64>,
    pub top: usize,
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

pub struct InPlaceArgs {
    pub way: Way,
    /// At least one.
    pub paths: Vec<PathBuf>,
    pub json: bool,
    pub dry_run: bool,
    pub yes: bool,
}

pub struct RemoveArgs {
    pub verb: Verb,
    /// At least one, or none where what goes is chosen from duplicates.
    pub paths: Vec<PathBuf>,
    pub json: bool,
    pub dry_run: bool,
    pub yes: bool,
    /// Never with `yes`.
    pub permanently: bool,
}

pub fn parse(args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let args: Vec<OsString> = args.collect();
    // Wherever it is asked for, whatever else the line says. After `--` it is a name.
    let mut options = args.iter().take_while(|&arg| arg != "--");
    if options.any(|arg| arg == "--help" || arg == "-h") {
        return Ok(Command::Help);
    }
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Err("no command".to_string());
    };
    let mut rest = Parser::from_args(args);
    match first.to_str() {
        Some("volumes") => volumes(rest),
        Some("scan") => scan(rest),
        Some("delete") => removal(rest, Verb::Delete),
        Some("zip") => removal(rest, Verb::Zip),
        Some("compress") => in_place(rest, Way::Compress),
        Some("decompress") => in_place(rest, Way::Decompress),
        Some("duplicates") => duplicates(rest),
        Some("suggest") => suggestions(rest),
        Some("programs") => programs(rest),
        Some("log") => log(rest),
        Some("bench-read") => {
            let mut raw = rest.raw_args().map_err(complaint)?;
            match (raw.next(), raw.next()) {
                (Some(drive), None) => Ok(Command::BenchRead(drive.into())),
                _ => Err("bench-read takes one drive".to_string()),
            }
        }
        Some("-V" | "--version") => nothing_after(rest, Command::Version),
        _ => Err(format!("unknown command '{}'", first.display())),
    }
}

fn volumes(mut args: Parser) -> Result<Command, String> {
    let mut json = false;
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
            Arg::Long("json") => json = true,
            other => return Err(unexpected(other)),
        }
    }
    Ok(Command::Volumes { json })
}

fn suggestions(mut args: Parser) -> Result<Command, String> {
    let (mut target, mut json, mut top) = (None, false, DEFAULT_PATHS);
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
            Arg::Long("json") => json = true,
            Arg::Long("top") => top = number(&mut args)?,
            Arg::Value(path) if target.is_none() => target = Some(PathBuf::from(path)),
            other => return Err(unexpected(other)),
        }
    }
    let target = target.ok_or("nothing to look at")?;
    Ok(Command::Suggest(SuggestArgs { target, json, top }))
}

fn uninstall(mut args: Parser) -> Result<Command, String> {
    let mut name = None;
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
            Arg::Value(value) if name.is_none() => name = Some(value),
            // Names with spaces are easily typed without quotes.
            Arg::Value(_) => return Err("put the name of the program in quotes".to_string()),
            other => return Err(unexpected(other)),
        }
    }
    let name = name.ok_or("no program to uninstall")?;
    let name = name.to_string_lossy().into_owned();
    Ok(Command::Uninstall { name })
}

fn programs(mut args: Parser) -> Result<Command, String> {
    let mut asked = ProgramsArgs {
        json: false,
        top: DEFAULT_PROGRAMS,
        components: false,
        little_used: false,
    };
    let mut first = true;
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
            Arg::Value(verb) if verb == "uninstall" && first => return uninstall(args),
            Arg::Long("json") => asked.json = true,
            Arg::Long("top") => asked.top = number(&mut args)?,
            Arg::Long("components") => asked.components = true,
            Arg::Long("little-used") => asked.little_used = true,
            other => return Err(unexpected(other)),
        }
        first = false;
    }
    Ok(Command::Programs(asked))
}

fn log(mut args: Parser) -> Result<Command, String> {
    let (mut json, mut top) = (false, DEFAULT_LOG_TOP);
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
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
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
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
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
            Arg::Long("json") => json = true,
            Arg::Long("dry-run") => dry_run = true,
            Arg::Long("yes") => yes = true,
            Arg::Long("permanently") => permanently = true,
            Arg::Value(path) => paths.push(PathBuf::from(path)),
            other => return Err(unexpected(other)),
        }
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

fn in_place(mut args: Parser, way: Way) -> Result<Command, String> {
    let mut paths = Vec::new();
    let (mut json, mut dry_run, mut yes) = (false, false, false);
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
            Arg::Long("json") => json = true,
            Arg::Long("dry-run") => dry_run = true,
            Arg::Long("yes") => yes = true,
            Arg::Value(path) => paths.push(PathBuf::from(path)),
            other => return Err(unexpected(other)),
        }
    }
    if paths.is_empty() {
        return Err(format!("nothing to {}", words::way_name(way)));
    }
    Ok(Command::InPlace(InPlaceArgs {
        way,
        paths,
        json,
        dry_run,
        yes,
    }))
}

fn duplicates(mut args: Parser) -> Result<Command, String> {
    let (mut target, mut json, mut min_size) = (None, false, None);
    let mut top = DEFAULT_GROUPS;
    let (mut delete, mut dry_run, mut yes, mut permanently) = (false, false, false, false);
    while let Some(arg) = args.next().map_err(complaint)? {
        match arg {
            Arg::Long("json") => json = true,
            Arg::Long("min-size") => {
                let bytes = args.value().ok().and_then(|value| size(value.to_str()?));
                min_size = Some(bytes.ok_or("--min-size needs a size above 0, such as 10MB")?);
            }
            Arg::Long("top") => top = number(&mut args)?,
            Arg::Long("delete") => delete = true,
            Arg::Long("dry-run") => dry_run = true,
            Arg::Long("yes") => yes = true,
            Arg::Long("permanently") => permanently = true,
            Arg::Value(path) if target.is_none() => target = Some(PathBuf::from(path)),
            other => return Err(unexpected(other)),
        }
    }
    let target = target.ok_or("nothing to search")?;
    if yes {
        return Err(words::CHOOSE_NOT_YES.to_string());
    }
    if !delete && (dry_run || permanently) {
        return Err("--dry-run and --permanently go with --delete".to_string());
    }
    let delete = delete.then(|| RemoveArgs {
        verb: Verb::Delete,
        paths: Vec::new(),
        json,
        dry_run,
        yes: false,
        permanently,
    });
    Ok(Command::Duplicates(DuplicatesArgs {
        delete,
        target,
        json,
        min_size,
        top,
    }))
}

/// The bytes of a size such as `10MB` or `1.5GiB`, with units of 1024 as sizes are shown.
/// `None` for what is no size, for no byte at all and for parts of a byte.
fn size(text: &str) -> Option<u64> {
    let digits = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let power = match unit.to_ascii_lowercase().as_str() {
        "" | "b" => 0,
        "k" | "kb" | "kib" => 1,
        "m" | "mb" | "mib" => 2,
        "g" | "gb" | "gib" => 3,
        "t" | "tb" | "tib" => 4,
        _ => return None,
    };
    if !number.contains('.') {
        // A double would round the large ones.
        let whole = number.parse::<u64>().ok()?;
        return whole
            .checked_mul(1 << (10 * power))
            .filter(|&bytes| bytes > 0);
    }
    if power == 0 {
        return None;
    }
    let bytes = number.parse::<f64>().ok()? * 1024_f64.powi(power);
    // Above this a double cannot be told from the largest number of bytes.
    (1.0..u64::MAX as f64)
        .contains(&bytes)
        .then_some(bytes as u64)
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
    fn programs_takes_options_and_no_path() {
        let of = |line: &[&str]| match parse(line.iter().map(OsString::from)) {
            Ok(Command::Programs(args)) => {
                Ok((args.top, args.json, args.components, args.little_used))
            }
            Ok(_) => Err("another command".to_string()),
            Err(complaint) => Err(complaint),
        };

        assert_eq!(of(&["programs"]), Ok((20, false, false, false)));
        assert_eq!(
            of(&[
                "programs",
                "--components",
                "--top",
                "3",
                "--json",
                "--little-used"
            ]),
            Ok((3, true, true, true))
        );
        for wrong in [
            &["programs", "x"][..],
            &["programs", "--yes"],
            &["programs", "--top"],
        ] {
            assert!(of(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn uninstall_takes_one_name_and_never_a_yes() {
        let of = |line: &[&str]| match parse(line.iter().map(OsString::from)) {
            Ok(Command::Uninstall { name }) => Ok(name),
            Ok(_) => Err("another command".to_string()),
            Err(complaint) => Err(complaint),
        };
        let kite = of(&["programs", "uninstall", "Paper Kite"]);
        assert_eq!(kite.as_deref(), Ok("Paper Kite"));
        for wrong in [
            &["programs", "uninstall"][..],
            &["programs", "uninstall", "Paper", "Kite"],
            &["programs", "uninstall", "Kite", "--yes"],
            &["programs", "--json", "uninstall", "Kite"],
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
    fn sizes_count_1024_and_nothing_is_no_size() {
        for (text, bytes) in [
            ("1", 1),
            ("512B", 512),
            ("2k", 2048),
            ("10MB", 10 << 20),
            ("10MiB", 10 << 20),
            ("1.5GiB", 3 << 29),
            ("1tb", 1 << 40),
        ] {
            assert_eq!(size(text), Some(bytes), "{text}");
        }
        assert_eq!(size("18446744073709551615"), Some(u64::MAX));
        assert_eq!(size("9007199254740993B"), Some((1 << 53) + 1));
        for text in [
            "",
            "1.5",
            "1.5B",
            "0.0005KB",
            "18446744073709551616",
            "18014398509481984KB",
            "0",
            "0MB",
            "0.1",
            "-1",
            "MB",
            "1XB",
            "1 MB",
            "1e3",
            "inf",
            "1.2.3",
            "99999999999999999999TB",
        ] {
            assert_eq!(size(text), None, "{text}");
        }
    }

    #[test]
    fn duplicates_shows_twenty_groups_unless_told_otherwise() {
        let of = |line: &[&str]| match parse(line.iter().map(OsString::from)) {
            Ok(Command::Duplicates(args)) => Ok((args.top, args.min_size, args.json)),
            Ok(_) => Err("another command".to_string()),
            Err(complaint) => Err(complaint),
        };

        assert_eq!(of(&["duplicates", "x"]), Ok((20, None, false)));
        assert_eq!(
            of(&["duplicates", "--min-size=1KB", "x", "--top", "3", "--json"]),
            Ok((3, Some(1024), true))
        );
        for wrong in [
            &["duplicates"][..],
            &["duplicates", "x", "--min-size", "0"],
            &["duplicates", "x", "--dry-run"],
            &["duplicates", "x", "--permanently"],
            &["duplicates", "x", "--yes"],
            &["duplicates", "x", "--delete", "--yes"],
            &["duplicates", "x", "y"],
        ] {
            assert!(of(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn duplicates_deletes_as_delete_does_but_never_without_asking() {
        let of = |line: &[&str]| match parse(line.iter().map(OsString::from)) {
            Ok(Command::Duplicates(args)) => Ok(args.delete),
            Ok(_) => Err("another command".to_string()),
            Err(complaint) => Err(complaint),
        };

        assert!(matches!(of(&["duplicates", "x"]), Ok(None)));
        let line = [
            "duplicates",
            "--permanently",
            "x",
            "--delete",
            "--dry-run",
            "--json",
        ];
        let removal = of(&line).unwrap().expect("a removal");
        assert!(removal.paths.is_empty() && !removal.yes);
        assert!(removal.permanently && removal.dry_run && removal.json);
        for line in [
            &["duplicates", "x", "--delete", "--yes"][..],
            &["duplicates", "x", "--yes"],
        ] {
            let why = of(line).err().unwrap();
            assert!(why.contains("which copy stays"), "{why}");
        }
    }

    #[test]
    fn options_can_be_repeated_and_come_before_or_after_the_path() {
        let args = scan_of(&["scan", "--json", "--top", "1", "x", "--json", "--top=2"]);

        assert!(args.json && !args.full && !args.no_save);
        assert_eq!((args.top, args.target), (2, PathBuf::from("x")));
    }
}

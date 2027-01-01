//! `unhoard programs`: what is installed, how much space it takes and when it was last used. It
//! reads only.

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use unhoard_app::host::HostError;
use unhoard_app::programs::{
    ListedProgram, LittleUse, Program, ProgramKind, ProgramOrder, Programs, Space, little_used,
    sort_programs,
};
use unhoard_win::programs::{WinPrograms, measure_folders};
use unhoard_win::volume::is_elevated;

use super::args::ProgramsArgs;
use super::{Exit, Failure};
use crate::show::{date, envelope, printable, size};
use crate::terminal::{self, progress, say, terminal, watch};
use crate::words;
use uninstall::{Desk, Windows, uninstall};

mod uninstall;

struct Report {
    /// In the order they are told.
    programs: Vec<ListedProgram>,
    /// Left out as they are only needed by others.
    components: usize,
    elevated: bool,
    now: i64,
}

impl Report {
    fn new(
        mut programs: Vec<ListedProgram>,
        args: &ProgramsArgs,
        elevated: bool,
        now: i64,
    ) -> Self {
        let all = programs.len();
        programs.retain(|listed| args.components || listed.program.kind != ProgramKind::Component);
        let components = all - programs.len();
        let report = Self {
            programs: Vec::new(),
            components,
            elevated,
            now,
        };
        programs.retain(|listed| !args.little_used || report.is_little_used(listed));
        sort_programs(&mut programs, ProgramOrder::default());
        Self { programs, ..report }
    }

    fn is_little_used(&self, listed: &ListedProgram) -> bool {
        little_used(
            &listed.program,
            listed.space,
            LittleUse::default(),
            self.now,
        )
    }
}

pub fn run(args: &ProgramsArgs, out: &mut impl Write) -> Result<Exit, Failure> {
    let listed = match read()? {
        Ok(listed) => listed,
        Err(exit) => return Ok(exit),
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |now| now.as_secs() as i64);
    let report = Report::new(listed, args, is_elevated(), now);
    if args.json {
        write_json(&report, args.top, out)?;
    } else {
        write_text(&report, args, out)?;
    }
    out.flush()?;
    Ok(Exit::Done)
}

pub fn run_uninstall(name: &str, out: &mut impl Write) -> Result<Exit, Failure> {
    // Before the programs are read, which takes a while.
    if !io::stderr().is_terminal() || !io::stdin().is_terminal() {
        return Err(Failure::Usage(words::NO_TERMINAL_TO_UNINSTALL));
    }
    let listed = match read()? {
        Ok(listed) => listed,
        Err(exit) => return Ok(exit),
    };
    let mut desk = Desk {
        talk: &mut terminal(),
        out,
        err: io::stderr(),
        progress: &terminal::progress,
    };
    uninstall(
        name,
        &listed,
        &mut WinPrograms::default(),
        &Windows,
        &mut desk,
    )
}

/// All that is installed, or how the command ends without it.
fn read() -> Result<Result<Vec<ListedProgram>, Exit>, Failure> {
    let programs = match WinPrograms::default().list(&AtomicBool::new(false)) {
        Ok(programs) => programs,
        Err(error) => {
            let why = match error {
                HostError::ReadFailed(why) => why,
                other => format!("{other:?}"),
            };
            say(&format!(
                "unhoard: {}",
                words::programs_not_read(&printable(&why))
            ));
            return Ok(Err(Exit::Failed));
        }
    };
    let progress = progress();
    let spaces = watch(&progress, words::MEASURING_PROGRAMS, || {
        measure_folders(&programs, &progress)
    });
    let Some(spaces) = spaces else {
        say(&format!("unhoard: {}", words::PROGRAMS_STOPPED));
        return Ok(Err(Exit::NotConfirmed));
    };
    let listed = programs.into_iter().zip(spaces);
    let listed = listed.map(|(program, space)| ListedProgram::new(program, space));
    Ok(Ok(listed.collect()))
}

fn program_json(report: &Report, listed: &ListedProgram) -> Value {
    let program = &listed.program;
    json!({
        "id": program.id.key(),
        "name": program.name,
        "publisher": program.publisher,
        "version": program.version,
        "kind": words::program_kind_name(program.kind),
        "folder": program.folder,
        "bytes": listed.space.bytes(),
        "bytes_from": words::space_name(listed.space),
        "installed": program.installed,
        "last_used": program.last_used,
        "little_used": report.is_little_used(listed),
        "removal": words::removal_way_name(program.removal),
    })
}

fn write_json(report: &Report, top: usize, out: &mut impl Write) -> io::Result<()> {
    let shown = report.programs.iter().take(top);
    let value = envelope(
        "programs",
        [
            (
                "programs",
                shown.map(|listed| program_json(report, listed)).collect(),
            ),
            ("total", json!(report.programs.len())),
            ("components_left_out", json!(report.components)),
        ],
    );
    serde_json::to_writer_pretty(&mut *out, &value)?;
    writeln!(out)
}

/// The day alone: the traces of use are not exact to the minute.
fn day(moment: i64) -> String {
    let date = date(moment);
    date.split(' ').next().unwrap_or_default().to_owned()
}

fn space_text(space: Space) -> String {
    match space {
        Space::Measured(bytes) => size(bytes),
        Space::Declared(bytes) => format!("declared {}", size(bytes)),
        Space::Unknown => words::UNKNOWN.to_owned(),
    }
}

fn title(program: &Program) -> String {
    let mut title = program.name.clone();
    // Many names hold it already.
    if let Some(version) = program.version.as_ref()
        && !title.contains(version.as_str())
    {
        title = format!("{title} {version}");
    }
    match &program.publisher {
        Some(publisher) => format!("{title}, {publisher}"),
        None => title,
    }
}

fn write_text(report: &Report, args: &ProgramsArgs, out: &mut impl Write) -> io::Result<()> {
    if args.little_used {
        let from = LittleUse::default();
        writeln!(out, "{}", words::little_used(&size(from.bytes), from.days))?;
    }
    if report.programs.is_empty() {
        writeln!(out, "{}", words::NO_PROGRAMS)?;
    } else if args.top > 0 {
        writeln!(out, "{:>19}  {:<12}  PROGRAM", "SPACE", "LAST USED")?;
    }
    let shown = || report.programs.iter().take(args.top);
    for listed in shown() {
        let program = &listed.program;
        let space = space_text(listed.space);
        let used = program
            .last_used
            .map_or(words::NOT_DETECTED.to_owned(), day);
        writeln!(out, "{space:>19}  {used:<12}  {}", title(program))?;
    }
    match report.programs.len().saturating_sub(args.top) {
        0 => {}
        more => writeln!(out, "and {more} more")?,
    }
    let declared = shown().any(|listed| matches!(listed.space, Space::Declared(_)));
    let undetected = shown().any(|listed| listed.program.last_used.is_none());
    let notes = [
        (declared, words::WHAT_DECLARED_IS.to_owned()),
        (undetected, words::what_not_detected_is(report.elevated)),
        (
            report.components > 0 && !args.little_used,
            words::components_left_out(report.components),
        ),
    ];
    let mut notes = notes.iter().filter(|(told, _)| *told).peekable();
    if notes.peek().is_some() {
        writeln!(out)?;
    }
    for (_, note) in notes {
        writeln!(out, "{note}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use unhoard_app::programs::{Program, ProgramId, RemovalWay};

    use super::*;

    const NOW: i64 = 1_798_761_600;
    const GIB: u64 = 1 << 30;

    fn listed(name: &str, space: Space, days: Option<i64>, kind: ProgramKind) -> ListedProgram {
        let program = Program {
            id: ProgramId::new(format!(r"user\{name}"), 1),
            name: name.into(),
            publisher: Some("Kite Works".into()),
            version: Some("2.1".into()),
            folder: None,
            declared: None,
            installed: None,
            last_used: days.map(|days| NOW - days * 86_400),
            kind,
            removal: RemovalWay::Own,
        };
        ListedProgram::new(program, space)
    }

    fn report(args: &ProgramsArgs) -> Report {
        let programs = vec![
            listed("Atelier", Space::Declared(GIB), None, ProgramKind::Program),
            listed("Shared", Space::Unknown, None, ProgramKind::Component),
            listed(
                "Lantern 2.1",
                Space::Measured(3 * GIB),
                Some(200),
                ProgramKind::Program,
            ),
            listed("Harbour", Space::Unknown, Some(1), ProgramKind::StoreApp),
        ];
        Report::new(programs, args, false, NOW)
    }

    fn args() -> ProgramsArgs {
        ProgramsArgs {
            json: false,
            top: 20,
            components: false,
            little_used: false,
        }
    }

    fn text(args: &ProgramsArgs) -> String {
        let mut out = Vec::new();
        write_text(&report(args), args, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn what_is_not_known_is_said_in_full() {
        let text = text(&args());
        let lines: Vec<_> = text.lines().collect();
        let long_ago = day(NOW - 200 * 86_400);
        let yesterday = day(NOW - 86_400);
        assert_eq!(
            lines[..4],
            [
                "              SPACE  LAST USED     PROGRAM".to_owned(),
                format!("            3.0 GiB  {long_ago}    Lantern 2.1, Kite Works"),
                "   declared 1.0 GiB  not detected  Atelier 2.1, Kite Works".to_owned(),
                format!("            unknown  {yesterday}    Harbour 2.1, Kite Works"),
            ]
        );
        assert!(text.contains(words::WHAT_DECLARED_IS));
        assert!(text.contains(&words::what_not_detected_is(false)));
        assert!(text.contains(&words::components_left_out(1)));
    }

    #[test]
    fn programs_used_little_are_listed_alone() {
        let args = ProgramsArgs {
            little_used: true,
            ..args()
        };
        let text = text(&args);
        assert!(text.contains("Lantern"), "{text}");
        for other in ["Atelier", "Harbour", "Shared", "components"] {
            assert!(!text.contains(other), "{other}: {text}");
        }
    }

    #[test]
    fn no_more_than_asked_are_named() {
        let args = ProgramsArgs { top: 1, ..args() };
        let text = text(&args);
        assert!(text.contains("\nand 2 more\n"), "{text}");
        assert!(!text.contains("Atelier"), "{text}");
    }

    #[test]
    fn json_tells_the_same() {
        let args = ProgramsArgs {
            components: true,
            top: 3,
            ..args()
        };
        let mut out = Vec::new();
        write_json(&report(&args), args.top, &mut out).unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["command"], "programs");
        assert_eq!(value["format"], 1);
        assert_eq!(value["total"], 4);
        assert_eq!(value["components_left_out"], 0);
        assert_eq!(value["programs"].as_array().unwrap().len(), 3);
        assert_eq!(
            value["programs"][0],
            json!({
                "id": r"user\Lantern 2.1",
                "name": "Lantern 2.1",
                "publisher": "Kite Works",
                "version": "2.1",
                "kind": "program",
                "folder": null,
                "bytes": 3 * GIB,
                "bytes_from": "measured",
                "installed": null,
                "last_used": NOW - 200 * 86_400,
                "little_used": true,
                "removal": "own_uninstaller",
            })
        );
        assert_eq!(value["programs"][1]["bytes_from"], "declared");
        assert_eq!(value["programs"][2]["bytes_from"], Value::Null);
    }
}

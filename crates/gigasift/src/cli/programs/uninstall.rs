//! `gigasift programs uninstall`: asks, has the uninstaller of a program started, and waits.

use std::io::{self, Write};
use std::sync::Arc;
use std::time::Instant;

use gigasift_app::programs::{
    self as app, ListedProgram, Outcome, ProgramKind, Programs, RemovalWay,
};
use gigasift_core::scan::Progress;

use super::{day, space_text, title};
use crate::cli::{Exit, Failure};
use crate::show::printable;
use crate::terminal::{Talk, watch_saying};
use crate::words;

/// The whole answer to the question.
const YES: &str = "yes";
/// Programs named where none has the name that was typed.
const MOST_NAMED: usize = 10;

pub(super) struct Desk<'a, T, O, W> {
    pub talk: &'a mut T,
    pub out: O,
    pub err: W,
    pub progress: &'a dyn Fn() -> Arc<Progress>,
}

/// `listed` is all that is installed.
pub(super) fn uninstall<T: Talk, O: Write, W: Write>(
    name: &str,
    listed: &[ListedProgram],
    programs: &mut dyn Programs,
    desk: &mut Desk<'_, T, O, W>,
) -> Result<Exit, Failure> {
    if !desk.talk.is_interactive() {
        return Err(Failure::Usage(words::NO_TERMINAL_TO_UNINSTALL));
    }
    let chosen = match choose(name, listed, desk)? {
        Ok(chosen) => chosen,
        Err(exit) => return Ok(exit),
    };
    let program = &chosen.program;
    describe(chosen, &mut desk.err)?;
    if program.removal == RemovalWay::SettingsOnly {
        desk.say(words::ONLY_FROM_THE_SETTINGS);
        return Ok(Exit::Failed);
    }
    if desk.talk.ask(words::UNINSTALL_QUESTION)?.as_deref() != Some(YES) {
        desk.say(words::CANCELLED_EARLY);
        return Ok(Exit::NotConfirmed);
    }

    let progress = (desk.progress)();
    let started = Instant::now();
    let done = {
        let err = &mut desk.err;
        watch_saying(
            || Some(words::waiting(started.elapsed().as_secs())),
            || {
                app::uninstall(programs, chosen, &progress, || {
                    // Nothing is left to report to if standard error is gone.
                    _ = writeln!(err, "{}", words::waiting_for(program.removal));
                })
            },
        )
    };
    if let Some(why) = &done.unlogged {
        desk.say(&words::end_not_logged(why));
    }
    match done.outcome {
        Outcome::NoLog(why) => {
            desk.say(&words::uninstall_not_logged(&why));
            Ok(Exit::Failed)
        }
        Outcome::NotStarted(error) => {
            desk.say(&words::uninstall_error(&error));
            Ok(Exit::Failed)
        }
        Outcome::Gone { left } => {
            writeln!(desk.out, "{}", words::uninstalled(&program.name))?;
            match left {
                Some(left) if left.is_empty() => {}
                Some(left) => {
                    writeln!(desk.out, "\n{}", words::LEFT_BEHIND)?;
                    for path in left {
                        writeln!(desk.out, "  gigasift delete \"{}\"", printable(&path))?;
                    }
                }
                None => desk.say(words::LEFTOVERS_UNKNOWN),
            }
            Ok(Exit::Done)
        }
        Outcome::StillThere => {
            writeln!(desk.out, "{}", words::still_installed(&program.name))?;
            Ok(Exit::Partly)
        }
        Outcome::Failed(why) => {
            desk.say(&words::uninstall_failed(&why));
            Ok(Exit::Failed)
        }
        Outcome::Unknown => {
            desk.say(words::UNINSTALL_UNKNOWN);
            Ok(Exit::Partly)
        }
    }
}

impl<T: Talk, O: Write, W: Write> Desk<'_, T, O, W> {
    fn say(&mut self, text: &str) {
        // Nothing is left to report to if standard error is gone.
        _ = writeln!(self.err, "{}", printable(text));
    }
}

/// The one with this whole name, in any case. If there are several, the user says which.
fn choose<'l, T: Talk, O: Write, W: Write>(
    name: &str,
    listed: &'l [ListedProgram],
    desk: &mut Desk<'_, T, O, W>,
) -> io::Result<Result<&'l ListedProgram, Exit>> {
    let wanted = name.trim().to_lowercase();
    let named = |listed: &&ListedProgram| listed.program.name.to_lowercase() == wanted;
    let found: Vec<_> = listed.iter().filter(named).collect();
    match found[..] {
        [] => {
            desk.say(&words::no_program_named(name));
            let near = |listed: &&ListedProgram| {
                !wanted.is_empty() && listed.program.name.to_lowercase().contains(&wanted)
            };
            for near in listed.iter().filter(near).take(MOST_NAMED) {
                desk.say(&format!("  {}", near.program.name));
            }
            Ok(Err(Exit::Failed))
        }
        [one] => Ok(Ok(one)),
        _ => {
            for (number, one) in (1..).zip(&found) {
                let space = space_text(one.space);
                desk.say(&format!("  {number}. {}, {space}", title(&one.program)));
            }
            let answer = desk.talk.ask(words::WHICH_PROGRAM)?;
            let number = answer.and_then(|answer| answer.trim().parse::<usize>().ok());
            let chosen = number.and_then(|number| found.get(number.checked_sub(1)?));
            if chosen.is_none() {
                desk.say(words::CANCELLED_EARLY);
            }
            Ok(chosen.copied().ok_or(Exit::NotConfirmed))
        }
    }
}

/// An error if the one who answers cannot see it.
fn describe(listed: &ListedProgram, out: &mut impl Write) -> io::Result<()> {
    let program = &listed.program;
    let used = program
        .last_used
        .map_or(words::NOT_DETECTED.to_owned(), day);
    writeln!(out, "{}", title(program))?;
    writeln!(out, "  space: {}", space_text(listed.space))?;
    writeln!(out, "  last used: {used}")?;
    if let Some(folder) = &program.folder {
        writeln!(out, "  folder: {}", printable(folder))?;
    }
    let warning = match program.kind {
        ProgramKind::StoreApp => words::APP_DATA_GOES,
        ProgramKind::Component => words::COMPONENT_IS_NEEDED,
        ProgramKind::Program => words::SAVE_FIRST,
    };
    writeln!(out, "{warning}")?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use gigasift_actions::{Ending, Ticket};
    use gigasift_app::host::{HostError, LocalDateTime};
    use gigasift_app::programs::{Program, ProgramId, Space, UninstallError, Waited};

    use super::*;

    struct Fake {
        started: Vec<String>,
        start: Result<(), UninstallError>,
        waited: Waited,
        begun: Vec<String>,
        ended: Vec<String>,
        no_log: bool,
    }

    impl Programs for Fake {
        fn list(&mut self, _: &Progress) -> Result<Vec<Program>, HostError> {
            Ok(Vec::new())
        }

        fn measure(&mut self, _: &[Program], _: &Progress) -> Option<Vec<Space>> {
            None
        }

        fn start(&mut self, id: &ProgramId) -> Result<(), UninstallError> {
            self.started.push(id.key().to_owned());
            self.start.clone()
        }

        fn wait(&mut self, _: &ProgramId, _: &Progress) -> Waited {
            self.waited.clone()
        }

        fn local_date(&self, _: i64) -> Option<LocalDateTime> {
            None
        }

        fn log_start(&mut self, listed: &ListedProgram) -> Result<Ticket, String> {
            if self.no_log {
                return Err("held".into());
            }
            self.begun.push(listed.program.name.clone());
            Ok(Ticket(1))
        }

        fn log_end(&mut self, _: Ticket, ending: &Ending) -> Result<(), String> {
            self.ended.push(format!("{ending:?}"));
            Ok(())
        }

        fn left_behind(&mut self, _: &Program, _: &[Program]) -> Option<Vec<String>> {
            Some(vec![r"C:\Data\Kite".into()])
        }
    }

    /// Gives its answers one after the other.
    struct Answers(Vec<&'static str>, bool);

    impl Talk for Answers {
        fn ask(&mut self, _: &str) -> io::Result<Option<String>> {
            Ok((!self.0.is_empty()).then(|| self.0.remove(0).to_owned()))
        }

        fn is_interactive(&self) -> bool {
            self.1
        }
    }

    fn kite(key: &str, removal: RemovalWay) -> ListedProgram {
        let program = Program {
            id: ProgramId::new(key.into(), 1),
            name: "Paper Kite".into(),
            publisher: Some("Kite Works".into()),
            version: Some(key.into()),
            folder: None,
            declared: None,
            installed: None,
            last_used: None,
            kind: ProgramKind::Program,
            removal,
        };
        ListedProgram::new(program, Space::Measured(5 << 20))
    }

    struct Run {
        exit: Result<Exit, Failure>,
        fake: Fake,
        out: String,
        err: String,
    }

    fn run_with(
        name: &str,
        listed: &[ListedProgram],
        answers: &[&'static str],
        mut fake: Fake,
    ) -> Run {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let exit = uninstall(
            name,
            listed,
            &mut fake,
            &mut Desk {
                talk: &mut Answers(answers.to_vec(), true),
                out: &mut out,
                err: &mut err,
                progress: &Arc::default,
            },
        );
        let [out, err] = [out, err].map(|text| String::from_utf8(text).unwrap());
        Run {
            exit,
            fake,
            out,
            err,
        }
    }

    fn fake(waited: Waited) -> Fake {
        Fake {
            started: Vec::new(),
            start: Ok(()),
            waited,
            begun: Vec::new(),
            ended: Vec::new(),
            no_log: false,
        }
    }

    fn run(name: &str, answers: &[&'static str], waited: Waited) -> Run {
        let listed = [kite("1", RemovalWay::Own)];
        run_with(name, &listed, answers, fake(waited))
    }

    fn is(run: &Run, exit: Exit) {
        assert!(
            matches!(run.exit, Ok(ended) if ended == exit),
            "{:?} {}",
            run.exit,
            run.err
        );
    }

    #[test]
    fn a_removed_program_is_told_with_what_it_left() {
        let run = run("paper kite", &["yes"], Waited::Gone);
        is(&run, Exit::Done);
        assert_eq!(run.fake.started, ["1"]);
        assert!(
            run.out.contains(r#"gigasift delete "C:\Data\Kite""#),
            "{}",
            run.out
        );
        assert!(run.err.contains(words::SAVE_FIRST));
        assert_eq!(run.fake.begun, ["Paper Kite"]);
        assert_eq!(run.fake.ended, ["Deleted"]);
    }

    #[test]
    fn a_program_that_stays_is_told_as_still_installed() {
        let run = run("Paper Kite", &["yes"], Waited::StillThere);
        is(&run, Exit::Partly);
        assert_eq!(run.fake.ended, ["Skipped(Cancelled)"]);
        assert!(!run.out.contains("gigasift delete"));
    }

    #[test]
    fn what_went_wrong_is_told() {
        let failed = run("Paper Kite", &["yes"], Waited::Failed("busy".into()));
        is(&failed, Exit::Failed);
        assert!(failed.err.contains("busy"));
        let unknown = run("Paper Kite", &["yes"], Waited::Unknown);
        is(&unknown, Exit::Partly);
        assert!(unknown.fake.ended.is_empty());

        let listed = [kite("1", RemovalWay::Own)];
        let changed = Fake {
            start: Err(UninstallError::Changed),
            ..fake(Waited::Gone)
        };
        let run = run_with("Paper Kite", &listed, &["yes"], changed);
        is(&run, Exit::Failed);
        assert_eq!(run.fake.ended, ["Skipped(Changed)"]);
    }

    #[test]
    fn nothing_starts_without_a_whole_yes() {
        for answers in [&[][..], &["y"], &["YES"], &[""]] {
            let run = run("Paper Kite", answers, Waited::Gone);
            is(&run, Exit::NotConfirmed);
            assert!(run.fake.started.is_empty() && run.fake.begun.is_empty());
        }
        let listed = [kite("1", RemovalWay::SettingsOnly)];
        let gone = || fake(Waited::Gone);
        let run = run_with("Paper Kite", &listed, &["yes"], gone());
        is(&run, Exit::Failed);
        assert!(run.fake.started.is_empty());

        let no_log = Fake {
            no_log: true,
            ..gone()
        };
        let listed = [kite("1", RemovalWay::Own)];
        let run = run_with("Paper Kite", &listed, &["yes"], no_log);
        is(&run, Exit::Failed);
        assert!(run.fake.started.is_empty());
    }

    #[test]
    fn a_name_has_to_be_whole_and_one_of_several_is_chosen() {
        let near = run("kite", &["yes"], Waited::Gone);
        is(&near, Exit::Failed);
        assert!(near.err.contains("  Paper Kite\n"), "{}", near.err);

        let listed = [kite("1", RemovalWay::Own), kite("2", RemovalWay::Own)];
        let of = |answers: &[&'static str]| {
            let gone = fake(Waited::Gone);
            run_with("Paper Kite", &listed, answers, gone)
        };
        let second = of(&["2", "yes"]);
        is(&second, Exit::Done);
        assert_eq!(second.fake.started, ["2"]);
        for wrong in ["0", "3", "yes", ""] {
            let run = of(&[wrong, "yes"]);
            is(&run, Exit::NotConfirmed);
            assert!(run.fake.started.is_empty(), "{wrong}");
        }
    }

    #[test]
    fn nobody_to_ask_is_a_wrong_use() {
        let mut fake = fake(Waited::Gone);
        let result = uninstall(
            "Paper Kite",
            &[kite("1", RemovalWay::Own)],
            &mut fake,
            &mut Desk {
                talk: &mut Answers(vec!["yes"], false),
                out: io::sink(),
                err: io::sink(),
                progress: &Arc::default,
            },
        );
        assert!(matches!(result, Err(Failure::Usage(_))));
        assert!(fake.started.is_empty());
    }
}

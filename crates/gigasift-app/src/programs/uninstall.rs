//! The removal of one program from its start to its end, the same wherever it was asked from.

use gigasift_actions::{Ending, Failure, Skip};
use gigasift_core::scan::Progress;

use super::{ListedProgram, Programs, Space, UninstallError, Waited};

/// How the removal of a program ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Uninstalled {
    pub outcome: Outcome,
    /// Why the log of operations does not say how it ended.
    pub unlogged: Option<String>,
    /// How much less its folder takes now. `None` if that was not measured before.
    pub freed: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// Nothing was started, as the log of operations cannot be written.
    NoLog(String),
    /// Nothing was started.
    NotStarted(UninstallError),
    Gone {
        /// The folders that it left, by their full paths. `None` if that could not be told.
        left: Option<Vec<String>>,
    },
    /// The wait was stopped, and the program is still there.
    StillThere,
    /// What the system said.
    Failed(String),
    /// Whether it is still there cannot be told.
    Unknown,
}

/// Starts what removes `listed` and waits for it, until `stop` is cancelled. `started` is told when
/// the wait begins.
pub fn uninstall(
    programs: &mut dyn Programs,
    listed: &ListedProgram,
    stop: &Progress,
    started: impl FnOnce(),
) -> Uninstalled {
    let program = &listed.program;
    let ticket = match programs.log_start(listed) {
        Ok(ticket) => ticket,
        Err(error) => {
            return Uninstalled {
                outcome: Outcome::NoLog(error),
                unlogged: None,
                freed: None,
            };
        }
    };
    let outcome = match programs.start(&program.id) {
        Err(error) => Outcome::NotStarted(error),
        Ok(()) => {
            started();
            match programs.wait(&program.id, stop) {
                Waited::Gone => Outcome::Gone { left: None },
                Waited::StillThere => Outcome::StillThere,
                Waited::Failed(why) => Outcome::Failed(why),
                Waited::Unknown => Outcome::Unknown,
            }
        }
    };
    let ending = match &outcome {
        Outcome::Gone { .. } => Some(Ending::Deleted),
        Outcome::StillThere => Some(Ending::Skipped(Skip::Cancelled)),
        Outcome::Failed(why) => Some(Ending::Failed(Failure::Other(why.clone()))),
        Outcome::NotStarted(error) => Some(match error {
            UninstallError::Missing => Ending::Skipped(Skip::Missing),
            UninstallError::Changed => Ending::Skipped(Skip::Changed),
            UninstallError::System(why) => Ending::Failed(Failure::Other(why.clone())),
            other => Ending::Failed(Failure::Other(format!("{other:?}"))),
        }),
        // The log then says that it is not known.
        Outcome::Unknown | Outcome::NoLog(_) => None,
    };
    let unlogged = ending.and_then(|ending| programs.log_end(ticket, &ending).err());
    let outcome = match outcome {
        Outcome::Gone { .. } => {
            // Without the others it is not known what they use.
            let others = programs.list(&Progress::default()).ok();
            let left = others.and_then(|others| programs.left_behind(program, &others));
            Outcome::Gone { left }
        }
        other => other,
    };
    let freed = match (&outcome, listed.space) {
        (Outcome::Gone { .. }, Space::Measured(before)) => {
            let after = programs.measure(std::slice::from_ref(program), &Progress::default());
            // Without its folder there is nothing to measure.
            let after = match after.as_deref() {
                Some(&[Space::Measured(after)]) => after,
                _ => 0,
            };
            Some(before.saturating_sub(after))
        }
        _ => None,
    };
    Uninstalled {
        outcome,
        unlogged,
        freed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::programs::Space;
    use crate::programs::tests::{Fake, program};

    fn run(mut fake: Fake) -> (Outcome, Fake) {
        let listed = ListedProgram::new(program("Kite"), Space::Unknown);
        let done = uninstall(&mut fake, &listed, &Progress::default(), || {});
        assert_eq!(done.unlogged, None);
        (done.outcome, fake)
    }

    #[test]
    fn every_end_is_logged_as_it_was() {
        for (waited, outcome, logged) in [
            (
                Waited::Gone,
                Outcome::Gone {
                    left: Some(vec!["left".into()]),
                },
                &["Deleted"][..],
            ),
            (
                Waited::StillThere,
                Outcome::StillThere,
                &["Skipped(Cancelled)"],
            ),
            (
                Waited::Failed("busy".into()),
                Outcome::Failed("busy".into()),
                &["Failed(Other(\"busy\"))"],
            ),
            (Waited::Unknown, Outcome::Unknown, &[]),
        ] {
            let (ended, fake) = run(Fake {
                waited,
                ..Fake::default()
            });
            assert_eq!(ended, outcome);
            assert_eq!(fake.begun, ["Kite"]);
            assert_eq!(fake.ended, logged);
        }
    }

    #[test]
    fn only_what_was_measured_before_is_told_as_freed() {
        for (before, freed) in [
            (Space::Measured(900), Some(900)),
            (Space::Declared(900), None),
            (Space::Unknown, None),
        ] {
            let listed = ListedProgram::new(program("Kite"), before);
            let stop = Progress::default();
            let done = uninstall(&mut Fake::default(), &listed, &stop, || {});
            assert_eq!(done.freed, freed, "{before:?}");
        }
    }

    #[test]
    fn what_cannot_be_logged_or_started_is_not_waited_for() {
        let (outcome, fake) = run(Fake {
            no_log: true,
            ..Fake::default()
        });
        assert_eq!(outcome, Outcome::NoLog("held".into()));
        assert!(fake.started.is_empty());

        let (outcome, fake) = run(Fake {
            start: Err(UninstallError::Changed),
            ..Fake::default()
        });
        assert_eq!(outcome, Outcome::NotStarted(UninstallError::Changed));
        assert_eq!(fake.ended, ["Skipped(Changed)"]);
    }
}

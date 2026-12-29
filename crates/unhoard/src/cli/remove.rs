//! `unhoard delete`: what is shown, asked and told, and in which order. What may go, and whether
//! it is still what was shown, is for `unhoard-win` to say.

use std::io::{self, IsTerminal, Write};
use std::sync::Arc;

use unhoard_actions::{Choice, Irrevocable, Plan, Refusal, Request};
use unhoard_core::scan::Progress;
use unhoard_win::locate;
use unhoard_win::scanner::Target;

use super::args::RemoveArgs;
use super::{Exit, Failure};
use crate::show::{joined, printable, size};
use crate::terminal::{self, Talk, terminal, watch};
use crate::words;
use engine::{Engine, Windows};
use report::{Group, Now, Report};
use scanned::{Found, Trouble, scan, scan_around};

mod engine;
mod report;
mod scanned;
#[cfg(test)]
mod tests;
mod text;

/// The whole answer to the question before the move, and to those before what cannot be undone.
const YES: &str = "yes";
const FOREVER: &str = "delete forever";

pub fn run(args: &RemoveArgs, out: &mut impl Write) -> Result<Exit, Failure> {
    let mut desk = Desk {
        talk: &mut terminal(),
        out,
        err: io::stderr(),
        out_is_seen: io::stdout().is_terminal(),
        json: args.json,
        progress: &terminal::progress,
    };
    remove(args, &Windows, &mut desk)
}

/// Where a removal shows, asks and tells.
struct Desk<'a, T, O, W> {
    talk: &'a mut T,
    out: O,
    err: W,
    /// Whoever answers sees what is written to `out`.
    out_is_seen: bool,
    /// `out` is only for the one object at the end.
    json: bool,
    progress: &'a dyn Fn() -> Arc<Progress>,
}

impl<T: Talk, O: Write, W: Write> Desk<'_, T, O, W> {
    fn say(&mut self, text: &str) {
        // Nothing is left to report to if standard error is gone.
        _ = self.print_aside(&format!("{}\n", printable(text)));
    }

    fn print(&mut self, text: &str) -> io::Result<()> {
        self.out.write_all(text.as_bytes())?;
        self.out.flush()
    }

    fn print_aside(&mut self, text: &str) -> io::Result<()> {
        self.err.write_all(text.as_bytes())?;
        self.err.flush()
    }

    /// Shows what will happen, before anything does. If a question follows, whoever answers it has
    /// to see this.
    fn list(&mut self, text: &str, asks: bool) -> io::Result<()> {
        if !self.json {
            self.print(text)?;
        }
        if asks && (self.json || !self.out_is_seen) {
            self.print_aside(text)?;
        }
        Ok(())
    }

    /// Tells what happened, which must not get lost if nobody reads the output any more. Whether a
    /// question about it can follow.
    fn tell(&mut self, text: &str, asks: bool) -> bool {
        let printed = !self.json && self.print(text).is_ok();
        if printed && self.out_is_seen {
            return true;
        }
        let aside = asks || !(printed || self.json);
        !aside || self.print_aside(text).is_ok()
    }

    fn is_answered(&mut self, question: &str, answer: &str) -> bool {
        self.talk.ask(question).as_deref() == Some(answer)
    }
}

/// What one operation did, and where.
struct Acted<P, O> {
    group: Group,
    target: Target,
    platform: P,
    operated: O,
}

type Done<E> = Acted<<E as Engine>::Platform, <E as Engine>::Operated>;

/// The sequence for whatever is taken away: scan, list, question, move, and then with a question
/// for each what cannot be undone.
fn remove<E: Engine, T: Talk, O: Write, W: Write>(
    args: &RemoveArgs,
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
) -> Result<Exit, Failure> {
    if args.permanently && !args.dry_run && !desk.talk.is_interactive() {
        return Err(Failure::Usage(words::NO_TERMINAL_FOR_GOOD));
    }
    let (located, failed) = engine.roots(&args.paths);
    let wildcard = failed
        .iter()
        .find(|(_, error)| words::locate_refusal(error) == Some(locate::Refusal::Wildcard));
    if let Some((typed, error)) = wildcard {
        desk.say(&format!("unhoard: {}: {error}", typed.display()));
        return Ok(Exit::Usage);
    }
    let mut report = Report::new(args.dry_run);
    for (typed, error) in &failed {
        report.not_located(typed, error);
    }

    let mut found = Vec::new();
    for located in located {
        match scan_around(engine, desk, located, Choice::Recycle) {
            Ok(all) => found.push(all),
            Err((Trouble::Cancelled, _)) => {
                report.cancel();
                desk.say(words::CANCELLED_EARLY);
                return finish(&report, desk, Exit::NotConfirmed);
            }
            Err((trouble, items)) => {
                for item in items {
                    let path = item.to_string_lossy().into_owned();
                    report.refuse(path, trouble.name(), trouble.text());
                }
            }
        }
    }
    // Each with its place in `found`.
    let mut plans = Vec::new();
    for (place, found) in found.iter().enumerate() {
        if let Some((group, plan)) = planned(&mut report, found) {
            plans.push((place, group, plan));
        }
    }

    if let Some(end) = stops_at_the_list(args, engine, desk, &mut report, &found) {
        return end;
    }

    // Kept until the results are printed: Ctrl+C must not end the program before.
    let work = (desk.progress)();
    let mut operated: Vec<Option<(Group, E::Operated)>> = Vec::new();
    operated.resize_with(found.len(), || None);
    for (place, group, plan) in &plans {
        if plan.items().is_empty() || work.is_cancelled() {
            continue;
        }
        let platform = &found[*place].scanned.platform;
        let done = watch(&work, "Moving to the Recycle Bin", || {
            engine.operate(platform, plan, &[], &work)
        });
        match done {
            Ok(done) => {
                report.moved(group, engine.outcome(&done));
                operated[*place] = Some((group.clone(), done));
            }
            Err(error) => {
                report.not_begun(group, &error);
                if work.is_cancelled() {
                    report.cancel();
                }
            }
        }
    }
    if work.is_cancelled() && report.items.iter().any(|item| item.fate.is_none()) {
        report.cancel();
    }
    report.not_reached();
    // The trees go, which can be large: the disk is no longer as they have it.
    drop(plans);
    let acted = found.into_iter().zip(operated);
    let acted = acted.filter_map(|(Found { scanned, .. }, operated)| {
        let (group, operated) = operated?;
        Some(Acted {
            group,
            target: scanned.target,
            platform: scanned.platform,
            operated,
        })
    });
    let acted: Vec<Done<E>> = acted.collect();

    let frees = args.permanently && !report.is_cancelled() && report.has(Now::InBin);
    let results = text::results(&report, 0..report.items.len());
    let seen = desk.tell(&format!("\n{results}"), frees);
    complain(desk, &mut report);
    let acted = match frees && seen {
        true => free(engine, desk, &mut report, acted),
        false => acted,
    };
    if args.permanently && !report.is_cancelled() {
        delete_set_aside(engine, desk, &mut report, acted, &work);
    }

    let mut end = text::sums(&report);
    if !args.permanently && report.has(Now::SetAside) {
        end.push_str(&format!("\n{}\n", words::HOW_FOR_GOOD));
    }
    desk.tell(&end, false);
    if report.is_cancelled() {
        desk.say(words::CANCELLED);
    }
    let exit = report.exit();
    finish(&report, desk, exit)
}

/// What would be done with what was found, with all that is left out of it told in the report.
fn planned<'t, P>(report: &mut Report, found: &'t Found<P>) -> Option<(Group, Plan<'t>)> {
    let Found { scanned, items } = found;
    let mut requests: Vec<Request> = Vec::new();
    for item in items {
        match item {
            Ok(request) => requests.push(*request),
            Err(path) => {
                let why = Refusal::NotInTree;
                let path = path.to_string_lossy().into_owned();
                report.refuse(path, words::refusal_name(why), words::refusal(why));
            }
        }
    }
    match scanned.guard() {
        Ok(guard) => {
            let plan = Plan::new(&guard, &requests);
            Some((report.plan(&plan), plan))
        }
        Err(trouble) => {
            for request in &requests {
                let path = joined(scanned.tree().path(request.node));
                report.refuse(path, trouble.name(), trouble.text());
            }
            None
        }
    }
}

/// Shows the list and asks. `None` if the move is to begin, or else how the command ends with
/// nothing done.
fn stops_at_the_list<E: Engine, T: Talk, O: Write, W: Write>(
    args: &RemoveArgs,
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    report: &mut Report,
    found: &[Found<E::Platform>],
) -> Option<Result<Exit, Failure>> {
    let nothing = report.items.is_empty();
    let asks = !args.dry_run && !args.yes && !nothing && desk.talk.is_interactive();
    let mut list = text::list(report);
    if args.dry_run {
        list.push_str(&format!("{}\n", words::DRY_RUN));
        if args.permanently {
            list.push_str(&format!("{}\n", words::DRY_RUN_FOR_GOOD));
        }
    }
    if let Err(error) = desk.list(&list, asks) {
        if args.dry_run {
            return Some(Err(error.into()));
        }
        let why = words::list_not_shown(&error.to_string());
        desk.say(&format!("unhoard: {why}"));
        return Some(Ok(Exit::Failed));
    }
    // While the list is being read, and before anything changes: the next scan gains from it
    // whatever the answer.
    let opened = found.iter().map(|found| &found.scanned.opened);
    for opened in opened.filter(|opened| opened.save_due) {
        let scan = &opened.outcome;
        if let Err(error) = engine.save(&scan.tree, &scan.meta) {
            desk.say(&format!(
                "unhoard: warning: the scan was not saved: {error}"
            ));
        }
    }

    let warned = report.items.iter().any(|item| !item.warnings.is_empty());
    let objects = args.yes && (report.leaves_out() || warned);
    if objects {
        report.not_confirmed();
        let why = match args.dry_run {
            true => words::YES_WOULD_STOP,
            false => words::YES_STOPS,
        };
        desk.say(why);
        // As `say`: what cannot be told changes nothing.
        _ = desk.print_aside(&text::objections(report));
    }
    let exit = if args.dry_run {
        match report.leaves_out() {
            true => Exit::Partly,
            false => Exit::Done,
        }
    } else if nothing || (args.yes && report.leaves_out()) {
        Exit::Failed
    } else if objects {
        Exit::NotConfirmed
    } else if args.yes || (asks && desk.is_answered(words::MOVE_QUESTION, YES)) {
        return None;
    } else {
        report.not_confirmed();
        desk.say(match asks {
            true => words::NOTHING_DONE,
            false => words::NO_TERMINAL,
        });
        Exit::NotConfirmed
    };
    Some(finish(report, desk, exit))
}

/// Asks whether to delete for good what is now in the Bin, and does it.
fn free<E: Engine, T: Talk, O: Write, W: Write>(
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    report: &mut Report,
    acted: Vec<Done<E>>,
) -> Vec<Done<E>> {
    let question = words::free_question(&size(report.in_bin()));
    if !desk.is_answered(&question, FOREVER) {
        return acted;
    }
    let progress = (desk.progress)();
    let mut left = Vec::new();
    for Acted {
        group,
        target,
        platform,
        operated,
    } in acted
    {
        let operated = match engine.outcome(&operated).bin.items().is_empty() {
            true => operated,
            false => {
                let freed = watch(&progress, "Deleting for good", || {
                    let consent = Irrevocable::confirmed_by_user();
                    engine.free(&platform, operated, consent, &progress)
                });
                let in_bin = engine.outcome(&freed.left).in_bin;
                let stopped = freed.stopped.as_ref();
                report.freed(&group, &freed.results, freed.freed, in_bin, stopped);
                freed.left
            }
        };
        left.push(Acted {
            group,
            target,
            platform,
            operated,
        });
    }
    let was_there = (0..report.items.len()).filter(|&at| report.was_in_bin(at));
    let results = text::results(report, was_there);
    desk.tell(&format!("\n{results}"), false);
    complain(desk, report);
    left
}

/// Looks again at what the Bin did not take, asks whether to delete it for good, and does it. As the
/// last step it also tells the report if `work`, which Ctrl+C cancels, was stopped at a question.
fn delete_set_aside<E: Engine, T: Talk, O: Write, W: Write>(
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    report: &mut Report,
    acted: Vec<Done<E>>,
    work: &Progress,
) {
    let mut again = Vec::new();
    for Acted {
        group,
        target,
        operated,
        ..
    } in acted
    {
        if engine.outcome(&operated).set_aside.is_empty() {
            continue;
        }
        // As it is now, and not as it was before the questions.
        match scan(engine, desk, target) {
            Ok(scanned) => again.push((group, operated, scanned)),
            Err(Trouble::Cancelled) => return report.cancel(),
            Err(why) => report.not_reviewed(&group, &why),
        }
    }
    let progress = (desk.progress)();
    let mut seconds = Vec::new();
    let mut lost = Vec::new();
    for (group, operated, scanned) in &again {
        let guard = match scanned.guard() {
            Ok(guard) => guard,
            Err(why) => {
                report.not_reviewed(group, &why);
                continue;
            }
        };
        let all: Vec<usize> = (0..engine.outcome(operated).set_aside.len()).collect();
        match engine.review_again(operated, &guard, &scanned.platform, &all, &progress) {
            Ok(second) => {
                let copies = engine.left_without_copy(&second).into_iter();
                lost.extend(copies.map(|copies| {
                    let members = copies.members.iter();
                    let members = members.map(|names| joined(names.iter().map(Vec::as_slice)));
                    members.collect::<Vec<_>>()
                }));
                let last = report.review(group, engine.plan(&second));
                seconds.push((group, &scanned.platform, second, last));
            }
            Err(_) if progress.is_cancelled() => return report.cancel(),
            Err(error) => report.not_begun(group, &error),
        }
    }
    let items = seconds.iter().flat_map(|(.., last)| &last.items);
    let items: Vec<usize> = items.copied().collect();
    let space = seconds.iter().map(|(.., last)| last.space);
    let space = space.fold(0, u64::saturating_add);
    let asks = !items.is_empty();
    let left_out = report.left_out_of_review();
    let mut confirmed = false;
    if asks || !left_out.is_empty() {
        let list = text::last_chance(report, &items, &left_out, &lost);
        let seen = desk.tell(&list, asks);
        let question = words::for_good_question(items.len(), &size(space));
        confirmed = asks && seen && desk.is_answered(&question, FOREVER);
    }
    if !confirmed {
        if work.is_cancelled() {
            return report.cancel();
        }
        for (.., last) in &seconds {
            report.declined(last);
        }
        return;
    }
    for (group, platform, second, last) in seconds {
        if last.items.is_empty() {
            continue;
        }
        let deleted = watch(&progress, "Deleting for good", || {
            let consent = Irrevocable::confirmed_by_user();
            engine.delete_for_good(platform, second, consent, &progress)
        });
        match deleted {
            Ok(outcome) => report.deleted(&last, &outcome),
            Err(error) => {
                report.not_begun(group, &error);
                if progress.is_cancelled() {
                    report.cancel();
                }
            }
        }
    }
    let results = text::results(report, items);
    desk.tell(&format!("\n{results}"), false);
    complain(desk, report);
}

/// Says what went wrong with the log, which the results do not show.
fn complain<T: Talk, O: Write, W: Write>(desk: &mut Desk<'_, T, O, W>, report: &mut Report) {
    for complaint in report.take_complaints() {
        desk.say(&format!("unhoard: {complaint}"));
    }
}

/// Prints the one object, if that is what was asked for.
fn finish<T: Talk, O: Write, W: Write>(
    report: &Report,
    desk: &mut Desk<'_, T, O, W>,
    exit: Exit,
) -> Result<Exit, Failure> {
    if !desk.json {
        return Ok(exit);
    }
    let object = format!("{:#}\n", report.json("delete"));
    if let Err(error) = desk.print(&object) {
        if report.dry_run {
            return Err(error.into());
        }
        // Nobody reads the output any more, but what was done has to be told.
        _ = desk.print_aside(&object);
    }
    Ok(exit)
}

//! `unhoard delete`: what is shown, asked and told, and in which order. What may go, and whether
//! it is still what was shown, is for `unhoard-win` to say.

use std::collections::HashSet;
use std::io::{self, IsTerminal, Write};
use std::mem;
use std::sync::Arc;

use unhoard_actions::{Choice, Irrevocable, Refusal, Request};
use unhoard_app::removal::{
    PreparedReview, RemovalMode, ReviewCancelled, prepare, zip_space_warnings,
};
use unhoard_core::scan::Progress;
use unhoard_win::locate;

use super::args::{RemoveArgs, Verb};
use super::{Exit, Failure};
use crate::show::{joined, printable, size, spelled};
use crate::terminal::{self, Talk, terminal, watch};
use crate::words;
use engine::{Engine, Windows};
use report::{Group, Last, Now, Report};
pub(super) use scanned::has_all_names;
use scanned::{Area, Found, Trouble, scan, scan_around};

pub(super) mod copies;
mod engine;
mod report;
mod scanned;
#[cfg(test)]
mod tests;
mod text;
mod zip;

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
        if self.json {
            return self.print_aside(text);
        }
        self.print(text)?;
        if asks && !self.out_is_seen {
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

    /// An error if nobody was asked.
    fn is_answered(&mut self, question: &str, answer: &str) -> io::Result<bool> {
        Ok(self.talk.ask(question)?.as_deref() == Some(answer))
    }
}

/// What one operation did, and where.
struct Acted<P, O> {
    group: Group,
    area: Area,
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
        desk.say(&format!("unhoard: {}: {error}", spelled(typed)));
        return Ok(Exit::Usage);
    }
    let mut report = Report::new(args.dry_run, args.permanently);
    report.verb = args.verb;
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
                    let path = spelled(&item);
                    report.refuse(path, trouble.name(), trouble.text());
                }
            }
        }
    }
    from_list(args, engine, desk, report, found, &[], &[])
}

/// The sequence from the list on: what is asked for is in `found`, each with its open tree, and
/// `groups` are the duplicates it was chosen from, if it was. In those at the places `named` a
/// person said which copy stays. What `report` already tells is left alone.
fn from_list<E: Engine, T: Talk, O: Write, W: Write>(
    args: &RemoveArgs,
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    mut report: Report,
    found: Vec<Found<E::Platform>>,
    groups: &[unhoard_dupes::Group],
    named: &[usize],
) -> Result<Exit, Failure> {
    // Each with its place in `found`.
    let mut plans = Vec::new();
    for (place, found) in found.iter().enumerate() {
        match planned(engine, desk, &mut report, found) {
            Ok(Some((group, review))) => plans.push((place, group, review)),
            Ok(None) => {}
            Err(ReviewCancelled) => {
                report.cancel();
                desk.say(words::CANCELLED_EARLY);
                return finish(&report, desk, Exit::NotConfirmed);
            }
        }
    }
    for warning in zip_space_warnings(engine, plans.iter().map(|(.., review)| review)) {
        report.short_of_space(words::short_of_space(
            &warning.root,
            &size(warning.free),
            &size(warning.needed),
        ));
    }
    if args.permanently {
        for (place, group, _) in &plans {
            let platform = &found[*place].scanned.platform;
            let kept = !engine.finds_again(platform) && engine.has_bin(platform);
            if !group.is_empty() && kept {
                report.not_to_be_found(group);
            }
        }
    }

    if let Some(end) = stops_at_the_list(args, engine, desk, &mut report, &found) {
        return end;
    }

    // Kept until the results are printed: Ctrl+C must not end the program before.
    let work = (desk.progress)();
    let mut operated: Vec<Option<(Group, E::Operated)>> = Vec::new();
    operated.resize_with(found.len(), || None);
    for (place, group, review) in &plans {
        let plan = &review.plan;
        if plan.items().is_empty() || work.is_cancelled() {
            continue;
        }
        let platform = &found[*place].scanned.platform;
        let doing = match args.verb {
            Verb::Delete => words::MOVING,
            Verb::Zip => words::ZIPPING,
        };
        let done = watch(&work, doing, || {
            engine.operate(platform, plan, groups, &work)
        });
        match done {
            Ok(done) => {
                let outcome = engine.outcome(&done);
                report.moved(group, outcome);
                for (at, (item, result)) in
                    group.clone().zip(plan.items().iter().zip(&outcome.results))
                {
                    let names = plan.tree().path(item.node);
                    if engine.archive(&done, &names).is_some() {
                        report.made(at, result.written);
                    }
                }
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
    if work.is_cancelled() && report.has_undone() {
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
            area: scanned.area,
            platform: scanned.platform,
            operated,
        })
    });
    let acted: Vec<Done<E>> = acted.collect();

    let permanently = args.permanently && !report.is_cancelled();
    // Each zip is named once, before what became of the folders.
    let mut results = text::zips(&report);
    if !results.is_empty() {
        results.push('\n');
    }
    results.push_str(&text::results(&report, 0..report.items.len()));
    // Nothing is asked about what could not be done whatever the answer.
    let (mut frees, mut kept) = (false, Vec::new());
    for done in acted.iter().filter(|_| permanently) {
        if engine.finds_again(&done.platform) {
            frees |= done.group.clone().any(|at| report.is_at(at, Now::InBin));
        } else {
            kept.extend(report.keep_in_bin(&done.group));
        }
    }
    results.push_str(&text::kept_in_bin(&report, &kept));
    let seen = desk.tell(&format!("\n{results}"), frees);
    complain(desk, &mut report);
    let acted = if frees && seen {
        free(engine, desk, &mut report, acted)
    } else {
        if frees {
            report.not_offered();
            report.not_shown();
        }
        acted
    };
    if args.permanently && !report.is_cancelled() {
        delete_set_aside(engine, desk, &mut report, acted, named);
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
/// For a zip that takes reading the folders, which Ctrl+C can stop.
fn planned<'t, E: Engine, T: Talk, O: Write, W: Write>(
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    report: &mut Report,
    found: &'t Found<E::Platform>,
) -> Result<Option<(Group, PreparedReview<'t>)>, ReviewCancelled> {
    let Found { scanned, items } = found;
    let mut requests: Vec<Request> = Vec::new();
    for item in items {
        match item {
            // What could not be opened by its name is told before the question, not after it.
            Ok(request) => match engine.unopenable(scanned.tree(), request.node) {
                Some(why) => {
                    let path = joined(scanned.tree().path(request.node));
                    report.refuse(path, words::UNOPENABLE_NAME, words::not_acted_on(&why));
                }
                None => requests.push(*request),
            },
            Err(path) => {
                let why = Refusal::NotInTree;
                let path = spelled(path);
                report.refuse(path, words::refusal_name(why), words::refusal(why));
            }
        }
    }
    match scanned.guard() {
        Ok(guard) => {
            let mode = match report.verb {
                Verb::Delete => RemovalMode::Recycle,
                Verb::Zip => RemovalMode::Zip,
            };
            let progress = (mode == RemovalMode::Zip).then(desk.progress);
            let review = prepare(
                engine,
                &guard,
                &requests,
                mode,
                progress.as_deref().unwrap_or(&Progress::default()),
                |engine, folder, progress| {
                    watch(progress, words::ESTIMATING, || {
                        engine.estimate(folder, progress)
                    })
                },
                |node, why| {
                    let path = joined(scanned.tree().path(node));
                    let (reason, text) = zip::refusal(&path, why);
                    report.refuse(path, reason, text);
                },
            )?;
            let group = report.plan(&review.plan, scanned.has_all_names());
            report.zips(&group, &review);
            Ok(Some((group, review)))
        }
        Err(trouble) => {
            for request in &requests {
                let path = joined(scanned.tree().path(request.node));
                report.refuse(path, trouble.name(), trouble.text());
            }
            Ok(None)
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
            let later = match args.verb {
                Verb::Delete => words::DRY_RUN_FOR_GOOD,
                Verb::Zip => words::DRY_RUN_FOR_GOOD_ZIP,
            };
            list.push_str(&format!("{later}\n"));
        }
    }
    if let Err(error) = desk.list(&list, asks) {
        if args.dry_run {
            // The object has all of it, and a reader that left had what it wanted.
            let gone = error.kind() == io::ErrorKind::BrokenPipe;
            return Some(match desk.json || gone {
                true => finish(report, desk, dry_exit(args, report)),
                false => Err(error.into()),
            });
        }
        report.list_not_shown();
        let why = words::list_not_shown(&error.to_string());
        desk.say(&format!("unhoard: {why}"));
        return Some(finish(report, desk, Exit::Failed));
    }
    // While the list is being read, and before anything changes: the next scan gains from it
    // whatever the answer.
    let opened = found.iter().map(|found| &found.scanned.opened);
    for opened in opened.filter(|opened| opened.save_due) {
        let scan = &opened.outcome;
        if let Err(error) = engine.save(&scan.tree, &scan.meta) {
            let why = words::scan_not_saved(&error.to_string());
            desk.say(&format!("unhoard: warning: {why}"));
        }
    }

    let objects = args.yes && (report.leaves_out() || report.is_warned());
    if objects {
        desk.say(match args.dry_run {
            true => words::YES_WOULD_STOP,
            false => words::YES_STOPS,
        });
        if !args.dry_run {
            report.not_confirmed();
        }
        // As `say`: what cannot be told changes nothing.
        _ = desk.print_aside(&text::objections(report));
    }
    let exit = if args.dry_run {
        dry_exit(args, report)
    } else if let Some(exit) = stopped_by_the_list(args, report) {
        exit
    } else if args.yes {
        return None;
    } else {
        let question = match args.verb {
            Verb::Delete => words::MOVE_QUESTION,
            Verb::Zip => words::ZIP_QUESTION,
        };
        let answer = asks.then(|| desk.is_answered(question, YES));
        if matches!(answer, Some(Ok(true))) {
            return None;
        }
        if (desk.progress)().is_cancelled() {
            report.cancel();
            desk.say(words::CANCELLED_EARLY);
        } else {
            match answer {
                Some(Ok(_)) => {
                    report.not_confirmed();
                    desk.say(words::NOTHING_DONE);
                }
                Some(Err(error)) => {
                    report.not_asked();
                    desk.say(&words::not_asked(&error.to_string()));
                }
                None => {
                    report.not_asked();
                    let advise = !report.leaves_out() && !report.is_warned();
                    desk.say(words::no_terminal(advise));
                }
            }
        }
        Exit::NotConfirmed
    };
    Some(finish(report, desk, exit))
}

/// How the command ends if the list alone decides it: nothing on it, or something that `--yes`
/// does not go on with.
fn stopped_by_the_list(args: &RemoveArgs, report: &Report) -> Option<Exit> {
    if report.items.is_empty() || (args.yes && report.leaves_out()) {
        Some(Exit::Failed)
    } else if args.yes && report.is_warned() {
        Some(Exit::NotConfirmed)
    } else {
        None
    }
}

/// As the run would end if all of it went well.
fn dry_exit(args: &RemoveArgs, report: &Report) -> Exit {
    let not_all = report.leaves_out() || !report.not_found_again.is_empty();
    stopped_by_the_list(args, report).unwrap_or(match not_all {
        true => Exit::Partly,
        false => Exit::Done,
    })
}

/// Asks whether to delete for good what is now in the Bin, and does it.
fn free<E: Engine, T: Talk, O: Write, W: Write>(
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    report: &mut Report,
    acted: Vec<Done<E>>,
) -> Vec<Done<E>> {
    let bytes = size(report.to_free());
    let question = match report.verb {
        Verb::Delete => words::free_question(&bytes, report.frees_at_most()),
        Verb::Zip => words::free_zipped_question(&bytes, report.frees_at_most()),
    };
    let answer = desk.is_answered(&question, FOREVER);
    let progress = (desk.progress)();
    if !matches!(answer, Ok(true)) {
        if progress.is_cancelled() {
            report.cancel();
        } else if let Err(error) = answer {
            report.not_offered();
            report.not_asked();
            desk.say(&words::not_asked(&error.to_string()));
        }
        return acted;
    }
    let mut left = Vec::new();
    for Acted {
        group,
        area,
        platform,
        operated,
    } in acted
    {
        let nothing = engine.outcome(&operated).bin.items().is_empty();
        let operated = if nothing || !engine.finds_again(&platform) {
            operated
        } else if progress.is_cancelled() {
            report.cancel();
            report.not_freed(&group);
            operated
        } else {
            let freed = watch(&progress, words::DELETING, || {
                let consent = Irrevocable::confirmed_by_user();
                engine.free(&platform, operated, consent, &progress)
            });
            let in_bin = engine.outcome(&freed.left).in_bin;
            let stopped = freed.stopped.as_ref();
            report.freed(&group, &freed.results, freed.freed, in_bin, stopped);
            report.lacking(&group, &freed.lacking);
            freed.left
        };
        left.push(Acted {
            group,
            area,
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

/// Looks again at what the Bin did not take, asks whether to delete it for good, and does it.
/// What would by now take the last copy of a group at the places `named` is not offered.
fn delete_set_aside<E: Engine, T: Talk, O: Write, W: Write>(
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    report: &mut Report,
    acted: Vec<Done<E>>,
    named: &[usize],
) {
    let mut again = Vec::new();
    for Acted {
        group,
        area,
        operated,
        ..
    } in acted
    {
        if engine.outcome(&operated).set_aside.is_empty() {
            continue;
        }
        // As it is now, and not as it was before the questions.
        match scan(engine, desk, area) {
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
        let set_aside = &engine.outcome(operated).set_aside;
        let mut chosen: Vec<usize> = (0..set_aside.len()).collect();
        let reviewed = loop {
            let second =
                engine.review_again(operated, &guard, &scanned.platform, &chosen, &progress);
            let Ok(second) = second else {
                break second.map(|second| (second, Vec::new()));
            };
            let copies = engine.left_without_copy(&second);
            let of_named = copies.iter().filter(|lost| named.contains(&lost.group));
            let last: HashSet<_> = of_named.flat_map(|lost| &lost.items).collect();
            if last.is_empty() {
                break Ok((second, copies));
            }
            let is_last = |&at: &usize| last.iter().any(|path| set_aside[at].path() == **path);
            let (mut out, mut stay): (Vec<_>, Vec<_>) = chosen.iter().copied().partition(is_last);
            // In doubt nothing goes.
            if out.is_empty() {
                mem::swap(&mut out, &mut stay);
            }
            chosen = stay;
            for at in out {
                report.keep_last_copy(group, set_aside[at].path());
            }
        };
        match reviewed {
            Ok((second, copies)) => {
                lost.extend(copies.into_iter().map(|copies| {
                    let members = copies.members.iter();
                    let members = members.map(|names| joined(names.iter().map(Vec::as_slice)));
                    members.collect::<Vec<_>>()
                }));
                let last = report.review(group, engine.plan(&second), scanned.has_all_names());
                seconds.push((group, &scanned.platform, second, last));
            }
            Err(_) if progress.is_cancelled() => return report.cancel(),
            Err(error) => report.not_begun(group, &error),
        }
    }
    let lasts: Vec<&Last> = seconds.iter().map(|(.., last)| last).collect();
    let count: usize = lasts.iter().map(|last| last.items.len()).sum();
    let space = lasts.iter().map(|last| last.space);
    let space = space.fold(0, u64::saturating_add);
    let at_most = lasts.iter().any(|last| last.is_at_most());
    let left_out = report.left_out_of_review();
    if count == 0 && left_out.is_empty() {
        return;
    }
    let list = text::last_chance(report, &lasts, &left_out, &lost);
    let shown = desk.tell(&list, count > 0);
    if !shown || count == 0 {
        // Nobody was asked, so nothing was declined.
        if count > 0 {
            report.not_shown();
        }
        return;
    }
    let question = words::for_good_question(count, &size(space), at_most);
    let answer = desk.is_answered(&question, FOREVER);
    if !matches!(answer, Ok(true)) {
        if progress.is_cancelled() {
            return report.cancel();
        }
        match answer {
            Ok(_) => {
                for last in lasts {
                    report.declined(last);
                }
            }
            Err(error) => {
                report.not_asked();
                desk.say(&words::not_asked(&error.to_string()));
            }
        }
        return;
    }
    let mut items = Vec::new();
    for (group, platform, second, last) in seconds {
        if last.items.is_empty() {
            continue;
        }
        items.extend(last.all());
        if progress.is_cancelled() {
            report.cancel();
            report.not_deleted(&last);
            continue;
        }
        let deleted = watch(&progress, words::DELETING, || {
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
    let object = format!("{:#}\n", report.json(exit));
    if let Err(error) = desk.print(&object) {
        if report.dry_run {
            // A reader that left had what it wanted: the run ends as it would.
            return match error.kind() {
                io::ErrorKind::BrokenPipe => Ok(exit),
                _ => Err(error.into()),
            };
        }
        // Nobody reads the output any more, but what was done has to be told.
        _ = desk.print_aside(&object);
    }
    Ok(exit)
}

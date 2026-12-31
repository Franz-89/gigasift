//! `unhoard duplicates --delete`: which copy of each group stays is asked, and what the others
//! amount to goes the way of any removal.

use std::collections::HashSet;
use std::io::{self, IsTerminal, Write};
use std::iter::successors;
use std::mem;

use unhoard_actions::{Choice, Guard, Place, Plan, Request, Verdict};
use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::{Group, Report as Search};
use unhoard_win::act::WinPlatform;
use unhoard_win::scanner::Target;
use unhoard_win::store::Opened;

use super::engine::{Engine, Windows};
use super::report::Report;
use super::scanned::{Area, Found, Scanned};
use super::{Desk, finish, from_list};
use crate::cli::args::RemoveArgs;
use crate::cli::duplicates::{ordered, shown};
use crate::cli::{Exit, Failure};
use crate::show::{joined, printable, size};
use crate::terminal::{self, Talk, terminal};
use crate::words;

/// The answer that ends the choice.
const NO_MORE: &str = "q";

/// [`delete`], on this PC, of what was just searched.
#[expect(clippy::too_many_arguments)]
pub(in crate::cli) fn run(
    args: &RemoveArgs,
    target: Target,
    opened: Opened,
    places: Vec<Place>,
    platform: WinPlatform,
    search: &Search,
    top: usize,
    out: &mut impl Write,
) -> Result<Exit, Failure> {
    let mut desk = Desk {
        talk: &mut terminal(),
        out,
        err: io::stderr(),
        out_is_seen: io::stdout().is_terminal(),
        json: args.json,
        progress: &terminal::progress,
    };
    let scanned = Scanned {
        area: Area::of(target),
        opened,
        places,
        platform,
    };
    delete(args, &Windows, &mut desk, scanned, search, top)
}

/// What the person chose.
#[derive(Default)]
struct Choices {
    /// The groups that were asked about, skipped ones too: what is moved is compared with them.
    asked: Vec<Group>,
    /// Those of which a copy was named, and for each what then goes.
    chosen: Vec<Group>,
    going: Vec<Vec<Request>>,
    /// The places in `asked` of those in `chosen`.
    named: Vec<usize>,
}

/// How the choice ended.
enum End {
    Done,
    Cancelled,
    /// Nothing that is a line came back.
    Unanswered,
    /// A question reached nobody.
    NotAsked(io::Error),
    NotShown(io::Error),
}

/// Asks which copy stays of the `top` groups that give back the most, and takes away the others.
/// `search` must be of the tree of `scanned`.
pub(super) fn delete<E: Engine, T: Talk, O: Write, W: Write>(
    args: &RemoveArgs,
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    scanned: Scanned<E::Platform>,
    search: &Search,
    top: usize,
) -> Result<Exit, Failure> {
    let mut report = Report::new(args.dry_run, args.permanently);
    report.command = Some("duplicates");
    let groups = shown(search, top);
    if groups.is_empty() {
        let (found, most) = (search.groups.len(), !scanned.has_all_names());
        let total = words::groups_total(found, 0, search.recoverable, most, size);
        desk.say(&total);
        return finish(&report, desk, Exit::Done);
    }

    let mut choices = Choices::default();
    let guard = scanned.guard().ok();
    let shown_with = Shown {
        tree: scanned.tree(),
        guard: guard.as_ref(),
        at_most: !scanned.has_all_names(),
    };
    match choose(engine, desk, &shown_with, &groups, &mut choices) {
        End::Done => {}
        End::Cancelled => {
            report.cancel();
            desk.say(words::CANCELLED_EARLY);
            return finish(&report, desk, Exit::NotConfirmed);
        }
        End::Unanswered => {
            report.not_confirmed();
            desk.say(words::NOTHING_DONE);
            return finish(&report, desk, Exit::NotConfirmed);
        }
        End::NotAsked(error) => {
            report.not_asked();
            desk.say(&words::not_asked(&error.to_string()));
            return finish(&report, desk, Exit::NotConfirmed);
        }
        End::NotShown(error) => {
            report.list_not_shown();
            let why = words::list_not_shown(&error.to_string());
            desk.say(&format!("unhoard: {why}"));
            return finish(&report, desk, Exit::Failed);
        }
    }
    if let Some(guard) = &guard {
        keep_a_copy(engine, &scanned.platform, guard, &mut choices, &mut report);
    }
    drop(guard);

    let going = choices.going.iter().flatten();
    let items: Vec<_> = going.map(|&request| Ok(request)).collect();
    if items.is_empty() && !report.leaves_out() {
        desk.say(words::NOTHING_CHOSEN);
        return finish(&report, desk, Exit::Done);
    }
    let found = vec![Found { scanned, items }];
    let Choices { asked, named, .. } = choices;
    from_list(args, engine, desk, report, found, &asked, &named)
}

/// What the groups are shown with.
struct Shown<'a, 't> {
    tree: &'t Tree,
    guard: Option<&'a Guard<'t>>,
    /// A file can have a name that the scan did not see.
    at_most: bool,
}

/// Shows each group and asks which of its copies stays.
fn choose<E: Engine, T: Talk, O: Write, W: Write>(
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    shown_with: &Shown<'_, '_>,
    groups: &[&Group],
    choices: &mut Choices,
) -> End {
    let &Shown { tree, guard, .. } = shown_with;
    // The members of the groups in which a copy was named, and the folders around them.
    let (mut taken, mut around) = (HashSet::new(), HashSet::new());
    let above = |node| successors(Some(node), |&node| tree.parent(node));
    let mut later = 0;
    for (number, &group) in groups.iter().enumerate() {
        // One operation cannot take from a folder and also from what lies in it.
        let overlaps = group.members.iter().any(|&member| {
            around.contains(&member) || above(member).any(|node| taken.contains(&node))
        });
        if overlaps {
            later += 1;
            continue;
        }
        let copies = ordered(tree, group);
        // What cannot be opened by its name can neither go nor be compared with what goes.
        let unopenable: Vec<Option<String>> = copies
            .iter()
            .map(|&(node, _)| engine.unopenable(tree, node))
            .collect();
        let refused: Vec<Option<String>> = copies
            .iter()
            .zip(&unopenable)
            .map(|(&(node, _), name)| match name {
                Some(why) => Some(words::not_acted_on(why)),
                None => match guard?.verdict(node) {
                    Verdict::Refused(why) => Some(words::refusal(why)),
                    _ => None,
                },
            })
            .collect();
        let proposed = unopenable.first().is_some_and(Option::is_none);
        let text = shown_group(shown_with, number + 1, group, &copies, &refused, proposed);
        if let Err(error) = desk.list(&text, true) {
            return End::NotShown(error);
        }
        choices.asked.push(group.clone());
        let picked = loop {
            let answer = desk.talk.ask(words::WHICH_STAYS);
            if (desk.progress)().is_cancelled() {
                return End::Cancelled;
            }
            let answer = match answer {
                Ok(Some(answer)) => answer,
                Ok(None) => return End::Unanswered,
                Err(error) => return End::NotAsked(error),
            };
            match answer.trim() {
                "" => break None,
                NO_MORE => {
                    tell_later(desk, later);
                    return End::Done;
                }
                typed => {
                    let place = typed.parse::<usize>().ok();
                    let place = place.and_then(|typed| typed.checked_sub(1));
                    if let Some(place) = place.filter(|&place| place < copies.len()) {
                        if unopenable[place].is_none() {
                            break Some(place);
                        }
                        desk.say(words::UNOPENABLE_STAYS);
                    }
                }
            }
        };
        let Some(stays) = picked else {
            continue;
        };
        let others = copies.iter().zip(&refused).enumerate();
        let others = others.filter(|&(place, (_, refused))| place != stays && refused.is_none());
        let going: Vec<Request> = others
            .map(|(_, (&(node, _), _))| Request {
                node,
                choice: Choice::Recycle,
            })
            .collect();
        // A group from which nothing goes keeps no other from being asked about.
        if going.is_empty() {
            continue;
        }
        for &member in &group.members {
            taken.insert(member);
            around.extend(above(member).skip(1));
        }
        choices.going.push(going);
        choices.chosen.push(group.clone());
        choices.named.push(choices.asked.len() - 1);
    }
    tell_later(desk, later);
    End::Done
}

fn tell_later<T: Talk, O: Write, W: Write>(desk: &mut Desk<'_, T, O, W>, groups: usize) {
    if groups > 0 {
        desk.say(&words::left_for_later(groups));
    }
}

/// A group as it is shown before its question, the copy proposed to stay first.
fn shown_group(
    &Shown { tree, at_most, .. }: &Shown<'_, '_>,
    number: usize,
    group: &Group,
    copies: &[(NodeId, String)],
    refused: &[Option<String>],
    proposed: bool,
) -> String {
    let each = tree.totals(group.keep).logical;
    let members = group.members.len();
    let recoverable = group.recoverable;
    let heading = words::group_heading(group.kind, members, each, recoverable, at_most, size);
    let mut text = format!("{number}. {heading}\n");
    for (place, ((node, path), refused)) in copies.iter().zip(refused).enumerate() {
        let mut row = format!("  {}  {}", place + 1, printable(path));
        if place == 0 && proposed {
            row.push_str(&format!("  ({})", words::proposed_to_stay(group.reason)));
        }
        if let Some(why) = refused {
            row.push_str(&format!("  ({})", words::copy_stays(why)));
        }
        if has_other_names(tree, *node) {
            let why = match tree.flags(*node).contains(Flags::DIRECTORY) {
                true => words::OTHER_NAMES_INSIDE,
                false => words::OTHER_NAMES,
            };
            row.push_str(&format!("  ({why})"));
        }
        text.push_str(&row);
        text.push('\n');
    }
    text.push('\n');
    text
}

/// Whether a file that is or lies in `member` has a further name.
fn has_other_names(tree: &Tree, member: NodeId) -> bool {
    let mut left = vec![member];
    while let Some(node) = left.pop() {
        let flags = tree.flags(node);
        if flags.contains(Flags::DIRECTORY) {
            left.extend(tree.children(node));
        } else if !flags.contains(Flags::LINK) && tree.nodes_of(tree.file_id(node)).len() > 1 {
            return true;
        }
    }
    false
}

/// Takes back what would leave a group of which a copy was named without any. None should, as
/// the named copy is not among what goes and no two of the groups lie in one another.
fn keep_a_copy<E: Engine>(
    engine: &E,
    platform: &E::Platform,
    guard: &Guard<'_>,
    choices: &mut Choices,
    report: &mut Report,
) {
    let Choices { chosen, going, .. } = choices;
    loop {
        let all: Vec<Request> = going.iter().flatten().copied().collect();
        let plan = Plan::new(guard, &all);
        let (lost, name, why) = match engine.left_without_copy_by(platform, &plan, chosen) {
            Ok(lost) if lost.is_empty() => return,
            Ok(lost) => (lost, words::LAST_COPY_NAME, words::LAST_COPY.to_owned()),
            // In doubt nothing goes.
            Err(error) => {
                let name = words::not_begun_error_name(&error);
                (Vec::new(), name, words::not_begun_error(&error))
            }
        };
        let mut dropped = Vec::new();
        for at in lost {
            dropped.extend(going.get_mut(at).map(mem::take).unwrap_or_default());
        }
        if dropped.is_empty() {
            dropped = going.iter_mut().flat_map(mem::take).collect();
        }
        if dropped.is_empty() {
            return;
        }
        let tree = plan.tree();
        for request in dropped {
            report.refuse(joined(tree.path(request.node)), name, why.clone());
        }
    }
}

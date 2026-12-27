//! Decides what may be proposed and collects it. It knows no application.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};

use crate::claims::Claims;
use crate::index::{self, Mark};
use crate::types::{
    Action, Answer, Evidence, Facts, Level, Outcome, PlaceKind, Question, RuleId, Suggestion,
};

const DAY: i64 = 86_400;

pub(crate) struct Run<'a> {
    pub(crate) tree: &'a Tree,
    pub(crate) facts: &'a Facts<'a>,
    marks: Vec<Mark>,
    claims: Claims,
    /// Nodes an answer says are not open.
    closed: HashSet<NodeId>,
    /// What answers say of Git; a yes holds over a no.
    versioned: HashMap<NodeId, bool>,
    outcome: Outcome,
}

/// A node that may be proposed, with the bytes it would add.
#[derive(Clone, Copy)]
pub(crate) struct Candidate {
    node: NodeId,
    pub(crate) bytes: u64,
}

/// What tells one suggestion from another.
#[derive(Clone, Copy)]
pub(crate) struct Group {
    pub(crate) rule: RuleId,
    pub(crate) level: Level,
    pub(crate) app: Option<&'static str>,
    action: Action,
    /// One suggestion for each node.
    pub(crate) apart: bool,
}

impl Group {
    pub(crate) fn new(rule: RuleId, level: Level, action: Action) -> Self {
        Self {
            rule,
            level,
            app: None,
            action,
            apart: false,
        }
    }
}

impl<'a> Run<'a> {
    pub(crate) fn new(tree: &'a Tree, facts: &'a Facts<'a>) -> Self {
        let mut closed = HashSet::new();
        let mut versioned = HashMap::new();
        for &answer in facts.answers {
            match answer {
                Answer::InUse(node, false) => {
                    closed.insert(node);
                }
                // Marked in the index: it vetoes the folders above too.
                Answer::InUse(_, true) => {}
                Answer::Versioned(node, yes) => *versioned.entry(node).or_insert(false) |= yes,
            }
        }
        Self {
            tree,
            facts,
            marks: index::marks(tree, facts),
            claims: Claims::default(),
            closed,
            versioned,
            outcome: Outcome::default(),
        }
    }

    /// The folders of a kind, each once.
    pub(crate) fn places(&self, kind: PlaceKind) -> Vec<NodeId> {
        let mut seen = HashSet::new();
        self.facts
            .places
            .iter()
            .filter(|p| p.kind == kind && self.tree.contains(p.node))
            .map(|p| p.node)
            .filter(|&n| !self.tree.flags(n).contains(Flags::LINK) && seen.insert(n))
            .collect()
    }

    /// Whether nothing inside the folder gives it a role besides temporary files.
    pub(crate) fn only_temporary(&self, folder: NodeId) -> bool {
        !self.marks[folder.0 as usize].has(index::OTHER_ROLE)
    }

    /// Where the node comes in a walk that visits folders before their content.
    pub(crate) fn position(&self, node: NodeId) -> u32 {
        self.marks[node.0 as usize].span().start
    }

    /// Every node of the tree.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = NodeId> + use<'a> {
        index::nodes(self.tree)
    }

    pub(crate) fn zone(&self, node: NodeId) -> Option<PlaceKind> {
        self.marks[node.0 as usize].zone
    }

    /// Positions of the node and what it holds.
    pub(crate) fn span(&self, node: NodeId) -> Range<u32> {
        self.marks[node.0 as usize].span()
    }

    /// Whether a developer's folder there is the user's. `shipped` says that
    /// installed programs come with folders like it.
    pub(crate) fn may_be_a_project(&self, node: NodeId, shipped: bool) -> bool {
        use PlaceKind::{Desktop, Downloads, Personal, Profile};
        let zone = self.zone(node);
        let above = self.tree.parent(node).map(|p| &self.marks[p.0 as usize]);
        let apart = index::PRIVATE | if shipped { index::PROGRAM } else { 0 };
        matches!(zone, None | Some(Desktop | Downloads | Personal | Profile))
            && !self.marks[node.0 as usize].has(index::SYSTEM)
            && !above.is_some_and(|mark| mark.has(apart))
    }

    /// True if Git is known to track nothing there; asks if that is not known.
    pub(crate) fn unversioned(&mut self, node: NodeId, under_git: bool) -> bool {
        match self.versioned.get(&node) {
            Some(&yes) => !yes,
            None if under_git || !self.facts.whole_volume => {
                self.outcome.questions.push(Question::Versioned(node));
                false
            }
            None => true,
        }
    }

    pub(crate) fn holds_git(&self, node: NodeId) -> bool {
        self.marks[node.0 as usize].has(index::GIT)
    }

    pub(crate) fn partly_unread(&self, node: NodeId) -> bool {
        self.marks[node.0 as usize].has(index::UNREAD)
    }

    /// Whether a file there is for the user to keep or not.
    pub(crate) fn is_users_own(&self, node: NodeId) -> bool {
        use PlaceKind::{Desktop, Downloads, Personal, Profile};
        let zone = self.zone(node);
        matches!(zone, None | Some(Desktop | Downloads | Personal | Profile))
            && !self.marks[node.0 as usize].has(index::NOT_OWN)
    }

    /// `None` if a rule for `place` must not propose the node, or it frees nothing.
    pub(crate) fn candidate(&self, node: NodeId, place: PlaceKind) -> Option<Candidate> {
        if self.zone(node) != Some(place) {
            return None;
        }
        self.any_zone(node)
    }

    /// For rules that are not tied to a place; another profile stays closed.
    pub(crate) fn any_zone(&self, node: NodeId) -> Option<Candidate> {
        self.outside_other_profiles(node, index::PLACE | index::IN_USE)
    }

    /// For what is only explained, which may well be open.
    pub(crate) fn explained(&self, node: NodeId) -> Option<Candidate> {
        self.outside_other_profiles(node, index::PLACE)
    }

    fn outside_other_profiles(&self, node: NodeId, veto: u16) -> Option<Candidate> {
        if self.zone(node) == Some(PlaceKind::OtherProfile) {
            return None;
        }
        self.unvetoed(node, veto)
    }

    /// Keeps every later rule away from the node and what it holds.
    pub(crate) fn reserve(&mut self, node: NodeId) {
        let span = self.span(node);
        if !self.claims.overlaps(&span) {
            self.claims.take(span);
        }
    }

    /// The content of a recycle bin, whose folder is a place and stays.
    pub(crate) fn emptying(&self, folder: NodeId) -> Option<Candidate> {
        if self.zone(folder) != Some(PlaceKind::RecycleBin) {
            return None;
        }
        // Emptying is for good: the user must have been shown everything.
        let Candidate { node, bytes } = self.unvetoed(folder, index::UNREAD | index::IN_USE)?;
        let bytes = bytes.saturating_sub(self.tree.own(folder).allocated);
        (bytes > 0).then_some(Candidate { node, bytes })
    }

    fn unvetoed(&self, node: NodeId, veto: u16) -> Option<Candidate> {
        const NEVER: Flags =
            Flags(Flags::LINK.0 | Flags::CLOUD.0 | Flags::EXTRA_NAME.0 | Flags::SYNTHETIC.0);
        let veto = veto | index::IGNORED | index::UNPLACED | index::BARRIER | index::CLOUD;
        let mark = &self.marks[node.0 as usize];
        if self.tree.flags(node).0 & NEVER.0 != 0
            || mark.has(veto)
            || self.claims.overlaps(&mark.span())
        {
            return None;
        }
        let bytes = self.tree.totals(node).allocated;
        let bytes = bytes.saturating_sub(mark.shared);
        (bytes > 0).then_some(Candidate { node, bytes })
    }

    /// Seconds since the latest change; `None` if that cannot be proven.
    pub(crate) fn age(&self, node: NodeId) -> Option<i64> {
        let dated = !self.marks[node.0 as usize].has(index::UNKNOWN_AGE);
        self.still_since(self.tree.totals(node).newest)
            .filter(|_| dated)
    }

    /// `None` for an unknown date or one in the future: neither proves anything.
    pub(crate) fn still_since(&self, newest: i64) -> Option<i64> {
        (newest != i64::MIN && newest <= self.facts.now)
            .then(|| self.facts.now.saturating_sub(newest))
    }

    pub(crate) fn seconds(&self, days: u32) -> i64 {
        i64::from(days) * DAY
    }

    pub(crate) fn older_than(&self, node: NodeId, days: u32) -> bool {
        self.age(node)
            .is_some_and(|age| age > i64::from(days) * DAY)
    }

    pub(crate) fn at_least(&self, node: NodeId, days: u32) -> bool {
        self.age(node)
            .is_some_and(|age| age >= i64::from(days) * DAY)
    }

    /// Whether an executable of the list may be running.
    pub(crate) fn may_be_running(&self, executables: &[&str]) -> bool {
        if executables.is_empty() {
            return false;
        }
        self.facts.running.is_none_or(|running| {
            running
                .iter()
                .any(|r| executables.iter().any(|e| r.eq_ignore_ascii_case(e)))
        })
    }

    /// True if known to be unused; asks if nothing is known. A node with
    /// something open inside is no candidate, so it never gets here.
    pub(crate) fn unused(&mut self, node: NodeId) -> bool {
        let known = self.closed.contains(&node);
        if !known {
            self.outcome.questions.push(Question::InUse(node));
        }
        known
    }

    pub(crate) fn propose(&mut self, group: Group, candidate: Candidate) {
        let still = self.age(candidate.node);
        self.propose_still(group, candidate, still);
    }

    /// As [`propose`](Self::propose), for a rule that tells by another age how
    /// long things have been still, in seconds.
    pub(crate) fn propose_still(&mut self, group: Group, candidate: Candidate, still: Option<i64>) {
        let Candidate { node, bytes } = candidate;
        let days = still.map(|age| (age / DAY).unsigned_abs());
        let mark = &self.marks[node.0 as usize];
        let synced = mark.has(index::SYNCED);
        self.claims.take(mark.span());

        let same = |s: &Suggestion| {
            (s.rule, s.level, s.evidence.app) == (group.rule, group.level, group.app)
        };
        let found = (!group.apart)
            .then(|| self.outcome.suggestions.iter().position(same))
            .flatten();
        let at = found.unwrap_or_else(|| {
            self.outcome.suggestions.push(Suggestion {
                rule: group.rule,
                level: group.level,
                action: group.action,
                nodes: Vec::new(),
                bytes: 0,
                evidence: Evidence {
                    app: group.app,
                    days_still: days,
                },
                synced: false,
            });
            self.outcome.suggestions.len() - 1
        });
        let suggestion = &mut self.outcome.suggestions[at];
        suggestion.nodes.push(node);
        suggestion.bytes = suggestion.bytes.saturating_add(bytes);
        let still = suggestion.evidence.days_still.zip(days);
        suggestion.evidence.days_still = still.map(|(a, b)| a.min(b));
        suggestion.synced |= synced;
    }

    pub(crate) fn finish(mut self) -> Outcome {
        let suggestions = &mut self.outcome.suggestions;
        // Stable: applications stay in table order.
        suggestions.sort_by_key(|s| (s.rule, s.level));
        for suggestion in suggestions {
            if suggestion.rule == RuleId::LargeFiles {
                let size = |n: NodeId| self.tree.totals(n).allocated;
                suggestion
                    .nodes
                    .sort_unstable_by_key(|&n| (Reverse(size(n)), n.0));
            } else {
                suggestion.nodes.sort_unstable_by_key(|n| n.0);
            }
        }
        self.outcome
    }
}

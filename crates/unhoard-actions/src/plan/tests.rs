use std::time::Instant;

use unhoard_core::change::{Change, OwnedLink, OwnedRecord};
use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};

use super::*;
use crate::testing::{Dice, Disk, FIRST_ID, ROOT, random_changes, set};
use crate::{Guard, Place, PlaceKind, Refusal, Warning};

const RECYCLE: Choice = Choice::Recycle;

fn zip(archive: u64) -> Choice {
    Choice::Zip { archive }
}

fn id(node: NodeId) -> u64 {
    FIRST_ID + u64::from(node.0)
}

fn folder(disk: &mut Disk, parent: NodeId) -> NodeId {
    disk.add_sized(
        id(ROOT) + u64::from(disk.nodes),
        id(parent),
        Flags::DIRECTORY,
        0,
        0,
    )
}

fn file(disk: &mut Disk, parent: NodeId, size: u64) -> NodeId {
    disk.add_sized(
        id(ROOT) + u64::from(disk.nodes),
        id(parent),
        Flags::default(),
        size,
        size,
    )
}

/// Another name of a file. Which of the names carries the sizes is up to the
/// tree.
fn name_of(disk: &mut Disk, of: NodeId, parent: NodeId, size: u64) -> NodeId {
    disk.add_sized(id(of), id(parent), Flags::default(), size, size)
}

fn plan<'t>(tree: &'t Tree, requests: &[(NodeId, Choice)]) -> Plan<'t> {
    planned(tree, &[], requests)
}

fn planned<'t>(tree: &'t Tree, places: &[Place], requests: &[(NodeId, Choice)]) -> Plan<'t> {
    let guard = Guard::new(tree, places).expect("every place is in the tree");
    let requests: Vec<Request> = requests
        .iter()
        .map(|&(node, choice)| Request { node, choice })
        .collect();
    Plan::new(&guard, &requests)
}

/// Node, space, logical and entries of each item.
fn figures(plan: &Plan<'_>) -> Vec<(NodeId, u64, u64, u64)> {
    let items = plan.items().iter();
    items
        .map(|item| (item.node, item.space, item.logical, item.entries))
        .collect()
}

fn included(node: NodeId, item: usize) -> Included {
    Included { node, item }
}

/// `outer/{a: 1, inner/{b: 2, deep/{c: 4}}}`.
struct Nest {
    tree: Tree,
    outer: NodeId,
    inner: NodeId,
    deep: NodeId,
    c: NodeId,
}

fn nest() -> Nest {
    let mut disk = Disk::new();
    let outer = folder(&mut disk, ROOT);
    file(&mut disk, outer, 1);
    let inner = folder(&mut disk, outer);
    file(&mut disk, inner, 2);
    let deep = folder(&mut disk, inner);
    let c = file(&mut disk, deep, 4);
    Nest {
        tree: disk.finish(),
        outer,
        inner,
        deep,
        c,
    }
}

#[test]
fn a_folder_takes_its_content_with_it() {
    let n = nest();
    let requests = [(n.c, RECYCLE), (n.outer, RECYCLE), (n.deep, RECYCLE)];
    let plan = plan(&n.tree, &requests);
    assert_eq!(figures(&plan), [(n.outer, 7, 7, 6)]);
    assert_eq!(plan.included(), [included(n.c, 0), included(n.deep, 0)]);
    assert_eq!(plan.space(), 7);
    assert!(plan.refused().is_empty() && plan.shared().is_empty());
}

#[test]
fn the_same_request_twice_is_one_item_with_the_larger_archive() {
    let n = nest();
    let requests = [(n.outer, zip(2)), (n.outer, zip(3)), (n.outer, zip(1))];
    let plan = plan(&n.tree, &requests);
    assert_eq!(plan.items().len(), 1);
    assert_eq!(plan.items()[0].action, Action::Zip { archive: 3 });
    assert_eq!(plan.space(), 4);
}

#[test]
fn both_actions_for_one_node_are_a_conflict_that_covers_nothing() {
    let n = nest();
    let requests = [
        (n.inner, RECYCLE),
        (n.deep, zip(0)),
        (n.inner, zip(0)),
        (n.inner, RECYCLE),
    ];
    let plan = plan(&n.tree, &requests);
    let refused = Refused {
        node: n.inner,
        reason: Reason::Conflict,
    };
    assert_eq!(plan.refused(), [refused]);
    assert_eq!(figures(&plan), [(n.deep, 4, 4, 2)]);
    assert!(plan.included().is_empty());
}

#[test]
fn a_refused_selection_is_listed_once_and_covers_nothing() {
    let n = nest();
    let places = [Place {
        node: n.outer,
        kind: PlaceKind::RootOnly,
    }];
    let requests = [
        (n.outer, RECYCLE),
        (n.c, RECYCLE),
        (n.outer, zip(0)),
        (ROOT, RECYCLE),
        (NodeId(99), RECYCLE),
    ];
    let plan = planned(&n.tree, &places, &requests);
    let refused = |node, refusal| Refused {
        node,
        reason: Reason::Guard(refusal),
    };
    assert_eq!(
        plan.refused(),
        [
            refused(n.outer, Refusal::Protected(places[0])),
            refused(ROOT, Refusal::Root),
            refused(NodeId(99), Refusal::NotInTree),
        ]
    );
    assert_eq!(figures(&plan), [(n.c, 4, 4, 1)]);
}

#[test]
fn what_is_recycled_inside_a_zip_is_taken_out_of_it_and_comes_first() {
    let n = nest();
    let requests = [(n.outer, zip(0)), (n.inner, RECYCLE), (n.deep, zip(9))];
    let plan = plan(&n.tree, &requests);
    assert_eq!(figures(&plan), [(n.inner, 6, 6, 4), (n.outer, 1, 1, 2)]);
    assert_eq!(plan.items()[1].action, Action::Zip { archive: 0 });
    assert_eq!(plan.included(), [included(n.deep, 0)]);
}

#[test]
fn a_zip_inside_a_zip_is_included_and_a_recycle_inside_both_is_not() {
    let n = nest();
    let requests = [(n.c, RECYCLE), (n.inner, zip(5)), (n.outer, zip(1))];
    let plan = plan(&n.tree, &requests);
    assert_eq!(figures(&plan), [(n.c, 4, 4, 1), (n.outer, 3, 3, 5)]);
    assert_eq!(plan.included(), [included(n.inner, 1)]);
    assert_eq!(plan.space(), 6);
}

#[test]
fn items_keep_the_order_of_the_requests_with_the_bin_first() {
    let mut disk = Disk::new();
    let files: Vec<NodeId> = (0..4).map(|_| folder(&mut disk, ROOT)).collect();
    let tree = disk.finish();
    let requests = [
        (files[3], zip(0)),
        (files[2], RECYCLE),
        (files[1], zip(0)),
        (files[0], RECYCLE),
        (files[3], zip(0)),
    ];
    let order: Vec<NodeId> = plan(&tree, &requests)
        .items()
        .iter()
        .map(|i| i.node)
        .collect();
    assert_eq!(order, [files[2], files[0], files[3], files[1]]);
}

/// `a/{x, y}` and `b/z`, three names of one file of 10.
struct Names {
    tree: Tree,
    a: NodeId,
    b: NodeId,
    x: NodeId,
}

fn names() -> Names {
    let mut disk = Disk::new();
    let a = folder(&mut disk, ROOT);
    let b = folder(&mut disk, ROOT);
    let x = file(&mut disk, a, 10);
    name_of(&mut disk, x, a, 10);
    name_of(&mut disk, x, b, 10);
    Names {
        tree: disk.finish(),
        a,
        b,
        x,
    }
}

#[test]
fn a_file_with_a_name_left_outside_frees_nothing() {
    let n = names();
    let plan = plan(&n.tree, &[(n.a, RECYCLE)]);
    // It still goes into the Bin with its whole size, once.
    assert_eq!(figures(&plan), [(n.a, 0, 10, 3)]);
    assert!(plan.shared().is_empty());
    assert_eq!(plan.space(), 0);
}

#[test]
fn a_file_with_all_names_in_one_item_counts_there() {
    let mut disk = Disk::new();
    let a = folder(&mut disk, ROOT);
    let b = folder(&mut disk, a);
    let x = file(&mut disk, b, 10);
    name_of(&mut disk, x, a, 10);
    let tree = disk.finish();
    let plan = plan(&tree, &[(a, RECYCLE), (b, RECYCLE)]);
    assert_eq!(figures(&plan), [(a, 10, 10, 4)]);
    assert!(plan.shared().is_empty());
}

#[test]
fn a_file_split_between_items_is_shared_by_them() {
    let n = names();
    let plan = plan(&n.tree, &[(n.b, RECYCLE), (n.a, RECYCLE)]);
    assert_eq!(figures(&plan), [(n.b, 0, 10, 2), (n.a, 0, 10, 3)]);
    let shared = Shared {
        allocated: 10,
        items: vec![0, 1],
    };
    assert_eq!(plan.shared(), [shared]);
    assert_eq!(plan.space(), 10);
}

#[test]
fn files_shared_by_the_same_items_are_listed_together() {
    let mut disk = Disk::new();
    let a = folder(&mut disk, ROOT);
    let b = folder(&mut disk, ROOT);
    for size in [3, 4] {
        let x = file(&mut disk, a, size);
        name_of(&mut disk, x, b, size);
    }
    let tree = disk.finish();
    let plan = plan(&tree, &[(a, RECYCLE), (b, RECYCLE)]);
    let shared = Shared {
        allocated: 7,
        items: vec![0, 1],
    };
    assert_eq!(plan.shared(), [shared]);
}

#[test]
fn the_space_is_what_is_freed_less_all_the_archives() {
    let mut disk = Disk::new();
    let small = folder(&mut disk, ROOT);
    file(&mut disk, small, 2);
    let large = file(&mut disk, ROOT, 20);
    let other = folder(&mut disk, ROOT);
    file(&mut disk, other, 8);
    let tree = disk.finish();
    for (archive, space) in [(0, 27), (10, 17), (27, 0), (100, 0)] {
        let requests = [(small, zip(archive)), (large, RECYCLE), (other, zip(3))];
        assert_eq!(plan(&tree, &requests).space(), space);
    }
}

#[test]
fn a_conflict_inside_an_item_goes_with_it() {
    let n = nest();
    for outer in [RECYCLE, zip(0)] {
        let requests = [(n.outer, outer), (n.deep, RECYCLE), (n.deep, zip(0))];
        let plan = plan(&n.tree, &requests);
        assert_eq!(figures(&plan), [(n.outer, 7, 7, 6)]);
        assert_eq!(plan.included(), [included(n.deep, 0)]);
        assert!(plan.refused().is_empty());
    }
}

#[test]
fn what_is_below_a_conflict_follows_what_is_above_it() {
    let n = nest();
    let requests = [
        (n.outer, zip(0)),
        (n.inner, RECYCLE),
        (n.inner, zip(0)),
        (n.deep, RECYCLE),
    ];
    let plan = plan(&n.tree, &requests);
    assert_eq!(figures(&plan), [(n.deep, 4, 4, 2), (n.outer, 3, 3, 4)]);
    assert_eq!(plan.included(), [included(n.inner, 1)]);
}

fn cannot(node: NodeId, why: NoZip) -> Refused {
    Refused {
        node,
        reason: Reason::CannotZip(why),
    }
}

/// `holder/sub/odd`, where `odd` is what a zip cannot keep.
struct Barred {
    tree: Tree,
    holder: NodeId,
    sub: NodeId,
    odd: NodeId,
}

fn barred(flags: Flags, several: bool) -> Barred {
    let mut disk = Disk::new();
    let holder = folder(&mut disk, ROOT);
    let sub = folder(&mut disk, holder);
    let odd = disk.add_sized(500, id(sub), flags, 1, 1);
    if several {
        disk.add_sized(500, id(ROOT), flags, 1, 1);
    }
    Barred {
        tree: disk.finish(),
        holder,
        sub,
        odd,
    }
}

#[test]
fn a_folder_with_what_a_zip_cannot_keep_is_not_zipped() {
    let link = Flags::LINK;
    let dir_link = Flags::DIRECTORY | Flags::LINK;
    let none = Flags::default();
    for (flags, several, why) in [
        (link, false, NoZip::Link),
        (dir_link, false, NoZip::Link),
        (none, true, NoZip::SeveralNames),
        (Flags::CLOUD, false, NoZip::Cloud),
        (link | Flags::CLOUD, true, NoZip::Link),
        (Flags::CLOUD, true, NoZip::SeveralNames),
    ] {
        let b = barred(flags, several);
        let plan = plan(&b.tree, &[(b.holder, zip(0))]);
        assert_eq!(plan.refused(), [cannot(b.holder, why)], "{flags:?}");
        assert!(plan.items().is_empty() && plan.included().is_empty());
    }
}

#[test]
fn only_a_folder_can_be_zipped() {
    for flags in [Flags::default(), Flags::LINK, Flags::CLOUD] {
        let b = barred(flags, false);
        let plan = plan(&b.tree, &[(b.odd, zip(0))]);
        assert_eq!(plan.refused(), [cannot(b.odd, NoZip::NotAFolder)]);
    }
    let b = barred(Flags::DIRECTORY | Flags::LINK, false);
    let plan = plan(&b.tree, &[(b.odd, zip(0))]);
    assert_eq!(plan.refused(), [cannot(b.odd, NoZip::Link)]);
}

#[test]
fn what_goes_to_the_bin_first_does_not_bar_the_zip() {
    let b = barred(Flags::CLOUD, true);
    for taken in [b.odd, b.sub] {
        let plan = plan(&b.tree, &[(b.holder, zip(0)), (taken, RECYCLE)]);
        assert!(plan.refused().is_empty());
        assert_eq!(plan.items().len(), 2);
    }
}

#[test]
fn a_zip_refused_covers_nothing() {
    let mut disk = Disk::new();
    let outer = folder(&mut disk, ROOT);
    disk.add_sized(500, id(outer), Flags::LINK, 1, 1);
    let good = folder(&mut disk, outer);
    let x = file(&mut disk, good, 2);
    let y = file(&mut disk, outer, 4);
    let tree = disk.finish();
    let requests = [(x, zip(0)), (good, zip(0)), (y, RECYCLE), (outer, zip(0))];
    let plan = plan(&tree, &requests);
    assert_eq!(plan.refused(), [cannot(outer, NoZip::Link)]);
    assert_eq!(figures(&plan), [(y, 4, 4, 1), (good, 2, 2, 2)]);
    assert_eq!(plan.included(), [included(x, 1)]);
}

#[test]
fn what_an_included_zip_holds_bars_the_outer_one() {
    let b = barred(Flags::LINK, false);
    let requests = [(b.holder, zip(0)), (b.sub, zip(0))];
    let plan = plan(&b.tree, &requests);
    assert_eq!(
        plan.refused(),
        [cannot(b.holder, NoZip::Link), cannot(b.sub, NoZip::Link)]
    );
}

#[test]
fn refusals_keep_the_order_of_the_requests() {
    let b = barred(Flags::LINK, false);
    let requests = [(b.holder, zip(0)), (ROOT, RECYCLE)];
    let root = Refused {
        node: ROOT,
        reason: Reason::Guard(Refusal::Root),
    };
    assert_eq!(
        plan(&b.tree, &requests).refused(),
        [cannot(b.holder, NoZip::Link), root]
    );
}

#[test]
fn a_zip_waits_for_what_is_taken_out_of_it() {
    let mut disk = Disk::new();
    let outer = folder(&mut disk, ROOT);
    let inner = folder(&mut disk, outer);
    let deep = folder(&mut disk, inner);
    let x = file(&mut disk, deep, 1);
    let y = file(&mut disk, outer, 1);
    let other = folder(&mut disk, ROOT);
    let tree = disk.finish();
    let requests = [
        (outer, zip(0)),
        (deep, RECYCLE),
        (x, RECYCLE),
        (other, zip(0)),
        (inner, zip(0)),
        (y, RECYCLE),
    ];
    let plan = plan(&tree, &requests);
    let after: Vec<&[usize]> = plan.items().iter().map(|i| &i.after[..]).collect();
    let none: &[usize] = &[];
    assert_eq!(after, [none, none, &[0, 1], none]);
}

#[test]
fn a_changed_tree_is_planned_as_it_is_now() {
    let mut disk = Disk::new();
    let a = folder(&mut disk, ROOT);
    let b = folder(&mut disk, ROOT);
    let gone = file(&mut disk, a, 5);
    let x = file(&mut disk, a, 10);
    name_of(&mut disk, x, b, 10);
    let mut tree = disk.finish();
    // The name that carried the sizes goes, the one in `b` stays.
    let main = tree.nodes_of(id(x));
    let main = main
        .into_iter()
        .find(|&n| !tree.flags(n).contains(Flags::EXTRA_NAME));
    let in_a = main == Some(x);
    let (from, to) = if in_a { (a, b) } else { (b, a) };
    tree.apply(&[
        Change::Remove { file_id: id(gone) },
        Change::Set(OwnedRecord {
            file_id: id(x),
            links: vec![OwnedLink {
                parent_id: id(to),
                name: b"left".to_vec(),
            }],
            logical: 10,
            allocated: 10,
            modified: 0,
            flags: Flags::default(),
        }),
    ]);
    let left = tree.nodes_of(id(x))[0];
    let kept = plan(&tree, &[(to, RECYCLE), (from, RECYCLE)]);
    assert_eq!(figures(&kept), [(to, 10, 10, 2), (from, 0, 0, 1)]);
    assert!(kept.shared().is_empty());

    // Ids of removed nodes name nothing until they are used again.
    let free: Vec<NodeId> = (0..tree.id_limit() as u32)
        .map(NodeId)
        .filter(|&n| !tree.contains(n))
        .collect();
    assert!(!free.is_empty());
    let asked: Vec<_> = free.iter().map(|&n| (n, RECYCLE)).collect();
    let none = plan(&tree, &asked);
    assert!(none.items().is_empty());
    assert_eq!(none.refused().len(), free.len());

    tree.apply(&[set(900, from, Flags::DIRECTORY)]);
    let new = tree.nodes_of(id(NodeId(900)))[0];
    assert!(free.contains(&new));
    let changed = plan(&tree, &[(new, zip(0)), (left, RECYCLE)]);
    assert!(changed.refused().is_empty());
    assert_eq!(changed.items().len(), 2);
}

#[test]
fn one_name_alone_among_several_is_still_a_file_in_the_bin() {
    let n = names();
    let plan = plan(&n.tree, &[(n.x, RECYCLE)]);
    assert_eq!(figures(&plan), [(n.x, 0, 10, 1)]);
}

#[test]
fn a_link_counts_for_itself() {
    let mut disk = Disk::new();
    let target = folder(&mut disk, ROOT);
    file(&mut disk, target, 100);
    let holder = folder(&mut disk, ROOT);
    let link_flags = Flags::DIRECTORY | Flags::LINK;
    let link = disk.add_sized(500, id(holder), link_flags, 3, 5);
    let tree = disk.finish();
    assert_eq!(figures(&plan(&tree, &[(link, RECYCLE)])), [(link, 5, 3, 1)]);
    assert_eq!(
        figures(&plan(&tree, &[(holder, RECYCLE)])),
        [(holder, 5, 3, 2)]
    );
}

#[test]
fn a_folder_counts_its_own_sizes_too() {
    let mut disk = Disk::new();
    let a = disk.add_sized(500, id(ROOT), Flags::DIRECTORY, 1, 2);
    disk.add_sized(501, 500, Flags::default(), 10, 20);
    let tree = disk.finish();
    assert_eq!(figures(&plan(&tree, &[(a, RECYCLE)])), [(a, 22, 11, 2)]);
}

#[test]
fn an_item_carries_the_warnings_of_the_guard_and_of_its_content() {
    let mut disk = Disk::new();
    let holder = folder(&mut disk, ROOT);
    let synced = folder(&mut disk, holder);
    disk.add_sized(500, id(synced), Flags::CLOUD, 1, 0);
    disk.add_sized(501, id(synced), Flags::CLOUD, 1, 0);
    let plain = file(&mut disk, ROOT, 1);
    let tree = disk.finish();
    let places = [Place {
        node: synced,
        kind: PlaceKind::Synced,
    }];
    let requests = [(holder, RECYCLE), (plain, RECYCLE)];
    let plan = planned(&tree, &places, &requests);
    assert_eq!(
        plan.items()[0].warnings,
        [
            ItemWarning::Guard(Warning::HoldsSynced(synced)),
            ItemWarning::CloudPlaceholder,
        ]
    );
    assert!(plan.items()[1].warnings.is_empty());
}

#[test]
fn a_placeholder_recycled_out_of_a_zip_warns_only_where_it_goes() {
    let mut disk = Disk::new();
    let a = folder(&mut disk, ROOT);
    let cloud = disk.add_sized(500, id(a), Flags::CLOUD, 1, 0);
    let tree = disk.finish();
    let plan = plan(&tree, &[(a, zip(0)), (cloud, RECYCLE)]);
    assert_eq!(plan.items()[0].warnings, [ItemWarning::CloudPlaceholder]);
    assert!(plan.items()[1].warnings.is_empty());
}

#[test]
fn sums_stop_at_the_limit() {
    let mut disk = Disk::new();
    let a = folder(&mut disk, ROOT);
    file(&mut disk, a, u64::MAX);
    file(&mut disk, a, u64::MAX);
    let b = file(&mut disk, ROOT, u64::MAX);
    let tree = disk.finish();
    let plan = plan(&tree, &[(a, RECYCLE), (b, RECYCLE)]);
    assert_eq!(figures(&plan)[0], (a, u64::MAX, u64::MAX, 3));
    assert_eq!(plan.space(), u64::MAX);
}

#[test]
fn nothing_asked_is_an_empty_plan() {
    let n = nest();
    let plan = plan(&n.tree, &[]);
    assert!(plan.items().is_empty() && plan.included().is_empty());
    assert_eq!(plan.space(), 0);
}

/// What [`Plan`] should hold, worked out the slow and plain way.
struct Naive<'a> {
    tree: &'a Tree,
    guard: Guard<'a>,
    requests: &'a [Request],
}

impl Naive<'_> {
    fn all(&self) -> impl Iterator<Item = NodeId> + '_ {
        let ids = (0..self.tree.id_limit() as u32).map(NodeId);
        ids.filter(|&node| self.tree.contains(node))
    }

    /// `None` if the node was not asked for, or the guard keeps it. The inner
    /// `None` is a conflict.
    fn choice(&self, node: NodeId) -> Option<Option<Action>> {
        if matches!(self.guard.verdict(node), Verdict::Refused(_)) {
            return None;
        }
        let asked = self.requests.iter().filter(|r| r.node == node);
        let actions: Vec<Action> = asked
            .map(|r| match r.choice {
                Choice::Recycle => Action::Recycle,
                Choice::Zip { archive } => Action::Zip { archive },
            })
            .collect();
        let recycled = actions.contains(&Action::Recycle);
        if recycled && actions.iter().any(|&a| a != Action::Recycle) {
            return Some(None);
        }
        let largest = actions.into_iter().max_by_key(|action| match action {
            Action::Recycle => 0,
            Action::Zip { archive } => *archive,
        });
        largest.map(Some)
    }

    fn path(&self, node: NodeId) -> Vec<NodeId> {
        let mut down = vec![node];
        while let Some(parent) = self.tree.parent(down[down.len() - 1]) {
            down.push(parent);
        }
        down.reverse();
        down
    }

    /// Why a zip of this node cannot be made.
    fn barred(&self, node: NodeId) -> Option<NoZip> {
        if !self.tree.flags(node).contains(Flags::DIRECTORY) {
            return Some(NoZip::NotAFolder);
        }
        let held: Vec<NodeId> = self
            .all()
            .filter(|&n| {
                let path = self.path(n);
                let Some(at) = path.iter().position(|&p| p == node) else {
                    return false;
                };
                let mut below = path[at + 1..].iter();
                !below.any(|&p| self.choice(p) == Some(Some(Action::Recycle)))
            })
            .collect();
        let flagged = |flag| held.iter().any(|&n| self.tree.flags(n).contains(flag));
        let several = held
            .iter()
            .any(|&n| self.tree.nodes_of(self.tree.file_id(n)).len() > 1);
        if flagged(Flags::LINK) {
            Some(NoZip::Link)
        } else if several {
            Some(NoZip::SeveralNames)
        } else {
            flagged(Flags::CLOUD).then_some(NoZip::Cloud)
        }
    }

    /// The selected node whose item takes this one away.
    fn governor(&self, node: NodeId) -> Option<NodeId> {
        let mut governor = None;
        for at in self.path(node) {
            let taken = match self.choice(at) {
                Some(Some(Action::Recycle)) => {
                    governor.is_none_or(|g| self.choice(g) != Some(Some(Action::Recycle)))
                }
                Some(Some(Action::Zip { .. })) => governor.is_none() && self.barred(at).is_none(),
                _ => false,
            };
            if taken {
                governor = Some(at);
            }
        }
        governor
    }

    fn refusal(&self, node: NodeId) -> Option<Reason> {
        if let Verdict::Refused(refusal) = self.guard.verdict(node) {
            return Some(Reason::Guard(refusal));
        }
        if self.governor(node).is_some() {
            return None;
        }
        match self.choice(node)? {
            None => Some(Reason::Conflict),
            Some(_) => Some(Reason::CannotZip(self.barred(node)?)),
        }
    }

    /// The requested nodes, each once.
    fn asked(&self) -> Vec<NodeId> {
        let mut asked: Vec<NodeId> = Vec::new();
        for request in self.requests {
            if !asked.contains(&request.node) {
                asked.push(request.node);
            }
        }
        asked
    }

    fn check(&self, plan: &Plan<'_>) {
        let tree = self.tree;
        let asked = self.asked();
        let refused: Vec<Refused> = asked
            .iter()
            .filter_map(|&node| {
                let reason = self.refusal(node)?;
                Some(Refused { node, reason })
            })
            .collect();
        assert_eq!(plan.refused(), refused);

        let selected = asked.iter().copied().filter(|&n| self.refusal(n).is_none());
        let (items, inside): (Vec<NodeId>, Vec<NodeId>) =
            selected.partition(|&n| self.governor(n) == Some(n));
        let (mut ordered, zips): (Vec<NodeId>, Vec<NodeId>) = items
            .into_iter()
            .partition(|&n| self.choice(n) == Some(Some(Action::Recycle)));
        ordered.extend(zips);
        let index = |node| ordered.iter().position(|&n| n == node).unwrap();
        let inside: Vec<Included> = inside
            .iter()
            .map(|&n| included(n, index(self.governor(n).unwrap())))
            .collect();
        assert_eq!(plan.included(), inside);

        let mut expected: Vec<Item> = ordered
            .iter()
            .map(|&node| Item {
                node,
                action: self.choice(node).unwrap().unwrap(),
                space: 0,
                logical: 0,
                entries: 0,
                warnings: match self.guard.verdict(node) {
                    Verdict::Warned(warning) => vec![ItemWarning::Guard(warning)],
                    _ => Vec::new(),
                },
                after: Vec::new(),
            })
            .collect();
        for (taken, &node) in ordered.iter().enumerate() {
            let above = tree.parent(node).and_then(|parent| self.governor(parent));
            if let Some(above) = above.map(index)
                && matches!(expected[above].action, Action::Zip { .. })
            {
                expected[above].after.push(taken);
            }
        }
        let mut shared: Vec<Shared> = Vec::new();
        let mut seen: Vec<u64> = Vec::new();
        for node in self.all() {
            if let Some(governor) = self.governor(node) {
                let item = &mut expected[index(governor)];
                item.entries += 1;
                if tree.flags(node).contains(Flags::CLOUD)
                    && !item.warnings.contains(&ItemWarning::CloudPlaceholder)
                {
                    item.warnings.push(ItemWarning::CloudPlaceholder);
                }
            }
            let file_id = tree.file_id(node);
            if seen.contains(&file_id) {
                continue;
            }
            seen.push(file_id);
            let names: Vec<NodeId> = self.all().filter(|&n| tree.file_id(n) == file_id).collect();
            let logical: u64 = names.iter().map(|&n| tree.own(n).logical).sum();
            let allocated: u64 = names.iter().map(|&n| tree.own(n).allocated).sum();
            let mut owners: Vec<usize> = names
                .iter()
                .filter_map(|&n| Some(index(self.governor(n)?)))
                .collect();
            let all_taken = owners.len() == names.len();
            owners.sort_unstable();
            owners.dedup();
            for &owner in &owners {
                expected[owner].logical += logical;
            }
            match owners[..] {
                [owner] if all_taken => expected[owner].space += allocated,
                [_, _, ..] if all_taken => match shared.iter_mut().find(|s| s.items == owners) {
                    Some(group) => group.allocated += allocated,
                    None => shared.push(Shared {
                        allocated,
                        items: owners,
                    }),
                },
                _ => {}
            }
        }
        assert_eq!(plan.items(), expected);
        let mut found = plan.shared().to_vec();
        found.sort_by(|a, b| a.items.cmp(&b.items));
        shared.sort_by(|a, b| a.items.cmp(&b.items));
        assert_eq!(found, shared);

        let gross: u64 = expected.iter().map(|item| item.space).sum::<u64>()
            + shared.iter().map(|group| group.allocated).sum::<u64>();
        let archives: u64 = expected
            .iter()
            .map(|item| match item.action {
                Action::Zip { archive } => archive,
                Action::Recycle => 0,
            })
            .sum();
        assert_eq!(plan.space(), gross.saturating_sub(archives));
    }
}

fn random_tree(dice: &mut Dice) -> Tree {
    let mut disk = Disk::new();
    let mut folders = vec![ROOT];
    let mut files: Vec<(NodeId, u64)> = Vec::new();
    for _ in 0..2 + dice.below(24) {
        let parent = folders[dice.below(folders.len() as u32) as usize];
        let file_id = id(NodeId(disk.nodes));
        let size = u64::from(dice.below(50));
        let cloud = if dice.below(10) == 0 {
            Flags::CLOUD
        } else {
            Flags::default()
        };
        match dice.below(10) {
            0 => {
                disk.lost_file();
            }
            1 => {
                disk.add_sized(file_id, id(parent), Flags::LINK, size, size + 1);
            }
            2..=3 if !files.is_empty() => {
                let (of, size) = files[dice.below(files.len() as u32) as usize];
                name_of(&mut disk, of, parent, size);
            }
            4 if folders.len() > 1 && dice.below(3) == 0 => {
                disk.twin(folders[1], parent);
            }
            2..=6 => {
                let node = disk.add_sized(file_id, id(parent), cloud, size, size + 1);
                files.push((node, size));
            }
            _ => {
                let flags = Flags::DIRECTORY | cloud;
                folders.push(disk.add_sized(file_id, id(parent), flags, 0, size));
            }
        }
    }
    let mut tree = disk.finish();
    for _ in 0..dice.below(3) {
        random_changes(dice, &mut tree);
    }
    tree
}

#[test]
fn random_selections_agree_with_the_plain_reference() {
    let kinds = [
        PlaceKind::Locked,
        PlaceKind::RootOnly,
        PlaceKind::Synced,
        PlaceKind::Free,
    ];
    let mut dice = Dice(1);
    let (mut items, mut inside, mut groups, mut waits) = (0, 0, 0, 0);
    let mut unzippable = [0; 4];
    for round in 0..4000 {
        let tree = random_tree(&mut dice);
        let nodes = tree.id_limit() as u32;
        let mut places: Vec<Place> = (0..dice.below(3))
            .map(|_| Place {
                node: NodeId(dice.below(nodes)),
                kind: kinds[dice.below(4) as usize],
            })
            .collect();
        places.retain(|p| tree.contains(p.node) && !tree.is_unplaced(p.node));
        let requests: Vec<Request> = (0..dice.below(14))
            .map(|_| Request {
                node: NodeId(dice.below(nodes + 1)),
                choice: match dice.below(3) {
                    0 => zip(u64::from(dice.below(60))),
                    _ => RECYCLE,
                },
            })
            .collect();
        let guard = Guard::new(&tree, &places).unwrap();
        let plan = Plan::new(&guard, &requests);
        println!("round {round}: {places:?} {requests:?}");
        let naive = Naive {
            tree: &tree,
            guard,
            requests: &requests,
        };
        naive.check(&plan);
        items += plan.items().len();
        inside += plan.included().len();
        groups += plan.shared().len();
        waits += plan.items().iter().filter(|i| !i.after.is_empty()).count();
        for refused in plan.refused() {
            if let Reason::CannotZip(why) = refused.reason {
                unzippable[why as usize] += 1;
            }
        }
    }
    // The cases of interest do come up.
    assert!(
        items > 4000 && inside > 500 && groups > 50 && waits > 50,
        "{items} {inside} {groups} {waits}"
    );
    assert!(unzippable.iter().all(|&n| n > 20), "{unzippable:?}");
}

const MILLION: u32 = 1_000_000;

fn timed<'t>(tree: &'t Tree, requests: &[Request]) -> Plan<'t> {
    let guard = Guard::new(tree, &[]).unwrap();
    let start = Instant::now();
    let plan = Plan::new(&guard, requests);
    plan.space();
    assert!(start.elapsed().as_secs() < 30, "{:?}", start.elapsed());
    plan
}

fn alternating(first: u32, count: u32) -> Vec<Request> {
    (first..first + count)
        .map(|n| Request {
            node: NodeId(n),
            choice: if n % 2 == 0 { RECYCLE } else { zip(1) },
        })
        .collect()
}

#[test]
fn a_million_selected_folders_one_inside_the_other_take_linear_time() {
    let mut disk = Disk::new();
    let mut parent = ROOT;
    for _ in 0..MILLION {
        parent = disk.dir(parent);
    }
    let tree = disk.finish();
    let plan = timed(&tree, &alternating(1, MILLION));
    // A zip on top, the recycle inside it, and everything else in that one.
    assert_eq!(plan.items().len(), 2);
    assert_eq!(plan.included().len() as u32, MILLION - 2);
    assert_eq!(plan.space(), u64::from(MILLION) - 1);
}

#[test]
fn a_million_selected_files_in_one_folder_take_linear_time() {
    let mut disk = Disk::new();
    let folder = disk.dir(ROOT);
    let first = disk.nodes;
    for _ in 0..MILLION {
        disk.file(folder);
    }
    let tree = disk.finish();
    let plan = timed(&tree, &alternating(first, MILLION));
    // A zip of a file is refused.
    assert_eq!(plan.items().len() as u32, MILLION / 2);
    assert_eq!(plan.refused().len() as u32, MILLION / 2);
}

#[test]
fn a_million_zips_barred_from_the_bottom_take_linear_time() {
    let mut disk = Disk::new();
    let mut parent = ROOT;
    for _ in 0..MILLION {
        parent = disk.dir(parent);
    }
    disk.add(id(parent), Flags::LINK);
    let tree = disk.finish();
    let requests: Vec<Request> = (1..=MILLION)
        .map(|n| Request {
            node: NodeId(n),
            choice: zip(1),
        })
        .collect();
    let plan = timed(&tree, &requests);
    assert_eq!(plan.refused().len() as u32, MILLION);
}

#[test]
fn a_file_with_a_million_names_takes_linear_time() {
    let mut disk = Disk::new();
    let folder = disk.dir(ROOT);
    let first = disk.nodes;
    let file = disk.file(folder);
    for _ in 1..MILLION {
        disk.add_as(id(file), id(folder), Flags::default());
    }
    let tree = disk.finish();
    let requests: Vec<Request> = (first..first + MILLION)
        .map(|n| Request {
            node: NodeId(n),
            choice: RECYCLE,
        })
        .collect();
    let plan = timed(&tree, &requests);
    assert_eq!(plan.items().len() as u32, MILLION);
    assert_eq!(plan.shared().len(), 1);
    assert_eq!(plan.shared()[0].items.len() as u32, MILLION);
}

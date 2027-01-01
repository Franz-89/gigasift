use std::io;

use gigasift_core::record::Flags;
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};

use super::*;
use crate::run::Ticket;
use crate::testing::sim::{Op, Sim};

/// The actions and endings as written down, and what to fail.
#[derive(Default)]
struct Lines {
    written: Vec<String>,
    refuses: bool,
}

impl Ledger for Lines {
    fn intend(&mut self, intent: &Intent<'_>) -> io::Result<Ticket> {
        if self.refuses {
            return Err(io::Error::other("full"));
        }
        let path = String::from_utf8_lossy(&intent.path.join(&b'/')).into_owned();
        let Intent { action, size, .. } = intent;
        self.written.push(format!("{action:?} {path} {size}"));
        Ok(Ticket(0))
    }

    fn settle(&mut self, _: Ticket, ending: &Ending) -> io::Result<()> {
        self.written.push(format!("{ending:?}"));
        Ok(())
    }
}

fn node(tree: &Tree, path: &str) -> NodeId {
    path.split('/').fold(tree.root(), |at, name| {
        let mut children = tree.children(at);
        let found = children.find(|&child| tree.name(child) == name.as_bytes());
        found.expect("nothing at the path")
    })
}

fn sim() -> Sim<'static> {
    Sim::new(|disk| {
        disk.dir("apps");
        disk.dir("apps/one");
        disk.file("apps/one/large", 100_000);
        disk.file("apps/one/other", 50_000);
        disk.file("apps/one/small", 4096);
        disk.file("apps/one/net.SYS", 90_000);
        disk.file("apps/one/solid", 80_000);
        disk.get("apps/one/solid").solid = true;
        disk.file("apps/one/away", 70_000);
        disk.get("apps/one/away").cloud = true;
    })
}

fn plan<'t>(tree: &'t Tree, way: Way, paths: &[&str]) -> InPlacePlan<'t> {
    let chosen: Vec<_> = paths.iter().map(|path| node(tree, path)).collect();
    InPlacePlan::new(tree, &[], way, &chosen).unwrap()
}

fn run(plan: &InPlacePlan<'_>, sim: &Sim<'_>) -> InPlaceOutcome {
    run_in_place(plan, sim, &mut Lines::default(), &Progress::default())
}

#[test]
fn a_folder_inside_programs_can_be_compressed() {
    let sim = sim();
    let tree = sim.scan();
    let (apps, one) = (node(&tree, "apps"), node(&tree, "apps/one"));
    let place = |node, kind| Place { node, kind };
    let places = [
        place(apps, PlaceKind::RootOnly),
        place(one, PlaceKind::Program),
    ];
    let plan = InPlacePlan::new(&tree, &places, Way::Compress, &[apps, one, tree.root()]).unwrap();
    assert_eq!(plan.items().len(), 1);
    assert_eq!(plan.items()[0].node, one);
    let own = Refusal::Protected(places[0]);
    let refused = [
        (apps, Unfit::Guard(own)),
        (tree.root(), Unfit::Guard(Refusal::Root)),
    ];
    assert_eq!(plan.refused(), refused);
}

#[test]
fn protected_and_synced_places_are_left() {
    let sim = sim();
    let tree = sim.scan();
    let (apps, one) = (node(&tree, "apps"), node(&tree, "apps/one"));
    for kind in [
        PlaceKind::Locked,
        PlaceKind::OtherProfile,
        PlaceKind::OwnData,
        PlaceKind::Synced,
    ] {
        let place = Place { node: one, kind };
        let large = node(&tree, "apps/one/large");
        for chosen in [apps, one, large] {
            let plan = InPlacePlan::new(&tree, &[place], Way::Compress, &[chosen]).unwrap();
            assert!(plan.items().is_empty(), "{kind:?}");
            assert_eq!(plan.refused().len(), 1);
        }
    }
}

#[test]
fn what_is_not_worth_it_is_counted_and_left() {
    let sim = sim();
    let tree = sim.scan();
    let plan = plan(&tree, Way::Compress, &["apps/one", "apps/one/large"]);
    let [item] = plan.items() else {
        panic!("one inside the other is one item");
    };
    assert_eq!((item.files.len(), item.logical), (3, 230_000));
    let left = [(Left::Small, 1), (Left::Cloud, 1), (Left::Driver, 1)];
    assert_eq!(item.left, LeftFiles::from(left));
}

#[test]
fn a_folder_is_compressed_and_brought_back() {
    let sim = sim();
    let tree = sim.scan();
    let mut lines = Lines::default();
    let progress = Progress::default();
    let compress = plan(&tree, Way::Compress, &["apps/one"]);
    let outcome = run_in_place(&compress, &sim, &mut lines, &progress);
    assert!(outcome.stopped.is_none());
    let done = &outcome.results[0];
    assert_eq!((done.before, done.after), (230_000, 155_000));
    assert_eq!((done.files, done.not_reached), (2, 0));
    assert_eq!(done.left[&Left::NotSmaller], 1);
    assert_eq!((progress.items(), progress.bytes_done()), (3, 230_000));
    assert_eq!(
        lines.written,
        [
            "Compress root/apps/one 230000",
            "Resized { before: 230000, after: 155000 }"
        ]
    );

    let again = sim.scan();
    let compress = plan(&again, Way::Compress, &["apps/one"]);
    assert_eq!(run(&compress, &sim).results[0].left[&Left::Already], 2);

    let back = plan(&again, Way::Decompress, &["apps/one"]);
    assert_eq!(back.items()[0].files.len(), 2);
    assert_eq!(back.growth(), 75_000);
    let done = &run(&back, &sim).results[0];
    assert_eq!((done.before, done.after, done.files), (75_000, 150_000, 2));
    assert!(done.left.is_empty());
}

#[test]
fn a_file_with_two_names_counts_once() {
    let sim = sim();
    sim.change(|disk| {
        disk.dir("else");
        disk.name("apps/one/large", "apps/one/large too");
        disk.name("apps/one/other", "else/other");
        disk.dir("apps/two");
        disk.name("apps/one/large", "apps/two/large");
    });
    let tree = sim.scan();
    for paths in [["apps/one", "apps/two"], ["apps/two", "apps/one"]] {
        let plan = plan(&tree, Way::Compress, &paths);
        let logical: u64 = plan.items().iter().map(|item| item.logical).sum();
        let allocated: u64 = plan.items().iter().map(|item| item.allocated).sum();
        assert_eq!((logical, allocated), (230_000, 230_000));
    }
    let outcome = run(&plan(&tree, Way::Compress, &["else"]), &sim);
    assert_eq!(outcome.results[0].after, 25_000);
}

#[test]
fn what_changed_or_is_open_is_left_and_the_rest_goes_on() {
    let sim = Sim::new(|disk| {
        disk.dir("all");
        for name in ["edited", "gone", "open", "kept", "swapped"] {
            disk.file(&format!("all/{name}"), 10_000);
        }
    });
    let tree = sim.scan();
    sim.change(|disk| {
        disk.get("all/edited").modified = 9;
        disk.remove("all/gone");
        disk.get("all/open").in_use = true;
        disk.file("all/swapped", 10_000);
    });
    let done = &run(&plan(&tree, Way::Compress, &["all"]), &sim).results[0];
    assert_eq!((done.files, done.not_reached), (1, 0));
    let left = [(Left::Changed, 2), (Left::Missing, 1), (Left::InUse, 1)];
    assert_eq!(done.left, LeftFiles::from(left));
    assert_eq!((done.before, done.after), (20_000, 15_000));
}

#[test]
fn cancelling_keeps_what_was_done() {
    let sim = Sim::new(|disk| {
        for folder in ["a", "b"] {
            disk.dir(folder);
            disk.file(&format!("{folder}/1"), 10_000);
            disk.file(&format!("{folder}/2"), 10_000);
        }
    });
    let tree = sim.scan();
    let progress = std::rc::Rc::new(Progress::default());
    let cancels = progress.clone();
    sim.at(Op::State, 0, move |_| cancels.cancel());
    let plan = plan(&tree, Way::Compress, &["a", "b"]);
    let mut lines = Lines::default();
    let outcome = run_in_place(&plan, &sim, &mut lines, &progress);
    assert!(matches!(outcome.stopped, Some(InPlaceStop::Cancelled)));
    let [a, b] = &outcome.results[..] else {
        panic!("a result for each item");
    };
    assert_eq!((a.files, a.not_reached, a.after), (1, 1, 5000));
    assert_eq!((b.files, b.not_reached), (0, 2));
    assert_eq!(lines.written.len(), 2);
}

#[test]
fn undoing_stops_before_the_disk_is_full() {
    let sim = Sim::new(|disk| {
        disk.dir("all");
        for name in ["1", "2", "3"] {
            disk.file(&format!("all/{name}"), 10_000);
            disk.get(&format!("all/{name}")).stored = Some(4000);
        }
        disk.free = ROOM_TO_LEAVE + 13_000;
    });
    let tree = sim.scan();
    let plan = plan(&tree, Way::Decompress, &["all"]);
    let outcome = run(&plan, &sim);
    assert!(matches!(outcome.stopped, Some(InPlaceStop::NoRoom)));
    let done = &outcome.results[0];
    assert_eq!((done.files, done.not_reached), (2, 1));
    assert!(sim.disk.borrow().free >= ROOM_TO_LEAVE);
}

#[test]
fn without_a_log_nothing_is_touched() {
    let sim = sim();
    let tree = sim.scan();
    let mut lines = Lines {
        refuses: true,
        ..Lines::default()
    };
    let plan = plan(&tree, Way::Compress, &["apps/one"]);
    let outcome = run_in_place(&plan, &sim, &mut lines, &Progress::default());
    assert!(matches!(
        outcome.stopped,
        Some(InPlaceStop::Ledger {
            unrecorded: false,
            ..
        })
    ));
    assert!(sim.log.borrow().is_empty());
}

#[test]
fn links_are_not_followed_or_chosen() {
    let sim = Sim::new(|disk| {
        disk.dir("all");
        disk.link("all/link");
        disk.file("all/file", 10_000);
    });
    let tree = sim.scan();
    let plan = plan(&tree, Way::Compress, &["all", "all/link"]);
    assert_eq!(plan.items()[0].files.len(), 1);
    assert_eq!(plan.refused(), [(node(&tree, "all/link"), Unfit::Link)]);
    assert!(tree.flags(node(&tree, "all/link")).contains(Flags::LINK));
}

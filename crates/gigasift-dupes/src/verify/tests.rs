use std::sync::Arc;

use gigasift_core::record::Flags;

use super::*;
use crate::testing::{Disk, Faults, Fixture, Meanwhile, TOP};
use crate::{Kind, Options, find};

const BIG: &[u8] = &[7; 3000];
const SMALL: &[u8] = b"small";

struct Copy {
    dir: NodeId,
    big: NodeId,
    sub: NodeId,
    small: NodeId,
    empty: NodeId,
}

/// Three folders with the same content, and two equal loose files.
struct World {
    tree: Tree,
    disk: Disk,
    copies: [Copy; 3],
    loose: [NodeId; 2],
    folders: Group,
    files: Group,
}

fn world() -> World {
    let mut fixture = Fixture::new();
    let disk = Disk::default();
    let add = |fixture: &mut Fixture, parent, name: &str, content: Option<&[u8]>| {
        let file_id = fixture.next_file_id();
        let flags = match content {
            Some(_) => Flags::default(),
            None => Flags::DIRECTORY,
        };
        let size = content.map_or(0, <[u8]>::len) as u64;
        let node = fixture.entry(parent, file_id, name.as_bytes(), size, 0, flags);
        if let Some(content) = content {
            disk.put(node, content.to_vec());
        }
        node
    };
    let copies = ["a", "b", "c"].map(|name| {
        let dir = add(&mut fixture, TOP, name, None);
        let sub = add(&mut fixture, dir, "sub", None);
        Copy {
            dir,
            sub,
            big: add(&mut fixture, dir, "big", Some(BIG)),
            small: add(&mut fixture, sub, "small", Some(SMALL)),
            empty: add(&mut fixture, sub, "empty", Some(b"")),
        }
    });
    let loose = ["x", "y"].map(|name| add(&mut fixture, TOP, name, Some(b"loose file")));
    let tree = fixture.finish();
    disk.mirror(&tree);
    let options = Options {
        min_size: 6,
        ..Options::default()
    };
    let report = find(&tree, &disk, &options, &[], &Progress::default()).unwrap();
    let group = |kind, first| {
        let found = report.groups.iter();
        let mut found = found.filter(|g| g.kind == kind && g.members.contains(&first));
        found.next().expect("the group").clone()
    };
    let folders = group(Kind::Folders, copies[0].dir);
    let files = group(Kind::Files, loose[0]);
    World {
        folders,
        files,
        tree,
        disk,
        copies,
        loose,
    }
}

impl World {
    fn check(
        &self,
        group: &Group,
        keep: NodeId,
        doomed: &[NodeId],
    ) -> Result<Vec<Checked>, VerifyError> {
        let progress = Progress::default();
        verify(&self.tree, &self.disk, group, keep, doomed, &progress)
    }

    /// The outcomes of deleting the second and third folder, keeping the first.
    fn check_folders(&self) -> [&'static str; 2] {
        let [a, b, c] = &self.copies;
        let checked = self.check(&self.folders, a.dir, &[b.dir, c.dir]).unwrap();
        assert_eq!([checked[0].node, checked[1].node], [b.dir, c.dir]);
        [word(&checked[0].outcome), word(&checked[1].outcome)]
    }

    fn keep_fails(&self) -> &'static str {
        let [a, b, c] = &self.copies;
        match self.check(&self.folders, a.dir, &[b.dir, c.dir]) {
            Err(VerifyError::Keep(mismatch)) => word(&Err(mismatch)),
            other => panic!("{other:?}"),
        }
    }
}

fn word(outcome: &Result<(), Mismatch>) -> &'static str {
    match outcome {
        Ok(()) => "ok",
        Err(Mismatch::Changed) => "changed",
        Err(Mismatch::Missing) => "missing",
        Err(Mismatch::Io(_)) => "io",
        Err(Mismatch::ExtraData) => "extra data",
        Err(Mismatch::Listing) => "listing",
    }
}

#[test]
fn unchanged_copies_pass_in_the_order_asked() {
    let world = world();
    assert_eq!(world.check_folders(), ["ok", "ok"]);
    let [x, y] = world.loose;
    for (keep, doomed) in [(x, y), (y, x)] {
        let checked = world.check(&world.files, keep, &[doomed]).unwrap();
        assert_eq!(word(&checked[0].outcome), "ok");
    }
}

#[test]
fn a_request_that_could_delete_every_copy_is_refused() {
    let world = world();
    let [a, b, c] = &world.copies;
    let group = &world.folders;
    let refused = |keep, doomed: &[NodeId]| {
        let opens = world.disk.opened().len();
        let error = world.check(group, keep, doomed).expect_err("refused");
        assert_eq!(world.disk.opened().len(), opens);
        error
    };
    assert!(matches!(refused(TOP, &[b.dir]), VerifyError::KeepNotMember));
    assert!(matches!(refused(a.dir, &[]), VerifyError::NothingDoomed));
    assert!(matches!(
        refused(a.dir, &[a.dir, b.dir, c.dir]),
        VerifyError::KeepDoomed
    ));
    assert!(matches!(
        refused(a.dir, &[b.dir, b.dir]),
        VerifyError::Repeated(node) if node == b.dir
    ));
    for stranger in [b.sub, NodeId(u32::MAX)] {
        assert!(matches!(
            refused(a.dir, &[stranger]),
            VerifyError::NotMember(node) if node == stranger
        ));
    }
    // A group made by hand can hold a folder and something inside it.
    let mut nested = group.clone();
    nested.members = vec![a.dir, a.sub];
    for (keep, doomed) in [(a.dir, a.sub), (a.sub, a.dir)] {
        assert!(matches!(
            world.check(&nested, keep, &[doomed]),
            Err(VerifyError::Nested(node)) if node == doomed
        ));
    }
}

#[test]
fn a_copy_to_keep_that_fails_stops_everything() {
    for (expected, damage) in [("changed", 0), ("missing", 1), ("listing", 2), ("io", 3)] {
        let world = world();
        let keep = &world.copies[0];
        match damage {
            0 => world.disk.put(keep.small, b"SMALL".to_vec()),
            1 => world.disk.remove(keep.big),
            2 => world.disk.set_listing(keep.sub, &["small"]),
            _ => {
                let faults = Faults {
                    fail_after: Some(0),
                    ..Faults::default()
                };
                world.disk.set_faults(keep.big, faults);
            }
        }
        let before = world.disk.opens(world.copies[1].big);
        assert_eq!(world.keep_fails(), expected);
        assert_eq!(world.disk.opens(world.copies[1].big), before);
    }
}

#[test]
fn a_damaged_copy_is_refused_and_the_others_pass() {
    let world = world();
    let [_, b, _] = &world.copies;
    world.disk.put(b.small, b"SMALL".to_vec());
    assert_eq!(world.check_folders(), ["changed", "ok"]);
    world.disk.put(b.small, b"longer than before".to_vec());
    assert_eq!(world.check_folders(), ["changed", "ok"]);
    world.disk.remove(b.small);
    assert_eq!(world.check_folders(), ["missing", "ok"]);
}

#[test]
fn every_file_is_read_again_in_full_even_an_empty_one() {
    let world = world();
    let [_, b, _] = &world.copies;
    let before = (world.disk.served(b.big), world.disk.opens(b.empty));
    assert_eq!(world.check_folders(), ["ok", "ok"]);
    assert_eq!(world.disk.served(b.big) - before.0, BIG.len() as u64);
    assert!(world.disk.opens(b.empty) > before.1);
    world.disk.put(b.empty, b"no longer".to_vec());
    assert_eq!(world.check_folders(), ["changed", "ok"]);
}

#[test]
fn any_difference_in_the_names_refuses_a_folder() {
    let listings: [&[&str]; 4] = [
        &["small", "empty", "new"],
        &["small"],
        &["small", "Empty"],
        &["small", "small"],
    ];
    for names in listings {
        let world = world();
        world.disk.set_listing(world.copies[1].sub, names);
        assert_eq!(world.check_folders(), ["listing", "ok"], "{names:?}");
    }
    let world = world();
    world
        .disk
        .set_listing(world.copies[2].sub, &["empty", "small"]);
    assert_eq!(world.check_folders(), ["ok", "ok"]);
}

#[test]
fn extra_data_refuses_a_copy_to_delete_but_not_the_one_kept() {
    let extra = Faults {
        extra_data: true,
        ..Faults::default()
    };
    for pick in 0..3 {
        let world = world();
        let [a, b, _] = &world.copies;
        let entry = |copy: &Copy| [copy.dir, copy.sub, copy.small][pick];
        // The kept one may have it.
        world.disk.set_faults(entry(a), extra);
        assert_eq!(world.check_folders(), ["ok", "ok"]);
        world.disk.set_faults(entry(b), extra);
        assert_eq!(world.check_folders(), ["extra data", "ok"]);
    }
}

#[test]
fn a_change_while_the_rest_of_a_copy_is_read_is_caught() {
    for (action, expected) in [
        (Meanwhile::Touch, "changed"),
        (Meanwhile::Remove, "missing"),
        (Meanwhile::AddName, "listing"),
    ] {
        let world = world();
        let [_, b, _] = &world.copies;
        let target = match action {
            Meanwhile::AddName => b.sub,
            _ => b.big,
        };
        // `big` is read before the files of the folder inside.
        let faults = Faults {
            on_read: Some((target, action)),
            ..Faults::default()
        };
        world.disk.set_faults(b.small, faults);
        assert_eq!(world.check_folders(), [expected, "ok"]);
    }
}

#[test]
fn a_copy_that_passed_is_checked_again_after_the_others_were_read() {
    for (action, expected) in [
        (Meanwhile::Touch, "changed"),
        (Meanwhile::Remove, "missing"),
        (Meanwhile::AddName, "listing"),
    ] {
        let world = world();
        let [_, b, c] = &world.copies;
        let target = match action {
            Meanwhile::AddName => b.sub,
            _ => b.big,
        };
        let faults = Faults {
            on_read: Some((target, action)),
            ..Faults::default()
        };
        world.disk.set_faults(c.big, faults);
        assert_eq!(world.check_folders(), [expected, "ok"]);
    }
}

#[test]
fn the_copy_to_keep_is_checked_again_at_the_end() {
    for (action, expected) in [
        (Meanwhile::Touch, "changed"),
        (Meanwhile::Remove, "missing"),
        (Meanwhile::AddName, "listing"),
    ] {
        let world = world();
        let [a, b, _] = &world.copies;
        let target = match action {
            Meanwhile::AddName => a.sub,
            _ => a.big,
        };
        let faults = Faults {
            on_read: Some((target, action)),
            ..Faults::default()
        };
        world.disk.set_faults(b.big, faults);
        assert_eq!(world.keep_fails(), expected);
    }
}

#[test]
fn cancelling_refuses_everything() {
    let world = world();
    let [a, b, c] = &world.copies;
    let member = (BIG.len() + SMALL.len()) as u64;
    // In the copy to keep, then in the second copy to delete.
    for after in [1, BIG.len() as u64 + 1, 2 * member + 1] {
        let progress = Arc::new(Progress::default());
        world.disk.cancel_after(after, &progress);
        let doomed = [b.dir, c.dir];
        let result = verify(
            &world.tree,
            &world.disk,
            &world.folders,
            a.dir,
            &doomed,
            &progress,
        );
        assert!(matches!(result, Err(VerifyError::Cancelled)), "{after}");
    }
}

#[test]
fn progress_stays_within_the_total() {
    let world = world();
    let [a, b, c] = &world.copies;
    let progress = Progress::default();
    let doomed = [b.dir, c.dir];
    verify(
        &world.tree,
        &world.disk,
        &world.folders,
        a.dir,
        &doomed,
        &progress,
    )
    .unwrap();
    let bytes = 3 * (BIG.len() + SMALL.len()) as u64;
    assert_eq!(progress.bytes_done(), bytes);
    assert_eq!(progress.bytes_total(), bytes);
    assert_eq!(progress.items(), 9);
}

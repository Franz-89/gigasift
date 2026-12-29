//! Which copy of a duplicate stays, and what a plan leaves of a group.

use std::os::windows::ffi::OsStrExt;

use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, SetFileAttributesW};

use super::*;

#[test]
fn a_copy_that_is_no_longer_the_same_stays() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two"], &[]);
    rewrite(&disk.at("b/two"));
    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::Copy(Mismatch::Changed)), "{why}");
    assert_eq!(disk.names("b"), ["more", "two"]);
}

#[test]
fn nothing_goes_when_the_copy_that_stays_has_changed() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two"], &[]);
    rewrite(&disk.at("a/one"));
    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::Kept(Mismatch::Changed)), "{why}");
    assert_eq!(disk.names("b"), ["more", "two"]);
}

/// `b/two` and three more copies, the first of them suggested.
fn four() -> (Disk, Vec<Group>) {
    let disk = Disk::new(&[
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("b/more", "more"),
        ("c/three", TEXT),
        ("c/other", "other"),
        ("d/four", TEXT),
        ("d/another", "another"),
    ]);
    let mut groups = disk.groups();
    assert_eq!(groups[0].members.len(), 4);
    groups[0].keep = disk.node("a/one");
    (disk, groups)
}

/// Read by a program that lets nobody else in.
fn in_use(path: &Path) -> fs::File {
    let mut open = OpenOptions::new();
    open.read(true).share_mode(0).open(path).unwrap()
}

#[test]
fn a_duplicate_is_read_against_the_next_copy_if_one_is_in_use_or_gone() {
    let spoil: [fn(&Path) -> Option<fs::File>; 3] = [
        |path| Some(in_use(path)),
        |path| {
            fs::remove_file(path).unwrap();
            None
        },
        |path| {
            rewrite(path);
            None
        },
    ];
    for spoil in spoil {
        let (disk, groups) = four();
        let plan = disk.plan(&["b/two"], &[]);
        let spoiled = spoil(&disk.at("a/one"));

        let done = disk.operated(&plan, &groups);

        assert_eq!(in_bin(done.outcome()), 1, "{:?}", done.outcome().results);
        let rescan = done.outcome().rescan.iter();
        assert_eq!(rescan.map(|p| names_of(p)).collect::<Vec<_>>(), ["a/one"]);
        // The one that was read stands for it, and not the others.
        let Some(Standing::Copy(stood)) = done.kept.items.values().next() else {
            panic!("{:?}", done.kept);
        };
        let stood: Vec<String> = stood.iter().map(|copy| names_of(&copy.names)).collect();
        assert!(stood == ["c/three"] || stood == ["d/four"], "{stood:?}");
        drop(spoiled);
        assert_eq!(deleted(&disk.free(done)), 1);
    }
}

/// One that is in use can be tried again, so that is what is told.
#[test]
fn a_duplicate_of_which_no_copy_can_be_read_is_told_as_waiting_for_one_in_use() {
    let (disk, groups) = four();
    let plan = disk.plan(&["b/two"], &[]);
    fs::remove_file(disk.at("a/one")).unwrap();
    let _held = in_use(&disk.at("c/three"));
    rewrite(&disk.at("d/four"));

    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Kept(Mismatch::Io(error))
            if error.kind() == io::ErrorKind::ResourceBusy),
        "{why}"
    );
    assert_eq!(outcome.rescan.len(), 3);
}

#[test]
fn a_duplicate_that_changed_does_not_cost_the_others_their_copy() {
    let (disk, groups) = four();
    let plan = disk.plan(&["b/two", "c/three", "d/four"], &[]);
    rewrite(&disk.at("b/two"));

    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::Copy(Mismatch::Changed)), "{why}");
    assert_eq!(in_bin(&outcome), 2, "{:?}", outcome.results);
}

/// Else a group with thousands of copies would ask thousands of times about each.
#[test]
fn a_copy_that_failed_is_not_tried_for_the_next_item() {
    const COPIES: usize = 10;
    let files: Vec<(String, &str)> = (0..2 * COPIES)
        .flat_map(|n| {
            [
                (format!("{n}/x"), TEXT.to_owned()),
                (format!("{n}/{n}"), n.to_string()),
            ]
        })
        .map(|(path, content)| (path, &*content.leak()))
        .collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(p, c)| (&**p, *c)).collect();
    let disk = Disk::new(&files);
    let groups = disk.groups();
    let group = groups
        .iter()
        .find(|group| group.members.len() == 2 * COPIES);
    let groups = [group.unwrap().clone()];
    let chosen: Vec<String> = (0..COPIES).map(|n| format!("{n}/x")).collect();
    let chosen: Vec<&str> = chosen.iter().map(String::as_str).collect();
    let plan = disk.plan(&chosen, &[]);
    for n in COPIES..2 * COPIES {
        fs::remove_file(disk.at(&format!("{n}/x"))).unwrap();
    }
    let opened = Cell::new(0);
    let stand = disk.stand(&[], &[]);
    *stand.opening.borrow_mut() = Some(Box::new(|path| {
        opened.set(opened.get() + usize::from(path.ends_with("x")));
    }));

    let progress = Progress::default();
    let outcome = disk.operate_on(&plan, &stand, &Archives::default(), &groups, &progress);

    assert_eq!(in_bin(&outcome), 0);
    // Each copy once, and the last one again for each other item.
    let copies = COPIES + COPIES - 1;
    assert!(opened.get() <= copies + COPIES, "{}", opened.get());
}

#[test]
fn a_copy_that_went_offline_is_no_copy() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two"], &[]);
    set_offline(&disk.at("a/one"));
    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::Kept(_)), "{why}");
    assert_eq!(disk.names("b"), ["more", "two"]);
}

fn set_offline(path: &Path) {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `name` is null-terminated.
    let set = unsafe { SetFileAttributesW(name.as_ptr(), FILE_ATTRIBUTE_OFFLINE) };
    assert_ne!(set, 0, "{}", std::io::Error::last_os_error());
}

#[test]
fn two_copies_of_a_group_of_two_both_stay() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["a/one", "b/two"], &[]);
    let outcome = disk.operate(&plan, &groups);

    for index in 0..2 {
        let why = withheld(&outcome, index);
        assert!(matches!(why, Withheld::NoCopyStays), "{why}");
    }
    assert_eq!(disk.names("a"), ["one"]);
    assert_eq!(disk.names("b"), ["more", "two"]);
}

#[test]
fn two_copies_of_three_go_and_the_third_stays() {
    let disk = Disk::new(&[
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("b/more", "more"),
        ("c/three", TEXT),
        ("c/other", "other"),
    ]);
    let groups = disk.groups();
    let plan = disk.plan(&["a/one", "c/three"], &[]);
    let outcome = disk.operate(&plan, &groups);

    assert_eq!(in_bin(&outcome), 2, "{:?}", outcome.results);
    assert_eq!(disk.names("b"), ["more", "two"]);
}

#[test]
fn a_copy_inside_a_chosen_folder_is_not_one_that_stays() {
    // In both orders of the requests: the folder first and the copy first.
    for chosen in [["a/one", "b"], ["b", "a/one"]] {
        let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
        let groups = disk.groups();
        let plan = disk.plan(&chosen, &[]);
        let outcome = disk.operate(&plan, &groups);

        assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
        assert!(disk.at("a/one").exists() && !disk.at("b").exists());
    }
}

#[test]
fn a_copy_inside_a_folder_to_be_zipped_is_not_one_that_stays() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["a/one"], &["b"]);
    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::NoCopyStays), "{why}");
    assert!(disk.at("a/one").exists() && disk.at("b.zip").exists());
}

#[test]
fn a_folder_copy_with_something_chosen_in_it_is_not_one_that_stays() {
    let disk = Disk::new(&[
        ("a/x", TEXT),
        ("a/y", "second file"),
        ("b/x", TEXT),
        ("b/y", "second file"),
    ]);
    let groups = disk.groups();
    let folders = groups
        .iter()
        .find(|group| group.members.contains(&disk.node("a")));
    let other = if folders.unwrap().keep == disk.node("a") {
        "b"
    } else {
        "a"
    };
    let kept = if other == "b" { "a" } else { "b" };
    let inside = format!("{kept}/y");
    let plan = disk.plan(&[other, &inside], &[]);
    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::NoCopyStays), "{why}");
    assert!(disk.at(other).exists());
}

#[test]
fn a_copy_inside_a_folder_that_is_also_chosen_goes_with_it() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two", "b"], &[]);
    let outcome = disk.operate(&plan, &groups);

    assert_eq!((plan.items().len(), in_bin(&outcome)), (1, 1));
    assert!(disk.at("a/one").exists() && !disk.at("b").exists());
}

#[test]
fn a_panic_of_the_check_leaves_the_item_and_the_rest_goes_on() {
    let disk = Disk::new(&[
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("b/more", "more"),
        ("z", "z"),
    ]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two", "z"], &[]);
    let stand = disk.stand(&[], &[]);
    let source = Panicking(DupeSource::new(&disk.win, &disk.tree));
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    let outcome = operate_with(&plan, &parts, &groups, &disk.data(), &Progress::default())
        .unwrap()
        .outcome;

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Panicked(text) if text == "the check went wrong"),
        "{why}"
    );
    assert!(matches!(outcome.results[1].status, Status::InBin));
    assert!(disk.at("b/two").exists());
}

#[test]
fn a_folder_that_is_a_duplicate_goes_and_its_twin_stays() {
    let disk = Disk::new(&[
        ("a/x", TEXT),
        ("a/y", "second file"),
        ("b/x", TEXT),
        ("b/y", "second file"),
    ]);
    let groups = disk.groups();
    let plan = disk.plan(&["b"], &[]);
    let outcome = disk.operate(&plan, &groups);

    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
    assert_eq!(disk.names("a"), ["x", "y"]);
}

#[test]
fn the_suggested_copy_need_not_be_the_one_that_stays() {
    let disk = Disk::new(&[
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("b/more", "more"),
        ("c/three", TEXT),
        ("c/other", "other"),
    ]);
    let groups = disk.groups();
    let names = ["a/one", "b/two", "c/three"];
    let suggested = names
        .iter()
        .find(|path| disk.node(path) == groups[0].keep)
        .unwrap();
    let plan = disk.plan(&[suggested], &[]);
    let outcome = disk.operate(&plan, &groups);

    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
}

#[test]
fn a_duplicate_open_for_writing_is_told_as_in_use() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two"], &[]);
    let _writer = OpenOptions::new()
        .append(true)
        .open(disk.at("b/two"))
        .unwrap();
    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Copy(Mismatch::Io(error))
            if error.kind() == io::ErrorKind::ResourceBusy),
        "{why}"
    );
    assert!(disk.at("b/two").exists());
}

/// A source that cancels the operation when it is first asked to read.
struct Cancelling<'a>(DupeSource<'a>, &'a Progress);

impl Source for Cancelling<'_> {
    type File = DupeFile;

    fn open(&self, node: NodeId) -> io::Result<DupeFile> {
        if !self.1.is_cancelled() {
            self.1.cancel();
            // For the cancellation to reach the reading.
            thread::sleep(Duration::from_millis(300));
        }
        self.0.open(node)
    }

    fn stamp(&self, file: &DupeFile) -> io::Result<Stamp> {
        self.0.stamp(file)
    }

    fn modified(&self, stamp: &Stamp) -> i64 {
        self.0.modified(stamp)
    }

    fn lasting_id(&self, file_id: u64) -> bool {
        self.0.lasting_id(file_id)
    }

    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
        self.0.list(node)
    }

    fn has_extra_data(&self, node: NodeId) -> io::Result<bool> {
        self.0.has_extra_data(node)
    }
}

#[test]
fn cancelling_while_a_duplicate_is_read_leaves_it() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two"], &[]);
    let progress = Progress::default();
    let stand = disk.stand(&[], &[]);
    let source = Cancelling(DupeSource::new(&disk.win, &disk.tree), &progress);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    let done = operate_with(&plan, &parts, &groups, &disk.data(), &progress);
    let outcome = done.unwrap().outcome;

    assert!(
        matches!(outcome.results[0].status, Status::Skipped(Skip::Cancelled)),
        "{:?}",
        outcome.results
    );
    assert!(disk.at("b/two").exists());
}

#[test]
fn a_duplicate_in_two_groups_needs_the_copy_of_each() {
    for spoiled in ["a/one", "c/three"] {
        let disk = Disk::new(&[
            ("a/one", TEXT),
            ("b/two", TEXT),
            ("b/more", "more"),
            ("c/three", TEXT),
            ("c/other", "other"),
        ]);
        let found = disk.groups().remove(0);
        let [one, two, three] = ["a/one", "b/two", "c/three"].map(|path| disk.node(path));
        let mut groups = [(one, two), (three, two)].map(|(keep, chosen)| Group {
            members: vec![keep, chosen],
            keep,
            ..found.clone()
        });
        disk.as_found(&mut groups);
        let plan = disk.plan(&["b/two"], &[]);
        rewrite(&disk.at(spoiled));

        let outcome = disk.operate(&plan, &groups);

        let why = withheld(&outcome, 0);
        assert!(matches!(why, Withheld::Kept(Mismatch::Changed)), "{why}");
    }
}

#[test]
fn a_folder_that_stays_must_have_its_folders_when_it_is_compared() {
    for (name, harm) in FOLDER_HARMS {
        let (disk, groups) = folder_and_its_twin();
        let plan = disk.plan(&["b"], &[]);
        harm(&disk.at("a"));

        let outcome = disk.operate(&plan, &groups);

        assert_eq!(in_bin(&outcome), 0, "{name}");
        assert!(disk.at("b/data").exists(), "{name}");
    }
}

#[test]
fn the_groups_that_a_plan_leaves_without_a_copy_can_be_asked() {
    let disk = Disk::new(&[
        ("a/x", TEXT),
        ("a/only-a", "a"),
        ("b/x", TEXT),
        ("b/only-b", "bb"),
        ("c/y", "another text"),
        ("c/only-c", "ccc"),
        ("d/y", "another text"),
        ("d/only-d", "dddd"),
        ("e/z", "a third"),
        ("e/only-e", "eeeee"),
        ("f/z", "a third"),
        ("f/only-f", "ffffff"),
        ("t/w", "a folder twice"),
        ("u/w", "a folder twice"),
    ]);
    let groups = disk.groups();
    let group_of = |path| {
        let node = disk.node(path);
        groups
            .iter()
            .position(|group| group.members.contains(&node))
            .unwrap()
    };
    let lost = |recycle: &[&str], zip: &[&str]| {
        let mut lost = left_without_copy(&disk.win, &disk.plan(recycle, zip), &groups).unwrap();
        lost.sort_unstable();
        lost
    };

    // Folders chosen whole, also with what was chosen in them.
    assert_eq!(lost(&["a/x", "a", "b"], &[]), [group_of("a/x")]);
    assert_eq!(lost(&["c/y", "d"], &[]), [group_of("c/y")]);
    assert_eq!(lost(&["a", "c/y"], &[]), [0; 0]);
    // A folder that something is taken out of is no whole copy.
    assert_eq!(lost(&["t/w", "u"], &[]), [group_of("t")]);
    // What is zipped is still in the archive, unless it is taken out of it.
    assert_eq!(lost(&["f"], &["e"]), [0; 0]);
    assert_eq!(lost(&["f", "e/z"], &["e"]), [group_of("e/z")]);
}

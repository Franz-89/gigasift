//! Items that go to the Bin and come back, or are freed there.

use super::*;

#[test]
#[ignore = "only on the virtual disks of CI"]
fn whatever_it_is_it_goes_and_comes_back() {
    let disk = Disk::new();
    let folder = disk.folder();
    older(&disk, &folder, 1_000);
    let outside = directory(folder.join("outside"));
    fs::write(outside.join("target.txt"), "outside").unwrap();
    let within = |name: &str| folder.join(name);
    let text = |name: &str| {
        fs::write(within(name), name).unwrap();
        (within(name), name.len() as u64)
    };
    let mut items = vec![
        text("a.txt"),
        text("no extension"),
        text(".hidden"),
        text("\u{e9} \u{1f600}.tar.gz"),
        text(&format!("long.{}", "e".repeat(101))),
        text("read-only.txt"),
        (file(within("empty.bin"), 0), 0),
        (directory(within("empty folder")), 0),
    ];
    attributes(&within("read-only.txt"), "+R");
    let full = small_folder(within("folder.d")).0;
    fs::write(directory(full.join("inner")).join("three"), "333").unwrap();
    if has_users(&disk) {
        junction(&full.join("junction"), &outside);
        link(&full.join("link"), &outside.join("target.txt"));
        junction(&within("junction"), &outside);
        link(&within("link.txt"), &outside.join("target.txt"));
        items.extend([(within("junction"), 0), (within("link.txt"), 0)]);
        // With another name, which stays.
        fs::write(outside.join("other name"), "both").unwrap();
        fs::hard_link(outside.join("other name"), within("one name")).unwrap();
        items.push((within("one name"), 4));
    }
    items.push((full, 23));

    let ours = Ours::new(&disk, &folder);
    let targets = tree_of(&outside);
    for (item, size) in items {
        let what = item.display();
        let was = tree_of(&item);
        let number = id(&item);
        let bin = in_bin(&disk);
        let [(count, bytes, 0)] = shell(&["query".into()]).query[..] else {
            panic!("{what}");
        };

        let held = ours.open(&item);
        let state = ours.platform.state(&held).unwrap();
        assert_eq!(ours.asks(&held, size), Ok(()), "{what}");
        assert_eq!(in_bin(&disk), bin, "{what}");
        // The clock that dates what is written goes in steps.
        let start = now() - 1_000_000;
        let receipt = ours.platform.recycle(held).unwrap();
        assert_eq!(receipt.is_some(), has_users(&disk), "{what}");
        assert!(!there(&item), "{what}");
        assert_kept(&disk, &bin);
        assert!(tree_of(&outside) == targets, "{what}");

        let entry = entry_of(disk.entries(), &item);
        assert_eq!((entry.version, entry.size), (2, size), "{what}");
        assert!((start..=now()).contains(&entry.deleted), "{what}");
        assert!(tree_of(&entry.content) == was, "{what}");
        assert_eq!(id(&entry.content) == number, has_users(&disk), "{what}");
        let asked = shell(&["query".into()]).query;
        assert_eq!(asked, [(count + 1, bytes + size, 0)], "{what}");
        let shown = listed().unwrap();
        let mut shown = shown
            .iter()
            .filter(|shown| *shown[0] == *entry.content.to_str().unwrap());
        assert_eq!(shown.next().unwrap()[1], folder.to_str().unwrap(), "{what}");

        if let Some(receipt) = &receipt {
            let again = ours.platform.open_recycled(receipt).unwrap();
            let mut found = ours.platform.state(&again).unwrap();
            if !ours.platform.lasting_id(state.file_id) {
                found.file_id = state.file_id;
            }
            assert_eq!(found, state, "{what}");
        }

        assert!(restore(&entry.content), "{what}");
        assert!(!has_users(&disk) || id(&item) == number, "{what}");
        assert!(tree_of(&item) == was, "{what}");
        assert_kept(&disk, &bin);
        if let Some(receipt) = &receipt {
            let missing = ours.platform.open_recycled(receipt).unwrap_err();
            assert_eq!(missing, Failure::Missing, "{what}");
        }
    }
}

struct NoLedger;

impl Ledger for NoLedger {
    fn intend(&mut self, _: &Intent<'_>) -> io::Result<Ticket> {
        Ok(Ticket(0))
    }

    fn settle(&mut self, _: Ticket, _: &Ending) -> io::Result<()> {
        Ok(())
    }
}

/// Through the actions, as the program does.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn only_what_was_moved_is_freed() {
    let disk = Disk::new();
    let folder = disk.folder();
    let outside = directory(folder.join("outside"));
    fs::write(outside.join("target.txt"), "outside").unwrap();
    // One of the same place was already there.
    let single = file(folder.join("single.txt"), 5);
    recycle(&single, USUAL, "refuse");
    older(&disk, &folder, 100);
    let before = in_bin(&disk);

    file(&single, 10);
    let (full, mut files) = small_folder(folder.join("folder"));
    files.push(file(directory(full.join("inner")).join("three.txt"), 30));
    if has_users(&disk) {
        junction(&full.join("inner").join("junction"), &outside);
    }
    let restored = file(folder.join("restored.txt"), 20);
    let changed = file(folder.join("changed.txt"), 40);
    files.extend([&single, &restored, &changed].map(Clone::clone));
    files.iter().for_each(|file| make_old(file));

    let ours = Ours::new(&disk, &folder);
    let chosen = [&single, &full, &restored, &changed];
    let node = |path: &Path| -> NodeId {
        let tree = &ours.tree;
        let name = path.file_name().unwrap().as_encoded_bytes();
        let mut children = tree.children(tree.root());
        children.find(|&child| tree.name(child) == name).unwrap()
    };
    let requests = chosen.map(|path| Request {
        node: node(path),
        choice: Choice::Recycle,
    });
    let guard = Guard::new(&ours.tree, &[]).unwrap();
    let plan = Plan::new(&guard, &requests);
    let progress = Progress::default();
    let mut check =
        |_: &Item| -> Result<Prepared, Box<dyn Error + Send + Sync>> { Ok(Prepared::default()) };
    let outcome = run(&plan, &ours.platform, &mut check, &mut NoLedger, &progress);
    let done: Vec<_> = outcome.results.iter().map(|done| &done.status).collect();
    assert!(
        matches!(
            done[..],
            [Status::InBin, Status::InBin, Status::InBin, Status::InBin]
        ),
        "{done:?}"
    );
    assert!(
        outcome
            .bin
            .items()
            .iter()
            .all(|item| item.receipt().is_some() == has_users(&disk))
    );
    assert_kept(&disk, &before);
    if !has_users(&disk) {
        // Nothing could tell one of them from another in its place: they stay in the Bin.
        let bin = in_bin(&disk);
        let freed = free_now(
            outcome.bin,
            Irrevocable::confirmed_by_user(),
            &ours.platform,
            &mut |_| Ok(()),
            &mut NoLedger,
            &progress,
        );
        let deleted = |status: &Status| matches!(status, Status::Deleted);
        assert!(!freed.results.iter().any(|result| deleted(&result.status)));
        assert!(in_bin(&disk) == bin);
        return;
    }
    // Beside the entry that was already there.
    let ours_of = |path: &Path| {
        let mut entries = disk.entries();
        entries.retain(|entry| {
            let below = entry.card.strip_prefix(disk.bin()).unwrap();
            !before.as_ref().unwrap().contains_key(below)
        });
        entry_of(entries, path)
    };
    let [first, whole, back, other] = chosen.map(|path| ours_of(path));

    assert!(restore(&back.content) && there(&restored));
    fs::write(&other.content, "written in the Bin").unwrap();
    // A later one of the same place.
    file(&single, 7);
    recycle(&single, USUAL, "refuse");
    let kept = in_bin(&disk);
    let freed = free_now(
        outcome.bin,
        Irrevocable::confirmed_by_user(),
        &ours.platform,
        &mut |_| Ok(()),
        &mut NoLedger,
        &progress,
    );
    let status = |path: &Path| {
        let name = path.file_name().unwrap().as_encoded_bytes();
        let mut results = freed.results.iter();
        let result = results.find(|result| result.path.last().is_some_and(|last| last == name));
        &result.unwrap().status
    };
    for path in [&single, &full] {
        assert!(
            matches!(status(path), Status::Deleted),
            "{:?}",
            status(path)
        );
    }
    let [missing, written] = [&restored, &changed].map(|path| status(path));
    assert!(
        matches!(missing, Status::Skipped(Skip::Missing)),
        "{missing:?}"
    );
    assert!(
        matches!(written, Status::Skipped(Skip::Changed)),
        "{written:?}"
    );

    // Nothing else is gone, and of these no half is left.
    let mut kept = kept.unwrap();
    for entry in [&first, &whole] {
        assert!(!there(&entry.card) && !there(&entry.content));
        let [card, content] =
            [&entry.card, &entry.content].map(|path| path.strip_prefix(disk.bin()).unwrap());
        kept.retain(|path, _| !path.starts_with(card) && !path.starts_with(content));
    }
    assert!(in_bin(&disk).unwrap() == kept);
    assert!(there(&restored) && there(&outside.join("target.txt")));
    let contents = disk
        .entries()
        .into_iter()
        .filter(|entry| there(&entry.content));
    let mut sizes: Vec<_> = contents.map(|entry| entry.size).collect();
    sizes.sort();
    assert_eq!(sizes, [5, 7, 40, 100]);
}

/// The same user, without the rights of the administrators.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_standard_user_too() {
    if env::args().any(|argument| argument == AS_STANDARD_USER) {
        a_standard_user_inside();
        std::process::exit(PASSED);
    }
    let disk = Disk::new();
    if has_users(&disk) {
        let theirs = directory(disk.root.join("theirs of ours"));
        let output = Command::new("icacls")
            .arg(&theirs)
            .args(["/inheritance:r", "/grant", "*S-1-5-32-544:(OI)(CI)F"])
            .args(["*S-1-5-32-545:(OI)(CI)RX"])
            .output();
        assert!(output.unwrap().status.success());
        file(theirs.join("theirs.txt"), 10);
    }
    // In the Bin that the administrator made, and in one made without rights.
    shell(&["query".into()]);
    for _ in 0..2 {
        let arguments = format!(
            "--exact ours::moved::a_standard_user_too --ignored --nocapture --skip {AS_STANDARD_USER}"
        );
        let code = run_with_token(&restricted_token(), &arguments, Duration::from_secs(300));
        assert_eq!(code, PASSED as u32, "failed without administrator rights");
        disk.reset();
        remove(&disk.bin());
    }
}

fn a_standard_user_inside() {
    assert!(!is_elevated());
    let (root, volume) = drive();
    let disk = Disk {
        root,
        file_system: volume.file_system,
        total: volume.total,
        made: Cell::new(0),
    };
    let folder = disk.folder();
    let single = file(folder.join("a.txt"), 10);
    let (full, files) = small_folder(folder.join("folder"));
    files
        .iter()
        .chain([&single])
        .for_each(|file| make_old(file));
    // Windows does not tell a token made from that of an administrator what a letter stands for,
    // as it does whoever has signed in.
    let volume = PathBuf::from(expected("GIGASIFT_TEST_VOLUME"));
    let by_name = |path: &Path| volume.join(path.strip_prefix(&disk.root).unwrap());
    let ours = Ours::new(&disk, &by_name(&folder));
    for item in [&single, &full] {
        ours.put(&by_name(item)).unwrap();
        let entry = entry_of(disk.entries(), item);
        assert!(!there(item) && restore(&entry.content) && there(item));
        let Some(receipt) = ours.put(&by_name(item)).unwrap() else {
            continue;
        };
        let entry = entry_of(disk.entries(), item);
        let held = ours.platform.open_recycled(&receipt).unwrap();
        ours.platform.state(&held).unwrap();
        let deleted = ours.platform.delete(held, &mut |_| true);
        assert_eq!(deleted, Ok(Deletion::Whole));
        assert!(!there(&entry.card) && !there(&entry.content));
    }
    if has_users(&disk) {
        // What the user may not delete stays.
        let theirs = disk.root.join("theirs of ours");
        let item = theirs.join("theirs.txt");
        let bin = in_bin(&disk);
        let ours = Ours::new(&disk, &by_name(&theirs));
        let refused = ours.put(&by_name(&item)).unwrap_err();
        assert_eq!(refused, RecycleError::Failed(Failure::Denied));
        assert!(there(&item) && in_bin(&disk) == bin);
    }
}

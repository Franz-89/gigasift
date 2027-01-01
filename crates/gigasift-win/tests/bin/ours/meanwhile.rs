//! What others do while an item is on its way, and moves that fail.

use super::*;

/// Everything here comes after the Bin said yes to this very item.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_changes_a_moment_before_is_noticed() {
    let disk = Disk::new();
    let folder = disk.folder();
    let item = file(folder.join("item.bin"), 40 * MB);
    let (full, files) = small_folder(folder.join("folder"));
    let ours = Ours::new(&disk, &folder);
    let accepted = |item: &Path, size: u64| {
        let held = ours.open(item);
        ours.platform.state(&held).unwrap();
        assert_eq!(ours.asks(&held, size), Ok(()));
        held
    };
    let start = || {
        disk.reset();
        set_volume("MaxCapacity", ROOM);
        older(&disk, &folder, 10 * MB);
    };
    let no_bin = |held, why| {
        let refused = ours.platform.recycle(held).unwrap_err();
        assert_eq!(refused, RecycleError::NoBin(why));
    };

    for what in ["policy", "off", "capacity 0"] {
        start();
        let held = accepted(&item, 40 * MB);
        let bin = in_bin(&disk);
        turn_off(what);
        no_bin(held, NoBin::Disabled);
        assert!(there(&item) && in_bin(&disk) == bin, "{what}");
    }
    start();
    let held = accepted(&item, 40 * MB);
    let bin = in_bin(&disk);
    set_volume("MaxCapacity", 113);
    no_bin(held, NoBin::Full);
    assert!(there(&item) && in_bin(&disk) == bin);

    // Filled, by Windows and by ours.
    start();
    let filler = file(folder.join("filler.bin"), 90 * MB);
    for by_windows in [true, false] {
        let held = accepted(&item, 40 * MB);
        if by_windows {
            recycle(&filler, USUAL, "refuse");
        } else {
            ours.put(&filler).unwrap();
        }
        let bin = in_bin(&disk);
        no_bin(held, NoBin::Full);
        assert!(there(&item) && in_bin(&disk) == bin);
        assert_eq!(listed().unwrap().len(), 2);
        let entry = entry_of(disk.entries(), &filler);
        assert!(restore(&entry.content) && there(&filler));
    }

    // The item grows, is opened, exchanged and deleted.
    let bin = in_bin(&disk);
    let held = accepted(&full, 20);
    let added = file(full.join("added.bin"), 137 * MB);
    no_bin(held, NoBin::TooLarge);
    assert!(there(&added) && files.iter().all(|file| there(file)));
    let held = accepted(&item, 40 * MB);
    let writer = OpenOptions::new().write(true).open(&item).unwrap();
    writer.set_len(137 * MB).unwrap();
    let failed = |held| match ours.platform.recycle(held).unwrap_err() {
        RecycleError::Failed(why) => why,
        no_bin => panic!("{no_bin:?}"),
    };
    assert_eq!(failed(held), Failure::InUse);
    drop(writer);
    no_bin(ours.open(&item), NoBin::TooLarge);

    let small = file(folder.join("small.txt"), 10);
    let away = folder.join("away.txt");
    let held = accepted(&small, 10);
    fs::rename(&small, &away).unwrap();
    file(&small, 20);
    assert!(matches!(failed(held), Failure::Other(_)));
    let sizes = [&small, &away].map(|path| fs::metadata(path).unwrap().len());
    assert_eq!(sizes, [20, 10]);
    let held = accepted(&small, 20);
    fs::remove_file(&small).unwrap();
    assert_eq!(failed(held), Failure::Missing);
    assert!(in_bin(&disk) == bin);
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn nobody_comes_between() {
    let disk = Disk::new();
    let folder = disk.folder();
    older(&disk, &folder, 100);
    let single = file(folder.join("a.txt"), 10);
    let (full, _) = small_folder(folder.join("folder"));
    let other = file(folder.join("other.txt"), 30);
    let ours = Ours::new(&disk, &folder);
    for item in [&single, &full] {
        for step in [Step::ItemCounted, Step::CardWritten] {
            let bin = in_bin(&disk);
            let (path, around, by_shell) = (item.clone(), folder.clone(), other.clone());
            at(step, move || {
                for access in [FILE_WRITE_DATA, DELETE] {
                    let refused = hold(&path, access, ALL).unwrap_err();
                    assert_eq!(code(&refused), ERROR_SHARING_VIOLATION);
                }
                assert!(fs::rename(&path, around.join("elsewhere")).is_err());
                assert!(fs::rename(&around, around.with_extension("away")).is_err());
                // The Bin goes on working for others.
                recycle(&by_shell, USUAL, "refuse");
                assert!(!there(&by_shell));
            });
            ours.put(item).unwrap();
            assert!(!forget(step) && !there(item));
            assert_kept(&disk, &bin);
            for path in [item, &other] {
                let entry = entry_of(disk.entries(), path);
                assert!(restore(&entry.content) && there(path));
            }
        }
    }

    // What is in a folder cannot be held: it goes with it, and comes back.
    let late = full.join("late.txt");
    let path = late.clone();
    at(Step::ItemCounted, move || _ = file(&path, 5));
    ours.put(&full).unwrap();
    let entry = entry_of(disk.entries(), &full);
    assert_eq!(entry.size, 20);
    assert!(there(&entry.content.join("late.txt")));
    assert!(restore(&entry.content) && there(&late));

    // The letter comes to stand for something else that has a Bin with the same folders.
    let user = disk.user_folder();
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let decoy = temporary
        .path()
        .join(user.strip_prefix(&disk.root).unwrap());
    fs::create_dir_all(&decoy).unwrap();
    let undo = Rc::new(RefCell::new(Vec::new()));
    let (kept, elsewhere) = (undo.clone(), temporary.path().to_path_buf());
    at(Step::CardWritten, move || {
        let letter = expected("GIGASIFT_TEST_DRIVE");
        let volume = expected("GIGASIFT_TEST_VOLUME");
        let hidden = until_dropped("mountvol", [&letter, "/D"], [&letter, &volume]);
        let elsewhere = elsewhere.to_str().unwrap();
        let given = until_dropped("subst", [&letter, elsewhere], [&letter, "/D"]);
        kept.borrow_mut().extend([given, hidden]);
    });
    let receipt = ours.put(&single).unwrap();
    // The other way leads there still.
    let found = receipt.map(|receipt| ours.platform.open_recycled(&receipt).map(drop));
    // In this order: the letter must be free first.
    for undo in undo.borrow_mut().drain(..) {
        drop(undo);
    }
    assert_eq!(found, has_users(&disk).then_some(Ok(())));
    assert_eq!(fs::read_dir(&decoy).unwrap().count(), 0);
    let entry = entry_of(disk.entries(), &single);
    assert!(restore(&entry.content) && there(&single));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_failed_move_leaves_all_as_it_was() {
    let disk = Disk::new();
    let folder = disk.folder();
    let item = file(folder.join("a.txt"), 10);
    let (full, files) = small_folder(folder.join("folder"));
    let ours = Ours::new(&disk, &folder);
    let failed = |item: &Path| match ours.put(item) {
        Err(RecycleError::Failed(why)) => why,
        other => panic!("{:?}", other.map(drop)),
    };

    // The folder becomes a junction right before the card.
    if has_users(&disk) {
        shell(&["query".into()]);
        let user = disk.user_folder();
        remove_if_there(&user.join("desktop.ini"));
        let elsewhere = directory(folder.join("elsewhere"));
        let (from, to) = (user.clone(), elsewhere.clone());
        at(Step::ItemCounted, move || {
            let folder = hold(&from, FILE_WRITE_ATTRIBUTES, ALL).unwrap();
            set_junction(&folder, &to).unwrap();
        });
        assert!(matches!(failed(&item), Failure::Other(_)));
        assert!(there(&item) && !forget(Step::ItemCounted));
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        remove(&disk.bin());
    }

    older(&disk, &folder, 100);
    let user = disk.user_folder();
    let bin = in_bin(&disk);
    // Somebody opens a file in the folder.
    let open = Rc::new(RefCell::new(None));
    let (kept, path) = (open.clone(), files[0].clone());
    at(Step::CardWritten, move || {
        *kept.borrow_mut() = Some(File::open(path).unwrap());
    });
    assert_eq!(failed(&full), Failure::InUse);
    assert!(open.borrow_mut().take().is_some() && files.iter().all(|file| there(file)));
    assert!(in_bin(&disk) == bin);
    for change in [Change::Write, Change::Move] {
        let refused = refuse(change, 1);
        assert!(matches!(failed(&item), Failure::Other(_)), "{change:?}");
        drop(refused);
        assert!(there(&item) && in_bin(&disk) == bin, "{change:?}");
    }
    // This thread ends there, and nobody else would take the card back.
    at(Step::CardWritten, || panic!("as a fault would"));
    let ended = catch_unwind(AssertUnwindSafe(|| ours.put(&item).map(drop)));
    assert!(ended.is_err() && there(&item) && in_bin(&disk) == bin);

    // It moved, whatever was answered: without its card it would be lost.
    let wrong = misreport(Change::Move, 1, ERROR_GEN_FAILURE);
    ours.put(&item).unwrap();
    drop(wrong);
    let entry = entry_of(disk.entries(), &item);
    assert!(restore(&entry.content) && there(&item));

    // Another content comes under the name after the card, which cannot be removed as usual.
    for mapped in [false, true] {
        disk.wipe();
        older(&disk, &folder, 100);
        let bin = in_bin(&disk);
        let before = names_in(&user, "$I");
        let made = Rc::new(RefCell::new(None));
        let (kept, bin_folder) = (made.clone(), user.clone());
        at(Step::CardWritten, move || {
            let info = new_card_in(&bin_folder, &before);
            let name = info.file_name().unwrap().to_str().unwrap();
            let content = info.with_file_name(name.replacen("$I", "$R", 1));
            file(&content, 3);
            attributes(&info, "+R");
            let view = mapped.then(|| View::of(&info));
            *kept.borrow_mut() = Some((info, content, view));
        });
        let result = ours.put(&item);
        let (info, content, view) = made.borrow_mut().take().unwrap();
        let stays = there(&info);
        disk.fact(format!("ours: mapped {mapped}, stays {stays}"));
        assert!(!stays || mapped);
        assert!(stays || !mapped || has_users(&disk));
        assert_eq!(fs::metadata(&content).unwrap().len(), 3);
        assert_kept(&disk, &bin);
        if stays {
            let Err(RecycleError::Failed(Failure::Other(why))) = result else {
                panic!("{:?}", result.map(drop));
            };
            let told = format!("empty: {}", info.display());
            assert!(why.contains(&told) && !why.contains("not empty"), "{why}");
            assert!(fs::read(&info).unwrap().iter().all(|byte| *byte == 0));
            assert!(there(&item) && names_in(&user, "$I").len() == 2);
            assert_eq!(listed().unwrap().len(), 1);
            let refused = ours.put(&item).unwrap_err();
            assert_eq!(refused, RecycleError::NoBin(NoBin::Unknown));
            assert!(there(&item));
            drop(view);
        } else {
            // It went in under another name.
            result.unwrap();
            let entry = entry_of(disk.entries(), &item);
            assert!(entry.content != content && listed().unwrap().len() == 2);
            assert!(restore(&entry.content) && there(&item));
        }
    }
}

/// Two moves of this program, each of which would fit alone.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn two_at_once_do_not_share_the_same_room() {
    let disk = Disk::new();
    let lasting = has_users(&disk);
    // The second time there is room, but the Bin is turned off while the other one waits.
    for (size, off, expected) in [(100, false, NoBin::Full), (10, true, NoBin::Disabled)] {
        disk.reset();
        set_volume("MaxCapacity", ROOM);
        shell(&["query".into()]);
        let folder = disk.folder();
        let first = file(folder.join("first.bin"), size * MB);
        let second = file(folder.join("second.bin"), size * MB);
        let ours = Ours::new(&disk, &folder);
        let other = Rc::new(RefCell::new(None));
        let (kept, item) = (other.clone(), second.clone());
        at(Step::ItemCounted, move || {
            let (done, wait) = mpsc::channel();
            let thread = thread::spawn(move || {
                // One of its own, as another window would have.
                let result = Ours::of(&folder, lasting).put(&item).map(drop);
                _ = done.send(());
                result
            });
            let ended = wait.recv_timeout(Duration::from_secs(10));
            if off {
                turn_off("off");
            }
            *kept.borrow_mut() = Some((thread, ended));
        });
        ours.put(&first).unwrap();
        let (thread, ended) = other.borrow_mut().take().unwrap();
        let result = thread.join().unwrap();
        assert_eq!(ended, Err(RecvTimeoutError::Timeout), "it did not wait");
        assert_eq!(result, Err(RecycleError::NoBin(expected)));
        assert!(!there(&first) && there(&second));
        assert_eq!(disk.entries().len(), 1);
    }
}

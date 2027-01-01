//! A volume in a folder instead of at a letter.

use super::*;

/// Gives a folder around the mounted volume another name, and tells how many ms that took.
/// Right after the volume was used, something of Windows can still have the folder of the mount
/// open, and until it lets go the new name is denied.
fn rename_once_let_go(from: &Path, to: &Path) -> u128 {
    let start = Instant::now();
    loop {
        let Err(error) = fs::rename(from, to) else {
            return start.elapsed().as_millis();
        };
        let held = error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32);
        assert!(
            held && start.elapsed() < Duration::from_secs(120),
            "{}: {error}",
            from.display()
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn mounted_only_in_a_folder() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let user = user.strip_prefix(&disk.root).unwrap();
    let real = disk.folder();
    file(real.join("a.txt"), 10);
    let name = real.file_name().unwrap();
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let outer = directory(temporary.path().join("outer"));
    let mounted = directory(outer.join("mounted"));
    let mount = mounted.to_str().unwrap().to_owned();
    let volume = expected("GIGASIFT_TEST_VOLUME");
    let letter = disk.root.to_str().unwrap();
    let mounting = until_dropped("mountvol", [&mount, &volume], [&mount, "/D"]);
    let hide = || until_dropped("mountvol", [letter, "/D"], [letter, &volume]);

    let hidden = hide();
    let folder = mounted.join(name);
    let item = folder.join("a.txt");
    let ours = Ours::new(&disk, &folder);
    until_mounted_for_a_while();
    until_windows_tells(&item);
    // Windows makes it, with no letter to ask with.
    remove(&mounted.join("$RECYCLE.BIN"));
    let (path, around) = (mount.clone(), outer.clone());
    at(Step::CardWritten, move || {
        assert!(fs::rename(&around, around.with_extension("away")).is_err());
        let unmounted = Command::new("mountvol").args([&path, "/D"]).output();
        assert!(!unmounted.unwrap().status.success());
    });
    let receipt = ours.put(&item).unwrap();
    assert!(!there(&item) && !forget(Step::CardWritten));
    let entry = entry_of(entries_in(&mounted.join(user)), &item);
    assert_eq!(listed_on(&mount).unwrap().len(), 1);
    assert!(restore(&entry.content) && there(&item));
    if let Some(receipt) = &receipt {
        let missing = ours.platform.open_recycled(receipt).unwrap_err();
        assert_eq!(missing, Failure::Missing);
    }

    // Found again whatever way leads to the volume by then.
    make_old(&item);
    let receipt = ours.put(&item).unwrap();
    let entry = entry_of(entries_in(&mounted.join(user)), &item);
    drop(mounting);
    if let Some(receipt) = &receipt {
        let held = ours.platform.open_recycled(receipt).unwrap();
        assert_eq!(ours.platform.state(&held).unwrap().logical, 10);
        let deleted = ours.platform.delete(held, &mut |_| true);
        assert_eq!(deleted, Ok(Deletion::Whole));
    }
    drop(hidden);
    for path in [entry.card, entry.content] {
        let path = disk.root.join(path.strip_prefix(&mounted).unwrap());
        assert_eq!(there(&path), receipt.is_none());
        remove_if_there(&path);
    }

    // The volume gets its letter back once the item has told its path.
    let mounting = until_dropped("mountvol", [&mount, &volume], [&mount, "/D"]);
    let hidden = hide();
    file(&item, 20);
    at(Step::PathTold, move || drop(hidden));
    ours.put(&item).unwrap();
    let entry = entry_of(disk.entries(), &real.join("a.txt"));
    assert!(restore(&entry.content) && there(&real.join("a.txt")));

    // Below a folder whose name is no text, as NTFS allows.
    let hidden = hide();
    let strange = OsString::from_wide(&[0xd800, u16::from(b'o')]);
    let strange = temporary.path().join(strange);
    let waited = rename_once_let_go(&outer, &strange);
    disk.fact(format!(
        "ours: the folder around got its new name after {waited} ms"
    ));
    let below = strange.join("mounted").join(name);
    let item_there = below.join("a.txt");
    let all = || {
        [Path::new(name), Path::new("$RECYCLE.BIN")].map(|at| tree_of(&Path::new(&volume).join(at)))
    };
    let ours = Ours::new(&disk, &below);
    let old = Some(long(&item));
    let (start, mut tries) = (Instant::now(), 0);
    // For a while Windows can tell the old path, which leads nowhere now: then the item is refused,
    // and only then it is tried again.
    let (told, moved, same, by_path, refused) = loop {
        tries += 1;
        let (told, before) = (fs::canonicalize(&item_there).ok(), all());
        _ = refused_places();
        let moved = ours.put(&item_there).map(drop);
        let refused = refused_places();
        // It gives up after three paths, and each is the old one, which leads nowhere now, or none
        // at all, which Windows can tell for a moment.
        let by_path = refused.len() == 3
            && refused.iter().flatten().all(|path| {
                old.as_deref()
                    .is_some_and(|old| old.as_os_str() == path.as_os_str())
            });
        let same = all() == before;
        let unknown = moved == Err(RecycleError::NoBin(NoBin::Unknown));
        let expected = unknown && by_path && same && (told.is_none() || told == old);
        if !expected || start.elapsed() > Duration::from_secs(30) {
            break (told, moved, same, by_path, refused);
        }
        thread::sleep(Duration::from_millis(100));
    };
    let took = start.elapsed().as_millis();
    let cards = entries_in(&Path::new(&volume).join(user));
    let cards = cards.iter().filter(|entry| there(&entry.content));
    let cards: Vec<_> = cards.map(|entry| fs::read(&entry.card).unwrap()).collect();
    disk.fact(format!(
        "ours: a new name for a folder around it, {moved:?} at try {tries} after {took} ms, told \
         {told:?}, not gone by {refused:?}"
    ));
    let waited = rename_once_let_go(&strange, &outer);
    disk.fact(format!("ours: and its old name back after {waited} ms"));
    drop(hidden);
    if moved.is_ok() {
        // The path by which the test knows it, whatever Windows told a moment before.
        let units = item_there.as_os_str().encode_wide().chain([0]);
        let path: Vec<u8> = units.flat_map(u16::to_le_bytes).collect();
        let [card] = &cards[..] else {
            panic!("{} cards", cards.len());
        };
        assert!(
            card[28..] == path,
            "{}",
            String::from_utf8_lossy(&card[28..]).replace('\0', "")
        );
        file(&item, 20);
    } else {
        // With the old path, which may last, the item could not come back: it stays.
        assert_eq!(moved, Err(RecycleError::NoBin(NoBin::Unknown)));
        assert!(
            by_path,
            "refused for another reason than its path: {refused:?}"
        );
        // That one was told for all this time, and not only no path.
        let old = old.as_deref().map(Path::as_os_str);
        let mut paths = refused.iter().map(Option::as_deref);
        assert!(paths.any(|path| path == old), "{refused:?}");
        assert!(told.is_none() || told.as_deref().map(Path::as_os_str) == old);
        assert!(same && cards.is_empty(), "something changed");
    }

    // Nowhere: no path leads to the item, and it could not come back.
    drop(mounting);
    let hidden = hide();
    let folder = Path::new(&volume).join(name);
    let ours = Ours::new(&disk, &folder);
    let item = folder.join("a.txt");
    assert_eq!(ours.asks(&ours.open(&item), 20), Err(NoBin::Unknown));
    let refused = ours.put(&item).unwrap_err();
    assert_eq!(refused, RecycleError::NoBin(NoBin::Unknown));
    drop(hidden);
    assert!(there(&real.join("a.txt")));
}

/// All or nothing, and nothing only for as long as the volume is new there.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn right_after_mounting_it_is_whole_or_refused() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let user = user.strip_prefix(&disk.root).unwrap();
    let real = disk.folder();
    file(real.join("a.txt"), 10);
    let name = real.file_name().unwrap();
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let mut refused = 0;
    for round in 0..10 {
        let mounted = directory(temporary.path().join(round.to_string()));
        let _changed = mounted_only_in(&disk, &mounted);
        let folder = mounted.join(name);
        let item = folder.join("a.txt");
        let bin = mounted.join("$RECYCLE.BIN");
        let ours = Ours::new(&disk, &folder);
        remove(&bin);
        let (root, around) = (names_in(&mounted, ""), tree_of(&folder));
        match ours.put(&item) {
            Ok(_) => {}
            Err(RecycleError::NoBin(NoBin::Unknown)) => {
                refused += 1;
                assert!(tree_of(&folder) == around, "{round}");
                let mut now = names_in(&mounted, "");
                now.retain(|name| name != "$RECYCLE.BIN");
                assert_eq!(now, root, "{round}");
                // Of Windows alone: folders, and what makes Explorer show one as the Bin.
                if there(&bin) {
                    for (path, (attributes, ..)) in tree_of(&bin) {
                        let folder = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                        assert!(
                            folder || path.ends_with("desktop.ini"),
                            "{}",
                            path.display()
                        );
                    }
                }
                until_mounted_for_a_while();
                ours.put(&item).unwrap();
            }
            Err(other) => panic!("{round}: {other:?}"),
        }
        let entry = entry_of(entries_in(&mounted.join(user)), &item);
        assert!(!there(&item) && fs::metadata(&entry.content).unwrap().len() == 10);
        assert!(restore(&entry.content), "{round}");
        assert!(tree_of(&folder) == around, "{round}");
    }
    disk.fact(format!(
        "ours: right after mounting, refused {refused} times in 10"
    ));
}

/// On exFAT nothing in a file tells its volume. To be run first: on two volumes of the same size
/// that were just formatted, folders made one after the other get the same places.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn the_same_file_of_another_volume_is_not_it() {
    let disk = Disk::new();
    if has_users(&disk) {
        return;
    }
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let place = |name: &str| temporary.path().join(name);
    let volumes = ["GIGASIFT_TEST_VOLUME", "GIGASIFT_TEST_TWIN"].map(expected);
    let mounts = ["outer", "twin"].map(|name| directory(directory(place(name)).join("mounted")));
    let mounting = [0, 1].map(|at| {
        let mount = mounts[at].to_str().unwrap();
        until_dropped("mountvol", [mount, &volumes[at]], [mount, "/D"])
    });
    let letter = disk.root.to_str().unwrap();
    let hidden = until_dropped("mountvol", [letter, "/D"], [letter, &volumes[0]]);
    until_mounted_for_a_while();

    // A file in a folder of its own, by its number.
    let made = SystemTime::now() - Duration::from_secs(3_600);
    let numbered = |mount: &Path| -> BTreeMap<u64, PathBuf> {
        let numbers = directory(mount.join("numbers"));
        let folders = (0..200).map(|name| directory(numbers.join(name.to_string())));
        folders
            .map(|folder| {
                let path = file(folder.join("a.txt"), 0);
                let writer = OpenOptions::new().write(true).open(&path).unwrap();
                let times = fs::FileTimes::new();
                let times = times.set_created(made).set_modified(made);
                writer.set_times(times).unwrap();
                drop(writer);
                (id(&path), folder)
            })
            .collect()
    };
    let [ours_by_number, theirs] = [0, 1].map(|at| numbered(&mounts[at]));
    let same = ours_by_number
        .iter()
        .find_map(|(number, folder)| Some((folder, theirs.get(number)?)));
    let (folder, twin) = same.expect("no number twice: run it first");
    let below = Path::new("same").join("a.txt");
    fs::rename(folder, mounts[0].join("same")).unwrap();
    fs::rename(twin, mounts[1].join("same")).unwrap();
    let [item, other] = [0, 1].map(|at| mounts[at].join(&below));
    assert_eq!(id(&item), id(&other));

    let ours = Ours::new(&disk, &mounts[0].join("same"));
    let names = ["outer", "twin", "exchanged"].map(place);
    let [outer, standing_in, exchanged] = names.clone();
    at(Step::PathTold, move || {
        fs::rename(&outer, &exchanged).unwrap();
        fs::rename(&standing_in, &outer).unwrap();
    });
    let result = ours.put(&item).map(drop);
    assert!(!forget(Step::PathTold));
    let [outer, standing_in, exchanged] = &names;
    let real = exchanged.join("mounted");
    let told: Vec<_> = there(&real.join("$RECYCLE.BIN"))
        .then(|| entries_in(&real.join("$RECYCLE.BIN")))
        .into_iter()
        .flatten()
        .map(|entry| entry.original)
        .collect();
    disk.fact(format!(
        "ours: exchanged for its twin, {result:?}, card {told:?}"
    ));
    let twin_stays = there(&item);
    let stays = there(&real.join(&below));
    fs::rename(outer, standing_in).unwrap();
    fs::rename(exchanged, outer).unwrap();
    drop((hidden, mounting));
    assert!(twin_stays);
    match result {
        // It tells where the item was, not the twin.
        Ok(()) => assert_eq!(told, [real.join(&below).to_str().unwrap()]),
        Err(refused) => {
            assert_eq!(refused, RecycleError::NoBin(NoBin::Unknown));
            assert!(stays && told.is_empty(), "{told:?}");
        }
    }
}

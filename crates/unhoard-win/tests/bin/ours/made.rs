//! The Bin of a volume that has none yet, which Windows has to make.

use std::sync::Arc;

use super::*;

#[test]
#[ignore = "only on the virtual disks of CI"]
fn the_bin_is_made_if_it_is_not_there() {
    let disk = Disk::new();
    let folder = disk.folder();
    let single = file(folder.join("a.txt"), 10);
    let (full, _) = small_folder(folder.join("folder"));
    let ours = Ours::new(&disk, &folder);
    for whole in [false, true] {
        if !whole && !has_users(&disk) {
            continue;
        }
        for (item, size) in [(&single, 10), (&full, 20)] {
            disk.reset();
            if whole {
                remove_if_there(&disk.bin());
            } else {
                shell(&["query".into()]);
                remove(&disk.user_folder());
            }
            let before = in_bin(&disk);
            assert_eq!(ours.asks(&ours.open(item), size), Ok(()));
            assert!(in_bin(&disk) == before, "only asked");
            ours.put(item).unwrap();
            if has_users(&disk) {
                let list = format!("D:P{}", only_for_the_user("OICI"));
                assert_eq!(list_of(&access(&disk.user_folder())), list);
            }
            let entry = entry_of(disk.entries(), item);
            assert_eq!(listed().unwrap().len(), 1);
            assert!(!there(item) && restore(&entry.content) && there(item));
        }
    }
}

/// So that it is seen if Windows leaves half a Bin at other times too.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn the_bin_is_made_every_time() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let user = user.strip_prefix(&disk.root).unwrap();
    let real = disk.folder();
    file(real.join("a.txt"), 10);
    let name = real.file_name().unwrap();
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let list = format!("D:P{}", only_for_the_user("OICI"));
    // How many times it took a second call, a third and a fourth.
    let calls = Rc::new(Cell::new([0; 3]));
    for mounted_only in [true, false] {
        for round in 0..20 {
            let mounted = directory(temporary.path().join(format!("{mounted_only}{round}")));
            // As new to the Shell each time.
            let changed = mounted_only.then(|| mounted_only_in(&disk, &mounted));
            // The letter comes back before the first round with it.
            if mounted_only || round == 0 {
                until_mounted_for_a_while();
            }
            let root = if mounted_only { &mounted } else { &disk.root };
            let folder = root.join(name);
            let item = folder.join("a.txt");
            let ours = Ours::new(&disk, &folder);
            remove(&root.join("$RECYCLE.BIN"));
            for call in 0..3 {
                let calls = calls.clone();
                at(Step::BinHalfMade, move || {
                    let mut counted = calls.get();
                    counted[call] += 1;
                    calls.set(counted);
                });
            }
            until_windows_tells(&item);
            let made = root.join(user);
            if let Err(refused) = ours.put(&item) {
                let there = [&root.join("$RECYCLE.BIN"), &made].map(|path| there(path));
                let (told, calls) = (fs::canonicalize(&item), calls.get());
                panic!("{mounted_only} {round}: {refused:?}, {there:?} {calls:?} {told:?}");
            }
            forget(Step::BinHalfMade);
            if has_users(&disk) {
                assert_eq!(list_of(&access(&made)), list, "{mounted_only} {round}");
            }
            let entry = entry_of(entries_in(&made), &item);
            assert!(!there(&item) && fs::metadata(&entry.content).unwrap().len() == 10);
            if round == 19 {
                assert!(restore(&entry.content) && there(&item));
            } else {
                fs::rename(&entry.content, &item).unwrap();
            }
            drop(changed);
        }
        let [second, third, fourth] = calls.replace([0; 3]);
        disk.fact(format!(
            "ours: mounted only {mounted_only}, in 20 a second call {second}, a third {third}, a \
             fourth {fourth}"
        ));
    }
}

/// What it knew before it had to wait may no longer be so.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn who_waited_for_the_bin_looks_afresh() {
    let disk = Disk::new();
    let folder = disk.folder();
    let first = file(folder.join("first.txt"), 10);
    let second = file(folder.join("second.txt"), 10);
    let elsewhere = directory(folder.join("elsewhere"));
    // The first ends by a fault and leaves a junction, or gets no answer.
    for link in [true, false] {
        if link && !has_users(&disk) {
            continue;
        }
        remove_if_there(&disk.bin());
        let ours = Arc::new(Ours::new(&disk, &folder));
        let other = Rc::new(RefCell::new(None));
        let (kept, platform, item) = (other.clone(), ours.clone(), second.clone());
        let (bin, target) = (disk.bin(), elsewhere.clone());
        at(Step::TurnAwaited, || {});
        at(Step::BinMissing, move || {
            let (tell, told) = mpsc::channel();
            let thread = thread::spawn(move || {
                use_the_bin();
                let waits = tell.clone();
                at(Step::TurnAwaited, move || waits.send("waits").unwrap());
                at(Step::BinMissing, || panic!("the Shell was asked"));
                let result = platform.put(&item).map(drop);
                _ = tell.send("ended");
                result
            });
            // Told only by whoever finds the lock taken, which it is here, and has looked at nothing.
            let came = told.recv_timeout(Duration::from_secs(60));
            let ended = told.recv_timeout(Duration::from_secs(1));
            *kept.borrow_mut() = Some((thread, came, ended));
            if link && came.is_ok() {
                junction(&bin, &target);
                panic!("as a fault would");
            }
        });
        let muted = mute_shell(Duration::from_millis(500));
        let result = catch_unwind(AssertUnwindSafe(|| ours.put(&first).map(drop)));
        drop(muted);
        assert!(
            forget(Step::TurnAwaited),
            "the first had nobody to wait for"
        );
        let (thread, came, ended) = other.borrow_mut().take().unwrap();
        let waited = thread.join();
        assert_eq!(came, Ok("waits"));
        assert_eq!(ended, Err(RecvTimeoutError::Timeout), "it did not wait");
        let unknown = Err(RecycleError::NoBin(NoBin::Unknown));
        assert_eq!(result.ok(), (!link).then_some(unknown.clone()));
        assert_eq!(waited.unwrap(), unknown);
        assert!(there(&first) && there(&second));
        assert_eq!(there(&disk.bin()), link, "nobody made it");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        if link {
            fs::remove_dir(disk.bin()).unwrap();
        }
    }

    // Making it can take long too.
    at(Step::BinMissing, || turn_off("off"));
    let refused = Ours::new(&disk, &folder).put(&first).unwrap_err();
    assert_eq!(refused, RecycleError::NoBin(NoBin::Disabled));
    assert!(there(&first) && !forget(Step::BinMissing));
}

/// It comes there right before Windows is asked, which on exFAT may then never answer.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_file_in_place_of_the_bin_is_seen() {
    let disk = Disk::new();
    let folder = disk.folder();
    let item = file(folder.join("a.txt"), 10);
    for known in [false, true] {
        remove_if_there(&disk.bin());
        if known {
            shell(&["query".into()]);
            remove(&disk.bin());
        }
        let bin = disk.bin();
        at(Step::BinMissing, move || _ = file(&bin, 0));
        let start = Instant::now();
        let refused = Ours::new(&disk, &folder).put(&item).unwrap_err();
        let took = start.elapsed().as_secs();
        disk.fact(format!(
            "ours: a file in place of the Bin, known {known}: {took} s"
        ));
        assert_eq!(refused, RecycleError::NoBin(NoBin::Unknown));
        assert!(there(&item) && took < 90 && !forget(Step::BinMissing));
        assert!(fs::metadata(disk.bin()).unwrap().is_file());
    }
    remove(&disk.bin());
}

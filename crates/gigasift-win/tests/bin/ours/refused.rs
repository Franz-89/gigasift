//! What the Bin does not take stays where it is.

use windows_sys::Win32::System::Registry::{
    HKEY_USERS, KEY_READ, RegCloseKey, RegOpenKeyExW, RegOverridePredefKey,
};

use super::*;

#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_the_bin_does_not_take_stays() {
    let disk = Disk::new();
    let folder = disk.folder();
    let sized = |name: &str, size: u64| file(folder.join(name), size * MB);
    let small = sized("small.bin", 1);
    let fits = sized("fits.bin", 36);
    let more = sized("more.bin", 37);
    let large = sized("large.bin", 137);
    let ours = Ours::new(&disk, &folder);

    // Nothing is made or written where the Bin is off.
    for what in ["policy", "off", "capacity 0"] {
        disk.reset();
        remove_if_there(&disk.bin());
        turn_off(what);
        ours.refused(&disk, &small, MB, NoBin::Disabled);
        assert!(!there(&disk.bin()), "{what}");
    }

    disk.reset();
    set_volume("MaxCapacity", ROOM);
    shell(&["query".into()]);
    ours.refused(&disk, &large, 137 * MB, NoBin::TooLarge);
    let before = older(&disk, &folder, 100 * MB);
    ours.refused(&disk, &more, 37 * MB, NoBin::Full);
    ours.refused(&disk, &large, 137 * MB, NoBin::TooLarge);
    let bin = in_bin(&disk);
    ours.put(&fits).unwrap();
    assert_kept(&disk, &bin);
    ours.refused(&disk, &small, MB, NoBin::Full);
    // Restoring makes room, though the card stays.
    assert!(restore(&before));
    ours.put(&small).unwrap();
    assert_eq!(listed().unwrap().len(), 2);

    // Cards that others made.
    let user = disk.user_folder();
    let huge = card(&fits, 150 * MB);
    let strange = card_of_version(3, &fits, 5);
    let small = sized("another.bin", 1);
    for (info, content, bytes, expected) in [
        ("$IUNH001.bin", "$RUNH001.BIN", &huge, NoBin::Full),
        ("$iUNH001.\u{e9}", "$rUNH001.\u{c9}", &huge, NoBin::Full),
        ("$IUNH001.bin", "$RUNH001.bin", &strange, NoBin::Unknown),
    ] {
        disk.wipe();
        fs::write(user.join(info), bytes).unwrap();
        file(user.join(content), 5);
        ours.refused(&disk, &small, MB, expected);
        // What is not known comes before what emptying the Bin would not change.
        let too_much = match expected {
            NoBin::Unknown => NoBin::Unknown,
            _ => NoBin::TooLarge,
        };
        ours.refused(&disk, &large, 137 * MB, too_much);
        remove(&user.join(content));
        ours.put(&small).unwrap();
        let entry = entry_of(disk.entries(), &small);
        assert!(restore(&entry.content) && there(&small));
    }

    disk.wipe();
    // One that can be opened where it is, but not in the Bin.
    let deep = directory(folder.join("deep"));
    let mut path = deep.clone();
    for _ in 0..130 {
        path = directory(path.join("d".repeat(250)));
    }
    let longest = 130 * 251 + 70;
    let deepest = file(path.join("f".repeat(70)), 1);
    let size = Size {
        logical: 1,
        entries: 132,
        longest,
        cloud: false,
    };
    let bin = in_bin(&disk);
    let asked = ours.platform.bin_accepts(&ours.open(&deep), &size);
    assert_eq!(asked, Err(NoBin::PathTooLong));
    let refused = ours.put(&deep).unwrap_err();
    assert_eq!(refused, RecycleError::NoBin(NoBin::PathTooLong));
    assert!(there(&deepest) && in_bin(&disk) == bin);

    // exFAT does not keep the mark.
    if has_users(&disk) {
        let (full, files) = small_folder(folder.join("cloud"));
        attributes(&small, "+O");
        ours.refused(&disk, &small, MB, NoBin::CloudOnly);
        attributes(&small, "-O");
        attributes(&files[1], "+O");
        // Whoever asks has gone through the folder first, and was told of the file that is away.
        let held = ours.open(&full);
        let mut cloud = false;
        let mut visit = |entry: &gigasift_actions::Entry<'_>| {
            cloud |= entry.state.cloud;
            ControlFlow::Continue(())
        };
        ours.platform.contents(&held, &mut visit).unwrap();
        assert!(cloud);
        assert_eq!(ours.asks(&held, 20), Err(NoBin::CloudOnly));
        drop(held);
        let refused = ours.put(&full).unwrap_err();
        assert_eq!(refused, RecycleError::NoBin(NoBin::CloudOnly));
        attributes(&files[1], "-O");
        // Marked after its folder was listed.
        let late = files[1].clone();
        at(Step::EntryListed, move || attributes(&late, "+O"));
        let refused = ours.put(&full).unwrap_err();
        assert_eq!(refused, RecycleError::NoBin(NoBin::CloudOnly));
        assert!(files.iter().all(|file| there(file)) && in_bin(&disk) == bin);
    }

    // For another user, even if it is the same one.
    let bin = in_bin(&disk);
    // SAFETY: the thread goes back to the user of the process right after.
    done(unsafe { ImpersonateSelf(SecurityImpersonation) });
    let asked = ours.asks(&ours.open(&small), MB);
    let refused = ours.platform.recycle(ours.open(&small)).map(drop);
    // SAFETY: there is nothing to keep to.
    done(unsafe { RevertToSelf() });
    assert_eq!(asked, Err(NoBin::Unknown));
    assert_eq!(refused, Err(RecycleError::NoBin(NoBin::Unknown)));
    assert!(there(&small) && in_bin(&disk) == bin);

    // Through a share of a disk without ids nothing is acted on at all.
    if has_users(&disk) {
        let letter = &disk.root.to_str().unwrap()[..1];
        let share = PathBuf::from(format!(r"\\localhost\{letter}$"));
        let folder = disk.folder();
        let real = file(folder.join("shared.bin"), MB);
        let shared = share.join(folder.strip_prefix(&disk.root).unwrap());
        let ours = Ours::new(&disk, &shared);
        ours.refused(&disk, &shared.join("shared.bin"), MB, NoBin::Unsupported);
        // It is not even held for a moment.
        let writer = OpenOptions::new().append(true).open(&real).unwrap();
        ours.refused(&disk, &shared.join("shared.bin"), MB, NoBin::Unsupported);
        drop(writer);
        assert!(there(&real));
    }
}

/// What this process takes for the settings of its user are those of another one, until this is
/// dropped. It is so for good if a thread that acted for somebody else was the first to need them.
struct OtherSettings;

impl OtherSettings {
    fn new() -> Self {
        let mut other = ptr::null_mut();
        let name = wide(".DEFAULT");
        // SAFETY: the name is null-terminated and `other` is writable.
        let error = unsafe { RegOpenKeyExW(HKEY_USERS, name.as_ptr(), 0, KEY_READ, &mut other) };
        assert_eq!(error, 0);
        // SAFETY: the key is open, and Windows keeps one of its own.
        let errors = unsafe {
            [
                RegOverridePredefKey(HKEY_CURRENT_USER, other),
                RegCloseKey(other),
            ]
        };
        assert_eq!(errors, [0, 0]);
        Self
    }
}

impl Drop for OtherSettings {
    fn drop(&mut self) {
        // SAFETY: without a key it is the one of the user again.
        unsafe { RegOverridePredefKey(HKEY_CURRENT_USER, ptr::null_mut()) };
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn the_settings_are_of_whoever_owns_the_bin() {
    let disk = Disk::new();
    let folder = disk.folder();
    let item = file(folder.join("a.txt"), 10);
    let ours = Ours::new(&disk, &folder);
    for what in ["policy", "off", "capacity"] {
        disk.reset();
        shell(&["query".into()]);
        turn_off(what);
        let _other = OtherSettings::new();
        ours.refused(&disk, &item, 10, NoBin::Disabled);
    }
    disk.reset();
    let _other = OtherSettings::new();
    ours.put(&item).unwrap();
    assert!(!there(&item));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_bin_that_is_not_sound_takes_nothing() {
    let disk = Disk::new();
    let folder = disk.folder();
    let item = file(folder.join("a.txt"), 10);
    let ours = Ours::new(&disk, &folder);
    let elsewhere = directory(folder.join("elsewhere"));
    let refused = |what: &str| {
        let was = tree_of(&item);
        assert_eq!(
            ours.asks(&ours.open(&item), 10),
            Err(NoBin::Unknown),
            "{what}"
        );
        let refused = ours.put(&item).unwrap_err();
        assert_eq!(refused, RecycleError::NoBin(NoBin::Unknown), "{what}");
        assert!(tree_of(&item) == was, "{what}");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0, "{what}");
    };
    let fresh = || {
        remove_if_there(&disk.bin());
        shell(&["query".into()]);
        disk.user_folder()
    };
    fresh();
    remove(&disk.bin());
    file(disk.bin(), 0);
    refused("a file for all");
    remove(&disk.bin());
    if has_users(&disk) {
        junction(&disk.bin(), &elsewhere);
        refused("a junction for all");
        remove(&disk.bin());
        let user = fresh();
        remove(&user);
        file(&user, 0);
        refused("a file for the user");
        remove(&user);
        junction(&user, &elsewhere);
        refused("a junction for the user");
        remove(&user);

        let user = fresh();
        let rights = access(&user);
        let list = list_of(&rights).to_owned();
        set_access(&user, &format!("{list}(A;OICI;FA;;;WD)"));
        refused("open to everybody");
        assert!(names_in(&user, "$").is_empty());
        set_access(&user, &list);
        let receipt = ours.put(&item).unwrap();
        assert!(ours.platform.open_recycled(&receipt.unwrap()).is_ok());
    }
    remove_if_there(&disk.bin());
}

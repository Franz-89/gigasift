//! `unhoard duplicates --delete` on the Bin of the virtual disk, where a person chooses the copy
//! that stays.

use super::*;

/// A folder with three copies of one content, and two of a larger one that is left alone.
struct Copies {
    folder: PathBuf,
    three: [PathBuf; 3],
    others: [PathBuf; 2],
}

impl Copies {
    fn new(disk: &Disk) -> Self {
        let folder = directory(disk.folder().join("copies"));
        let copy = |name: &str, byte: u8, length: usize| {
            let path = folder.join(name);
            fs::write(&path, vec![byte; length]).unwrap();
            make_old(&path);
            path
        };
        let three = ["a.bin", "b.bin", "c.bin"].map(|name| copy(name, 7, 3 << 20));
        let others = ["d.bin", "e.bin"].map(|name| copy(name, 9, 1 << 20));
        Self {
            folder,
            three,
            others,
        }
    }

    fn all(&self) -> Vec<&Path> {
        let all = self.three.iter().chain(&self.others);
        all.map(PathBuf::as_path).collect()
    }

    fn contents(&self) -> Vec<Vec<u8>> {
        let all = self.all().into_iter();
        all.map(|path| fs::read(path).unwrap()).collect()
    }

    /// The program asked about the three copies.
    fn asked(&self, disk: &Disk, options: &[&str]) -> (Console, String) {
        let mut all = vec!["--delete"];
        all.extend(options);
        let mut console = console(&arguments(disk, "duplicates", &[&self.folder], &all));
        let screen = console.wait_for("which copy stays?");
        (console, screen)
    }

    /// The copy of the three that the screen gives this number, and the two others.
    #[track_caller]
    fn numbered(&self, screen: &str, number: usize) -> (&Path, Vec<&Path>) {
        let start = format!("{number}  ");
        let line = screen
            .lines()
            .map(str::trim_start)
            .find(|line| line.starts_with(&start))
            .unwrap_or_else(|| panic!("no copy {number}:\n{screen}"));
        let is_it = |path: &&Path| line.contains(&path.to_str().unwrap().to_lowercase());
        let (chosen, rest): (Vec<_>, Vec<_>) = self
            .three
            .iter()
            .map(PathBuf::as_path)
            .partition(|path| is_it(path));
        assert_eq!(chosen.len(), 1, "{line}");
        (chosen[0], rest)
    }
}

/// Chooses the second copy to stay, and leaves the other group as it is.
fn choose_the_second(console: &mut Console) {
    console.type_line("2");
    console.wait_for("which copy stays?");
    console.type_line("");
}

fn moved(names: &[&Path]) -> Vec<[String; 4]> {
    let entry = |path: &&Path| {
        let name = path.file_name().unwrap().to_str().unwrap();
        [name, "recycle", "in_bin", ""].map(str::to_owned)
    };
    let mut entries: Vec<_> = names.iter().map(entry).collect();
    entries.sort();
    entries
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn the_chosen_copy_stays_and_the_others_go_to_the_bin() {
    let disk = disk();
    let copies = Copies::new(&disk);
    let before = copies.contents();
    let (mut console, screen) = copies.asked(&disk, &[]);
    let (chosen, going) = copies.numbered(&screen, 2);
    choose_the_second(&mut console);
    console.wait_for("type yes");
    // Nothing goes before the answer.
    assert!(copies.contents() == before);
    assert!(originals(&disk).is_empty());

    console.type_line("yes");

    let (code, screen) = console.end();

    assert_eq!(code, 0, "{screen}");
    assert!(going.iter().all(|path| !there(path)), "{screen}");
    assert_eq!(fs::read(chosen).unwrap(), vec![7; 3 << 20]);
    for other in &copies.others {
        assert_eq!(fs::read(other).unwrap(), vec![9; 1 << 20]);
    }
    assert_eq!(originals(&disk), names(&going));
    assert_eq!(logged(&copies.folder), moved(&going));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_yes_typed_before_the_question_moves_nothing() {
    let disk = disk();
    let copies = Copies::new(&disk);
    let before = copies.contents();
    let (mut console, _) = copies.asked(&disk, &[]);
    choose_the_second(&mut console);
    console.type_ahead("yes");
    console.wait_for("type yes");

    assert!(console.still_runs());
    assert!(copies.contents() == before);
    assert!(originals(&disk).is_empty());
    console.type_line("no");

    let (code, screen) = console.end();

    assert_eq!(code, 4, "{screen}");
    assert!(copies.contents() == before);
    assert_eq!(logged(&copies.folder), entries(&[]));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn permanently_frees_the_copies_that_went_and_not_the_chosen_one() {
    let disk = disk();
    let copies = Copies::new(&disk);
    let (mut console, screen) = copies.asked(&disk, &["--permanently"]);
    let (chosen, going) = copies.numbered(&screen, 2);
    choose_the_second(&mut console);
    console.wait_for("type yes");
    console.type_line("yes");
    // Without lasting ids nothing is found again in the Bin, so nothing is asked about it.
    let found = has_users(&disk);
    if found {
        console.wait_for("type delete forever");
        console.type_line("delete forever");
    }

    let (code, screen) = console.end();

    assert_eq!(code, if found { 0 } else { 3 }, "{screen}");
    assert_eq!(fs::read(chosen).unwrap(), vec![7; 3 << 20]);
    assert!(copies.others.iter().all(|path| there(path)));
    assert!(going.iter().all(|path| !there(path)), "{screen}");
    let left = if found { Vec::new() } else { names(&going) };
    assert_eq!(originals(&disk), left);
    let mut log = moved(&going);
    if found {
        for path in &going {
            let name = path.file_name().unwrap().to_str().unwrap();
            log.push([name, "delete_from_bin", "deleted", ""].map(str::to_owned));
        }
    } else {
        assert!(!screen.contains("delete forever"), "{screen}");
        assert!(screen.contains("Stays in the Recycle Bin"), "{screen}");
    }
    log.sort();
    assert_eq!(logged(&copies.folder), log);
}

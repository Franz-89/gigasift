use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::tree::{Tree, TreeBuilder};

use super::*;

/// A system where nothing happens but what it is told.
pub(super) struct Fake {
    pub start: Result<(), UninstallError>,
    pub waited: Waited,
    pub no_log: bool,
    pub started: Vec<String>,
    pub begun: Vec<String>,
    pub ended: Vec<String>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            start: Ok(()),
            waited: Waited::Gone,
            no_log: false,
            started: Vec::new(),
            begun: Vec::new(),
            ended: Vec::new(),
        }
    }
}

impl Programs for Fake {
    fn list(&mut self, _: &Progress) -> Result<Vec<Program>, HostError> {
        Ok(Vec::new())
    }

    fn measure(&mut self, _: &[Program], _: &Progress) -> Option<Vec<Space>> {
        Some(Vec::new())
    }

    fn start(&mut self, id: &ProgramId) -> Result<(), UninstallError> {
        self.started.push(id.key().to_owned());
        self.start.clone()
    }

    fn wait(&mut self, _: &ProgramId, _: &Progress) -> Waited {
        self.waited.clone()
    }

    fn local_date(&self, _: i64) -> Option<LocalDateTime> {
        None
    }

    fn log_start(&mut self, listed: &ListedProgram) -> Result<Ticket, String> {
        if self.no_log {
            return Err("held".into());
        }
        self.begun.push(listed.program.name.clone());
        Ok(Ticket(1))
    }

    fn log_end(&mut self, _: Ticket, ending: &Ending) -> Result<(), String> {
        self.ended.push(format!("{ending:?}"));
        Ok(())
    }

    fn left_behind(&mut self, _: &Program, _: &[Program]) -> Option<Vec<String>> {
        Some(vec!["left".into()])
    }
}

pub(super) fn program(name: &str) -> Program {
    Program {
        id: ProgramId::new(name.to_owned(), 0),
        name: name.to_owned(),
        publisher: None,
        version: None,
        folder: None,
        declared: None,
        installed: None,
        last_used: None,
        kind: ProgramKind::Program,
        removal: RemovalWay::Own,
    }
}

#[test]
fn programs_sort_by_space_use_date_and_name() {
    let listed = |name: &str, publisher: Option<&str>, space, last_used, installed| {
        let program = Program {
            publisher: publisher.map(str::to_owned),
            last_used,
            installed,
            ..program(name)
        };
        ListedProgram::new(program, space)
    };
    let mut programs = vec![
        listed("kite", None, Space::Unknown, None, Some(30)),
        listed("Lantern", Some("b"), Space::Declared(20), Some(5), None),
        listed("Atelier", Some("C"), Space::Measured(10), Some(9), Some(10)),
        listed("harbour", Some("A"), Space::Measured(20), None, Some(20)),
    ];
    let mut order = |column, descending| {
        sort_programs(&mut programs, ProgramOrder { column, descending });
        let names = programs.iter().map(|listed| listed.program.name.as_str());
        names.collect::<Vec<_>>().join(" ")
    };
    use ProgramColumn as By;
    assert_eq!(order(By::Space, true), "harbour Lantern Atelier kite");
    assert_eq!(order(By::Space, false), "Atelier harbour Lantern kite");
    assert_eq!(order(By::LastUsed, false), "Lantern Atelier harbour kite");
    assert_eq!(order(By::LastUsed, true), "Atelier Lantern harbour kite");
    assert_eq!(order(By::Installed, false), "Atelier harbour kite Lantern");
    assert_eq!(order(By::Installed, true), "kite harbour Atelier Lantern");
    assert_eq!(order(By::Publisher, false), "harbour Lantern Atelier kite");
    assert_eq!(order(By::Publisher, true), "Atelier Lantern harbour kite");
    assert_eq!(order(By::Name, false), "Atelier harbour kite Lantern");
    assert_eq!(order(By::Name, true), "Lantern kite harbour Atelier");
}

#[test]
fn hidden_characters_in_a_program_name_are_shown() {
    let listed = ListedProgram::new(
        Program {
            publisher: Some("North\u{202e}Pier".into()),
            version: Some("  ".into()),
            ..program(" Paper\u{7}Atelier ")
        },
        Space::Unknown,
    );
    assert_eq!(listed.program.name, printable("Paper\u{7}Atelier"));
    assert!(!listed.program.name.contains('\u{7}'));
    assert!(!listed.program.publisher.unwrap().contains('\u{202e}'));
    assert_eq!(listed.program.version, None);
}

fn tree(root: &str, entries: &[(u64, u64, &str, u64)]) -> Tree {
    let mut builder = TreeBuilder::new(1, root.as_bytes());
    for &(file_id, parent_id, name, allocated) in entries {
        builder.add(&Record {
            file_id,
            // Only what takes space is a file here.
            flags: if allocated == 0 {
                Flags::DIRECTORY
            } else {
                Flags::default()
            },
            logical: allocated,
            allocated,
            modified: 0,
            links: &[Link {
                parent_id,
                name: name.as_bytes(),
            }],
        });
    }
    builder.finish()
}

fn at(names: &[&str]) -> Option<String> {
    Some(names.join(std::path::MAIN_SEPARATOR_STR))
}

#[test]
fn a_shared_folder_belongs_to_nobody() {
    let tree = tree(
        "disk",
        &[
            (2, 1, "suite", 0),
            (3, 2, "own", 10),
            (4, 2, "inner", 0),
            (5, 4, "file", 30),
            (6, 1, "both", 0),
            (7, 6, "file", 5),
        ],
    );
    let programs = [
        Program {
            folder: at(&["disk", "suite"]),
            ..program("Suite")
        },
        Program {
            folder: at(&["disk", "suite", "inner"]),
            ..program("Inner")
        },
        Program {
            folder: at(&["disk", "both"]),
            declared: Some(4),
            ..program("One")
        },
        Program {
            folder: at(&["disk", "both"]),
            ..program("Other")
        },
    ];
    assert_eq!(
        measure(&programs, &tree),
        [
            Space::Measured(10),
            Space::Measured(30),
            Space::Declared(4),
            Space::Unknown
        ]
    );
}

#[test]
fn a_program_on_another_drive_keeps_its_declared_size() {
    let tree = tree("disk", &[(2, 1, "app", 0), (3, 2, "file", 7)]);
    let declared = |folder| Program {
        folder,
        declared: Some(9),
        ..program("Kite")
    };
    let programs = [
        declared(at(&["elsewhere", "app"])),
        declared(at(&["disk", "gone"])),
        // All that was scanned, and a folder around it.
        declared(at(&["disk"])),
        declared(None),
        declared(at(&["disk", "app"])),
    ];
    let mut expected = vec![Space::Declared(9); 4];
    expected.push(Space::Measured(7));
    assert_eq!(measure(&programs, &tree), expected);
}

//! Programs that do not exist. Nothing is read from the system, and nothing is started.

use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gigasift_actions::{Ending, Ticket};
use gigasift_app::host::{HostError, LocalDateTime};
use gigasift_app::programs::{
    ListedProgram, Program, ProgramId, ProgramKind, Programs, RemovalWay, Space, UninstallError,
    Waited,
};
use gigasift_core::{
    record::{Flags, Link, Record},
    scan::Progress,
    tree::TreeBuilder,
};

const DAY: i64 = 86_400;
const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// What a program leaves in its folder and in the one of its data.
const LEFT: [(&str, u64); 2] = [("Programs", 300 * MIB), ("Data", 40 * MIB)];

/// Puts what a program leaves where the demo says that it is. The root has to be `V:`.
pub fn add_items(builder: &mut TreeBuilder) {
    let mut add = |file_id, parent_id, name: &str, size, flags| {
        builder.add(&Record {
            file_id,
            links: &[Link {
                parent_id,
                name: name.as_bytes(),
            }],
            logical: size,
            allocated: size,
            modified: 1_650_000_000,
            flags,
        });
    };
    for (id, (parent, size)) in (950_000..).step_by(10).zip(LEFT) {
        add(id, 1, parent, 0, Flags::DIRECTORY);
        add(id + 1, id, "Paper Atelier", 0, Flags::DIRECTORY);
        add(id + 2, id + 1, "Sketchbook.dat", size, Flags::default());
    }
    let viewer = (2 * GIB) + 200 * MIB;
    add(950_020, 950_000, "Lantern Viewer", 0, Flags::DIRECTORY);
    add(950_021, 950_020, "Lanterns.pak", viewer, Flags::default());
    let studio = (8 * GIB) + 100 * MIB;
    add(950_030, 950_000, "Harbour Studio", 0, Flags::DIRECTORY);
    add(950_031, 950_030, "Harbours.pak", studio, Flags::default());
}

pub struct Demo {
    /// How long the list, the measures and a removal take, each.
    pub step: Duration,
    /// Those that were removed.
    gone: Vec<String>,
}

impl Demo {
    pub fn new(step: Duration) -> Self {
        Self {
            step,
            gone: Vec::new(),
        }
    }

    /// Returns whether it was stopped.
    fn pause(&self, stop: &Progress) -> bool {
        let mut left = self.step;
        while !left.is_zero() && !stop.is_cancelled() {
            let now = left.min(Duration::from_millis(20));
            thread::sleep(now);
            left -= now;
        }
        stop.is_cancelled()
    }
}

/// The name, who makes it, how large it is and how many days ago it was used and installed.
type Made = (&'static str, &'static str, u64, Option<i64>, Option<i64>);

const MADE: [Made; 12] = [
    // Leaves two folders behind.
    (
        "Paper Atelier",
        "Kite Works",
        12 * GIB,
        Some(212),
        Some(410),
    ),
    // Its uninstaller is closed, and the program stays.
    (
        "Lantern Viewer",
        "Kite Works",
        2 * GIB + 200 * MIB,
        Some(134),
        Some(320),
    ),
    // How to start its uninstaller is not clear.
    (
        "Harbour Studio",
        "North Pier",
        8 * GIB + 100 * MIB,
        None,
        None,
    ),
    ("Weather Kites", "", 900 * MIB, Some(1), Some(230)),
    ("Tide Tables", "North Pier", 310 * MIB, Some(12), Some(95)),
    // Changes after it is listed.
    (
        "Field Recorder",
        "Moss and Fern",
        640 * MIB,
        Some(40),
        Some(64),
    ),
    (
        "Shared Kite Runtime",
        "Kite Works",
        220 * MIB,
        None,
        Some(410),
    ),
    (
        "Orchard Planner",
        "Moss and Fern",
        410 * MIB,
        None,
        Some(700),
    ),
    (
        "Sailing Almanac",
        "North Pier",
        180 * MIB,
        Some(3),
        Some(500),
    ),
    (
        "Clay Modeller for very large and detailed garden sculptures",
        "Moss and Fern Garden Workshops",
        75 * MIB,
        Some(8),
        Some(18),
    ),
    ("Station Clock", "Kite Works", 12 * MIB, Some(2), Some(900)),
    ("Tea Timer", "", 0, None, None),
];

fn made(&(name, publisher, bytes, used, installed): &Made, now: i64) -> Program {
    let ago = |days: Option<i64>| days.map(|days| now - days * DAY);
    Program {
        id: ProgramId::new(name.into(), 1),
        name: name.into(),
        publisher: (!publisher.is_empty()).then(|| publisher.into()),
        version: Some("4.2.1".into()),
        folder: (bytes > 0 && name != "Weather Kites").then(|| format!(r"V:\Programs\{name}")),
        declared: (bytes > 0).then_some(bytes),
        installed: ago(installed),
        last_used: ago(used),
        kind: match name {
            "Tide Tables" => ProgramKind::StoreApp,
            "Shared Kite Runtime" => ProgramKind::Component,
            _ => ProgramKind::Program,
        },
        removal: match name {
            "Tide Tables" => RemovalWay::System,
            "Harbour Studio" => RemovalWay::SettingsOnly,
            _ => RemovalWay::Own,
        },
    }
}

impl Programs for Demo {
    fn list(&mut self, progress: &Progress) -> Result<Vec<Program>, HostError> {
        if self.pause(progress) {
            return Err(HostError::Cancelled);
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let there = |made: &&Made| !self.gone.iter().any(|gone| gone == made.0);
        let there = MADE.iter().filter(there);
        Ok(there.map(|it| made(it, now.as_secs() as i64)).collect())
    }

    fn measure(&mut self, programs: &[Program], progress: &Progress) -> Option<Vec<Space>> {
        let space = |program: &Program| match (&program.folder, program.declared) {
            (Some(_), _) if self.gone.contains(&program.name) => Space::Measured(LEFT[0].1),
            (Some(_), Some(bytes)) => Space::Measured(bytes),
            (None, Some(bytes)) => Space::Declared(bytes),
            _ => Space::Unknown,
        };
        (!self.pause(progress)).then(|| programs.iter().map(space).collect())
    }

    /// The day in the calendar of today, without the clock changes.
    fn local_date(&self, unix_seconds: i64) -> Option<LocalDateTime> {
        let days = unix_seconds.div_euclid(DAY) + 719_468;
        let era = days.div_euclid(146_097);
        let of_era = days.rem_euclid(146_097);
        let year = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
        let of_year = of_era - (365 * year + year / 4 - year / 100);
        let month = (5 * of_year + 2) / 153;
        let day = of_year - (153 * month + 2) / 5 + 1;
        let month = if month < 10 { month + 3 } else { month - 9 };
        Some(LocalDateTime {
            year: (year + era * 400 + i64::from(month <= 2)) as _,
            month: month as _,
            day: day as _,
            hour: 9,
            minute: 30,
        })
    }

    fn start(&mut self, id: &ProgramId) -> Result<(), UninstallError> {
        match id.key() {
            "Field Recorder" => Err(UninstallError::Changed),
            _ => Ok(()),
        }
    }

    fn wait(&mut self, id: &ProgramId, stop: &Progress) -> Waited {
        if id.key() == "Lantern Viewer" {
            while !stop.is_cancelled() {
                thread::sleep(Duration::from_millis(5));
            }
        }
        if self.pause(stop) {
            return Waited::StillThere;
        }
        self.gone.push(id.key().to_owned());
        Waited::Gone
    }

    fn log_start(&mut self, _: &ListedProgram) -> Result<Ticket, String> {
        Ok(Ticket(1))
    }

    fn log_end(&mut self, _: Ticket, _: &Ending) -> Result<(), String> {
        Ok(())
    }

    fn left_behind(&mut self, program: &Program, _: &[Program]) -> Option<Vec<String>> {
        let left = LEFT.map(|(parent, _)| format!(r"V:\{parent}\{}", program.name));
        Some(if program.name == "Paper Atelier" {
            left.into()
        } else {
            Vec::new()
        })
    }
}

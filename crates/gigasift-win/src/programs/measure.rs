//! The space of the programs where no scan is there: only their folders are scanned.

use std::path::Path;

use gigasift_app::programs::{Program, Space, measure_with};
use gigasift_core::scan::{Progress, Scanner};

use crate::volume::volume_of;
use crate::walk::{WalkScanner, default_threads};

/// In the same order, or `None` if `progress` was cancelled. A folder that cannot be read leaves
/// the size that the program says.
pub fn measure_folders(programs: &[Program], progress: &Progress) -> Option<Vec<Space>> {
    let spaces = measure_with(programs, |folder| {
        if progress.is_cancelled() {
            return None;
        }
        let folder = Path::new(folder);
        let scanner = WalkScanner {
            root: folder.to_path_buf(),
            threads: volume_of(folder).map_or(1, |volume| default_threads(&volume)),
        };
        let tree = scanner.scan(progress).ok()?.tree;
        Some(tree.totals(tree.root()).allocated)
    });
    (!progress.is_cancelled()).then_some(spaces)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gigasift_app::programs::{ProgramId, ProgramKind, RemovalWay};

    use super::*;

    fn program(folder: &Path) -> Program {
        Program {
            id: ProgramId::new(String::new(), 0),
            name: "Kite".into(),
            publisher: None,
            version: None,
            folder: folder.to_str().map(str::to_owned),
            declared: Some(7),
            installed: None,
            last_used: None,
            kind: ProgramKind::Program,
            removal: RemovalWay::Own,
        }
    }

    #[test]
    fn only_the_folders_of_the_programs_are_measured() {
        let folder = tempfile::tempdir().unwrap();
        let [outer, inner] = [r"kite", r"kite\plugin"].map(|name| folder.path().join(name));
        fs::create_dir_all(&inner).unwrap();
        fs::write(outer.join("a"), vec![1; 300_000]).unwrap();
        fs::write(inner.join("b"), vec![1; 100_000]).unwrap();
        fs::write(folder.path().join("other"), vec![1; 900_000]).unwrap();
        let programs = [&outer, &inner, &folder.path().join("gone")].map(|path| program(path));

        let spaces = measure_folders(&programs, &Progress::default()).unwrap();

        let [Space::Measured(outer), Space::Measured(inner), gone] = spaces[..] else {
            panic!("{spaces:?}");
        };
        assert!((300_000..400_000).contains(&outer), "{outer}");
        assert!((100_000..200_000).contains(&inner), "{inner}");
        assert_eq!(gone, Space::Declared(7));

        let cancelled = Progress::default();
        cancelled.cancel();
        assert_eq!(measure_folders(&programs, &cancelled), None);
    }
}

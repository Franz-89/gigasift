//! What a program leaves behind once it is removed.

use super::Program;
use super::size::is_inside;

/// Folders with these names hold the data of many programs.
const GENERAL: [&str; 4] = ["Microsoft", "Packages", "Programs", "Temp"];

/// The folders that were of `program` alone and are still there. `others` are the programs that are
/// installed now, and `find` gives the real path of a folder by where it is and its name, in any
/// case, unless it is a link. Nothing here says that they are of no use: they can hold what the
/// user made.
pub fn leftovers(
    program: &Program,
    others: &[Program],
    data_folders: &[String],
    mut find: impl FnMut(&str, &str) -> Option<String>,
) -> Vec<String> {
    let used = |path: &str| {
        let folders = others.iter().filter_map(|other| other.folder.as_deref());
        folders
            .into_iter()
            .any(|other| other == path || is_inside(other, path) || is_inside(path, other))
    };
    let mut found = Vec::new();
    let own = program.folder.as_deref();
    if let Some((parent, name)) = own.and_then(|own| own.rsplit_once(std::path::MAIN_SEPARATOR)) {
        found.extend(find(parent, name));
    }
    let name = program.name.trim();
    if is_own_name(name, program, others) {
        for folder in data_folders {
            found.extend(find(folder, name));
        }
    }
    let mut kept: Vec<String> = Vec::new();
    for path in found {
        let listed = kept
            .iter()
            .any(|other| *other == path || is_inside(&path, other));
        if !used(&path) && !listed {
            kept.push(path);
        }
    }
    kept
}

/// Whether a folder with this name can only be of the program: not of who made it, nor of another.
fn is_own_name(name: &str, program: &Program, others: &[Program]) -> bool {
    let same = |other: &str| other.trim().to_lowercase() == name.to_lowercase();
    let one_name = !name.is_empty()
        && !name.chars().all(|letter| letter == '.')
        && !name.contains(['/', '\\', ':'])
        && !name.contains(char::is_control);
    let everyone = || others.iter().chain([program]);
    one_name
        && !GENERAL.iter().any(|general| same(general))
        && !everyone().any(|other| other.publisher.as_deref().is_some_and(same))
        && !others.iter().any(|other| same(&other.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::programs::tests::program;

    fn path(names: &[&str]) -> String {
        names.join(std::path::MAIN_SEPARATOR_STR)
    }

    /// Of a program in `apps/Kite`, where all of `there` are folders.
    fn left(program: &Program, others: &[Program], there: &[&[&str]]) -> Vec<String> {
        let data = ["local", "roaming"].map(str::to_owned);
        leftovers(program, others, &data, |parent, name| {
            let wanted = path(&[parent, name]).to_lowercase();
            let mut there = there.iter().map(|names| path(names));
            there.find(|path| path.to_lowercase() == wanted)
        })
    }

    fn kite() -> Program {
        Program {
            folder: Some(path(&["apps", "Kite"])),
            publisher: Some("Kite Works".into()),
            ..program("Paper Kite")
        }
    }

    #[test]
    fn its_folder_and_the_data_with_its_name_are_proposed() {
        let there: [&[&str]; 5] = [
            &["apps", "Kite"],
            &["local", "paper kite"],
            &["local", "Paper Kite 2"],
            &["local", "Kite Works"],
            &["roaming", "Paper Kite"],
        ];
        assert_eq!(
            left(&kite(), &[], &there),
            [
                path(&["apps", "Kite"]),
                path(&["local", "paper kite"]),
                path(&["roaming", "Paper Kite"])
            ]
        );
        assert!(left(&kite(), &[], &[]).is_empty());
    }

    #[test]
    fn what_another_program_uses_is_not_proposed() {
        let there: [&[&str]; 2] = [&["apps", "Kite"], &["local", "Paper Kite"]];
        let other = |folder: &[&str]| Program {
            folder: Some(path(folder)),
            ..program("Other")
        };
        for folder in [
            &["apps", "Kite"][..],
            &["apps", "Kite", "plugin"],
            &["apps"],
        ] {
            let data = [path(&["local", "Paper Kite"])];
            assert_eq!(left(&kite(), &[other(folder)], &there), data, "{folder:?}");
        }
        // As long as another version of it is there.
        let same = program("paper kite");
        assert_eq!(left(&kite(), &[same], &there), [path(&["apps", "Kite"])]);
        let data = other(&["local", "Paper Kite", "app"]);
        assert_eq!(left(&kite(), &[data], &there), [path(&["apps", "Kite"])]);
    }

    #[test]
    fn the_folder_of_who_made_it_is_not_proposed() {
        let named = |name: &str, publisher: &str| Program {
            publisher: Some(publisher.into()),
            ..program(name)
        };
        let there: [&[&str]; 2] = [&["local", "Kite Works"], &["local", "Microsoft"]];
        let own = named("Kite Works", "kite works");
        assert!(left(&own, &[], &there).is_empty());
        let others = [named("Other", "Kite Works")];
        assert!(left(&named("Kite Works", "North"), &others, &there).is_empty());
        assert!(left(&named("Microsoft", "North"), &[], &there).is_empty());
    }

    #[test]
    fn a_name_that_leads_elsewhere_is_not_looked_for() {
        for name in ["", "..", r"a\b", "a/b", "c:", "a\u{0}"] {
            let data = ["local".to_owned()];
            let found = leftovers(&program(name), &[], &data, |_, _| panic!("{name:?}"));
            assert!(found.is_empty());
        }
    }
}

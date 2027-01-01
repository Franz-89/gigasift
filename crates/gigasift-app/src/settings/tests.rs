use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::tree::TreeBuilder;

use super::*;

fn changed() -> Settings {
    let mut settings = Settings::default();
    settings.change(SettingChange::Theme(Theme::Dark));
    settings.change(SettingChange::AskForRights(false));
    for (amount, step) in Amount::ALL.into_iter().zip(1..) {
        settings.change(SettingChange::Amount(amount, amount.initial() + step));
    }
    for path in ["C:\\Café \"a\"", "C:\\b"] {
        settings.change(SettingChange::Ignore(path.into()));
    }
    settings
}

/// A path written with `/`, as this system writes it.
fn here(path: &str) -> String {
    path.replace('/', std::path::MAIN_SEPARATOR_STR)
}

fn tree(root: &str) -> Tree {
    let mut builder = TreeBuilder::new(1, here(root).as_bytes());
    let entries: [(u64, u64, &[u8]); 7] = [
        (2, 1, b"a"),
        (3, 2, b"b"),
        (4, 3, b"c"),
        (5, 1, b"ab"),
        (6, 1, b"twice"),
        (7, 1, b"twice"),
        (8, 1, b"\xed\xa0\x80"),
    ];
    for (file_id, parent_id, name) in entries {
        builder.add(&Record {
            file_id,
            links: &[Link { parent_id, name }],
            flags: if file_id == 4 {
                Flags::default()
            } else {
                Flags::DIRECTORY
            },
            logical: 0,
            allocated: 0,
            modified: 0,
        });
    }
    builder.finish()
}

#[test]
fn an_ignored_path_is_found_again_in_any_scan_around_it() {
    for root in ["T:/", "T:/x"] {
        let tree = tree(root);
        for id in [2, 3, 4, 5] {
            let node = tree.nodes_of(id)[0];
            let path = path_of(&tree, node).unwrap();
            assert!(path.starts_with(&here(root)));
            assert_eq!(ignored::nodes_at(&tree, &path), [node], "{path}");
        }
        let twice = path_of(&tree, tree.nodes_of(6)[0]).unwrap();
        assert_eq!(ignored::nodes_at(&tree, &twice).len(), 2);
        assert_eq!(path_of(&tree, tree.nodes_of(8)[0]), None, "not text");
    }
    let tree = tree("T:/x");
    for around in ["T:/", "T:/x"] {
        assert_eq!(ignored::nodes_at(&tree, &here(around)), [tree.root()]);
    }
    for elsewhere in [
        "",
        "T:",
        "U:/x/a",
        "T:/xa",
        "T:/x/A",
        "T:/x/a/",
        "T:/x/a/gone",
        "T:/x//a",
    ] {
        let found = ignored::nodes_at(&tree, &here(elsewhere));
        // A drive without its root is above everything in it.
        let expected: &[_] = if elsewhere == "T:" {
            &[tree.root()]
        } else {
            &[]
        };
        assert_eq!(found, expected, "{elsewhere}");
    }
}

#[test]
fn only_so_many_items_are_ignored_and_each_once() {
    let mut settings = Settings::default();
    for number in (0..MOST_IGNORED + 5).chain(0..3) {
        settings.change(SettingChange::Ignore(number.to_string()));
    }
    assert_eq!(settings.ignored().len(), MOST_IGNORED);
    settings.change(SettingChange::StopIgnoring("0".into()));
    assert_eq!(settings.ignored()[0], "1");
    assert_eq!(settings.ignored().len(), MOST_IGNORED - 1);
    // The initial values say nothing of what is ignored.
    settings.change(SettingChange::Reset);
    assert_eq!(settings.ignored().len(), MOST_IGNORED - 1);
}

#[test]
fn the_rules_get_the_chosen_thresholds_and_no_other_changes() {
    assert_eq!(Settings::default().thresholds(), Thresholds::default());
    let rules = changed().thresholds();
    let initial = Thresholds::default();
    assert_eq!(rules.large_file_days, initial.large_file_days + 3);
    assert_eq!(rules.still_folder_bytes, initial.still_folder_bytes + 8);
    assert_eq!(rules.temp_safe_days, initial.temp_safe_days);
}

#[test]
fn saved_settings_come_back() {
    for settings in [Settings::default(), changed()] {
        let text = settings.to_json();
        assert_eq!(Settings::from_json(text.as_bytes()), Ok(settings));
    }
    for (amount, step) in Amount::ALL.into_iter().zip(1..) {
        assert_eq!(changed().amount(amount), amount.initial() + step);
    }
}

#[test]
fn initial_amounts_are_within_their_limits() {
    for amount in Amount::ALL {
        assert!(amount.limits().contains(&amount.initial()), "{amount:?}");
    }
}

#[test]
fn a_wrong_value_costs_only_itself() {
    let text = changed().to_json();
    let mut values: Map<String, Value> = serde_json::from_str(&text).unwrap();
    values.insert("theme".into(), json!("purple"));
    values.insert("ask_for_rights".into(), json!("yes"));
    values.insert("large_file_days".into(), json!(-1));
    values.insert("large_file_bytes".into(), json!(1));
    values.insert("still_folder_days".into(), json!(1e99));
    // One day less would make more things safe.
    values.insert("project_still_days".into(), json!(29));
    values.insert("ignored".into(), json!([1, "C:\\b", null]));
    values.remove("installer_days");
    values.insert("unknown".into(), json!({"a": []}));
    let text = Value::Object(values).to_string();

    let mut expected = changed();
    expected.theme = Theme::System;
    expected.ask_for_rights = true;
    expected.ignored = vec!["C:\\b".into()];
    for amount in [
        Amount::LargeFileDays,
        Amount::LargeFileSize,
        Amount::StillFolderDays,
        Amount::ProjectDays,
        Amount::InstallerDays,
    ] {
        expected.change(SettingChange::Amount(amount, amount.initial()));
    }
    assert_eq!(Settings::from_json(text.as_bytes()), Ok(expected));
}

#[test]
fn what_is_not_of_this_version_is_unusable() {
    let whole = changed().to_json();
    let newer = whole.replace("\"version\": 1", "\"version\": 2");
    assert_ne!(newer, whole);
    let cut = &whole[..whole.len() / 2];
    for text in ["", "{}", "[]", "null", "\0\0\0\0", cut, newer.as_str()] {
        assert_eq!(
            Settings::from_json(text.as_bytes()),
            Err(Unusable),
            "{text}"
        );
    }
}

#[test]
fn an_amount_stays_within_its_limits() {
    let mut settings = Settings::default();
    for amount in Amount::ALL {
        settings.change(SettingChange::Amount(amount, 0));
        assert_eq!(settings.amount(amount), *amount.limits().start());
        settings.change(SettingChange::Amount(amount, u64::MAX));
        assert_eq!(settings.amount(amount), *amount.limits().end());
    }
    settings.change(SettingChange::Reset);
    assert_eq!(settings, Settings::default());
}

#[test]
fn steps_go_through_round_values_within_the_limits() {
    for amount in Amount::ALL {
        let limits = amount.limits();
        let mut value = amount.initial();
        while let Some(less) = amount.step(value, false) {
            assert!(less < value && limits.contains(&less), "{amount:?} {less}");
            value = less;
        }
        let mut steps = 0;
        let mut met = value == amount.initial();
        while let Some(more) = amount.step(value, true) {
            assert!(more > value && limits.contains(&more), "{amount:?} {more}");
            value = more;
            steps += 1;
            met |= value == amount.initial();
        }
        assert!(met && steps > 5, "{amount:?}");
    }
    // From a value written by hand to the nearest round one.
    assert_eq!(Amount::LargeFileDays.step(100, true), Some(120));
    assert_eq!(Amount::LargeFileDays.step(100, false), Some(90));
    assert_eq!(Amount::ProjectDays.step(30, false), None);
}

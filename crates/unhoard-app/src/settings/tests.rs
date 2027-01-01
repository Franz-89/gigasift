use super::*;

fn changed() -> Settings {
    let mut settings = Settings::default();
    settings.change(SettingChange::Theme(Theme::Dark));
    settings.change(SettingChange::AskForRights(false));
    for (amount, step) in Amount::ALL.into_iter().zip(1..) {
        settings.change(SettingChange::Amount(amount, amount.initial() + step));
    }
    settings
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
    values.remove("installer_days");
    values.insert("unknown".into(), json!({"a": []}));
    let text = Value::Object(values).to_string();

    let mut expected = changed();
    expected.theme = Theme::System;
    expected.ask_for_rights = true;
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

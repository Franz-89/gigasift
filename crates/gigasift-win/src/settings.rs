//! The file with the settings of the window.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use gigasift_app::settings::{Settings, SettingsStore, Unusable};

use crate::store::{open_private, replace_private};

const NAME: &str = "settings.json";
/// Where a file that could not be used is kept.
const ASIDE: &str = "settings-unusable.json";
/// The most a file may take, when read.
const LIMIT: u64 = 16 << 20;

/// As private as the saved scans: the program that reads it may run elevated.
pub struct SettingsFile {
    dir: PathBuf,
    /// Whether what is there can be replaced without keeping it.
    sound: bool,
}

impl SettingsFile {
    /// The folder above `dir` is taken to be the program's own too.
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, sound: false }
    }

    /// `%LOCALAPPDATA%\Gigasift\settings`; `None` if Windows does not say where that is.
    pub fn for_user() -> Option<Self> {
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        local
            .is_absolute()
            .then(|| Self::new(local.join("Gigasift").join("settings")))
    }

    fn read(&self) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        open_private(&self.dir, NAME)?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    }

    fn put_aside(&self) -> io::Result<()> {
        match open_private(&self.dir, NAME) {
            Ok(mut old) => {
                replace_private(&self.dir, ASIDE, |file| io::copy(&mut old, file).map(drop))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

impl SettingsStore for SettingsFile {
    fn load(&mut self) -> Result<Settings, Unusable> {
        let loaded = match self.read() {
            Ok(bytes) => Settings::from_json(&bytes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(_) => Err(Unusable),
        };
        self.sound = loaded.is_ok();
        loaded
    }

    fn save(&mut self, settings: &Settings) -> io::Result<()> {
        if !self.sound {
            self.put_aside()?;
        }
        replace_private(&self.dir, NAME, |file| {
            file.write_all(settings.to_json().as_bytes())
        })?;
        self.sound = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::time::{Duration, SystemTime};

    use gigasift_app::settings::{SettingChange, Theme};

    use super::*;

    fn dark() -> Settings {
        let mut settings = Settings::default();
        settings.change(SettingChange::Theme(Theme::Dark));
        settings
    }

    /// A file at its place, and the folder that holds everything.
    fn saved() -> (tempfile::TempDir, SettingsFile) {
        let folder = tempfile::tempdir().unwrap();
        let mut file = SettingsFile::new(folder.path().join("Gigasift").join("settings"));
        assert_eq!(file.load(), Ok(Settings::default()), "nothing saved yet");
        assert!(!file.dir.exists(), "reading makes nothing");
        file.save(&dark()).unwrap();
        (folder, file)
    }

    fn names(file: &SettingsFile) -> Vec<String> {
        let entries = fs::read_dir(&file.dir).unwrap();
        let mut names: Vec<_> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn settings_are_read_again_and_nothing_else_is_left() {
        let (_folder, mut file) = saved();
        assert_eq!(SettingsFile::new(file.dir.clone()).load(), Ok(dark()));
        file.save(&Settings::default()).unwrap();
        assert_eq!(
            SettingsFile::new(file.dir.clone()).load(),
            Ok(Settings::default())
        );
        assert_eq!(names(&file), [NAME]);
    }

    #[test]
    fn a_save_that_stops_halfway_keeps_the_old_settings() {
        let (_folder, mut file) = saved();
        let result = replace_private(&file.dir, NAME, |file| {
            file.write_all(b"{\"version\": 1, ")?;
            Err(io::Error::from(io::ErrorKind::StorageFull))
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert_eq!(file.load(), Ok(dark()));
        assert_eq!(names(&file), [NAME]);
    }

    #[test]
    fn what_a_crash_left_behind_is_removed_later() {
        let (_folder, mut file) = saved();
        let two_days_ago = SystemTime::now() - Duration::from_secs(2 * 24 * 60 * 60);
        for name in [NAME, ASIDE] {
            let left = File::create(file.dir.join(format!("{name}.12-34-0.tmp"))).unwrap();
            left.set_modified(two_days_ago).unwrap();
        }
        file.save(&dark()).unwrap();
        assert_eq!(names(&file), [NAME]);
    }

    #[test]
    fn an_unusable_file_is_kept_aside_at_the_first_save() {
        for content in ["{\"version\": 1, \"the", "{\"version\": 2}"] {
            let (_folder, file) = saved();
            fs::write(file.dir.join(NAME), content).unwrap();
            let mut file = SettingsFile::new(file.dir);

            assert_eq!(file.load(), Err(Unusable));
            assert_eq!(names(&file), [NAME], "reading changes nothing");
            file.save(&dark()).unwrap();
            file.save(&Settings::default()).unwrap();

            assert_eq!(names(&file), [ASIDE, NAME]);
            assert_eq!(fs::read_to_string(file.dir.join(ASIDE)).unwrap(), content);
            assert_eq!(file.load(), Ok(Settings::default()));
        }
    }

    #[test]
    fn what_cannot_be_put_aside_is_not_replaced() {
        let (_folder, file) = saved();
        fs::write(file.dir.join(NAME), "damaged").unwrap();
        fs::create_dir(file.dir.join(ASIDE)).unwrap();
        let mut file = SettingsFile::new(file.dir);
        assert_eq!(file.load(), Err(Unusable));
        file.save(&dark()).unwrap_err();
        assert_eq!(fs::read_to_string(file.dir.join(NAME)).unwrap(), "damaged");
    }
}

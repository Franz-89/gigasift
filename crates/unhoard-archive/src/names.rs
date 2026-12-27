//! Which names survive a round trip through a zip archive on any system.

use std::collections::HashSet;
use std::ffi::OsStr;

use crate::refusal::Reason;

/// The name as text, or why it cannot go into an archive.
pub(crate) fn check(name: &OsStr) -> Result<&str, Reason> {
    let name = name.to_str().ok_or(Reason::NotUnicode)?;
    if is_ambiguous(name) {
        Err(Reason::AmbiguousName)
    } else {
        Ok(name)
    }
}

fn is_ambiguous(name: &str) -> bool {
    let forbidden = |c: char| c.is_control() || r#"\/<>:"|?*"#.contains(c);
    name.contains(forbidden) || name.ends_with([' ', '.']) || is_device(name)
}

/// The longest archive name, in bytes. A header in the central directory must fit
/// in 65,535: 46 fixed bytes, the name, up to 28 of 64-bit values and 9 of time.
const ARCHIVE_NAME_LIMIT: usize = u16::MAX as usize - 46 - 28 - 9;

/// Checks a whole archive name, the trailing `/` of a folder included.
pub(crate) fn check_length(archive_name: &str) -> Result<(), Reason> {
    if archive_name.len() > ARCHIVE_NAME_LIMIT {
        Err(Reason::NameTooLong)
    } else {
        Ok(())
    }
}

/// Windows opens a device instead of a file for these, whatever the extension.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let is = |device: &str| stem.eq_ignore_ascii_case(device);
    if ["CON", "PRN", "AUX", "NUL"].into_iter().any(is) {
        return true;
    }
    // Superscript digits name ports too.
    stem.strip_suffix(|c| matches!(c, '1'..='9' | '¹' | '²' | '³'))
        .is_some_and(|port| port.eq_ignore_ascii_case("COM") || port.eq_ignore_ascii_case("LPT"))
}

/// The names met in one folder, to find those that differ only in case.
#[derive(Default)]
pub(crate) struct Siblings(HashSet<String>);

impl Siblings {
    /// False if an earlier name is the same on a case-insensitive system.
    pub(crate) fn insert(&mut self, name: &str) -> bool {
        // Through upper case, so that letters with two lower case forms meet.
        self.0.insert(name.to_uppercase().to_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_ordinary_names() {
        for name in [
            "a",
            ".hidden",
            "città 100%.txt",
            "a b",
            "console",
            "COM0",
            "COM10",
            "nul_",
            "lpt",
        ] {
            assert_eq!(check(OsStr::new(name)), Ok(name));
        }
    }

    #[test]
    fn refuses_ambiguous_names() {
        for name in [
            "a\\b",
            "a/b",
            "a\nb",
            "a\0b",
            "a<b",
            "a>b",
            "a:b",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "end ",
            "end.",
            "CON",
            "prn.txt",
            "Aux.tar.gz",
            "nul .txt",
            "com1",
            "LPT9.log",
            "COM¹",
            "lpt².txt",
            "Com³",
        ] {
            assert_eq!(
                check(OsStr::new(name)),
                Err(Reason::AmbiguousName),
                "{name:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_bytes_that_are_not_unicode() {
        use std::os::unix::ffi::OsStrExt;

        let name = OsStr::from_bytes(b"a\xff");
        assert_eq!(check(name), Err(Reason::NotUnicode));
    }

    #[cfg(windows)]
    #[test]
    fn refuses_unpaired_surrogates() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let name = OsString::from_wide(&[0xD800]);
        assert_eq!(check(&name), Err(Reason::NotUnicode));
    }

    #[test]
    fn finds_names_that_differ_only_in_case() {
        let mut siblings = Siblings::default();
        assert!(siblings.insert("Città"));
        assert!(siblings.insert("other"));
        assert!(!siblings.insert("CITTÀ"));
        assert!(siblings.insert("οδοσ"));
        assert!(!siblings.insert("οδος"));
    }

    #[test]
    fn refuses_archive_names_a_header_cannot_hold() {
        assert_eq!(check_length(&"a".repeat(65_452)), Ok(()));
        assert_eq!(check_length(&"a".repeat(65_453)), Err(Reason::NameTooLong));
        // Bytes count, not characters.
        assert_eq!(check_length(&"à".repeat(32_727)), Err(Reason::NameTooLong));
    }
}

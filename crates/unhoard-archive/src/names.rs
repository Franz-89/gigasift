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

/// Windows opens a device instead of a file for these, whatever the extension.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let is = |device: &str| stem.eq_ignore_ascii_case(device);
    if ["CON", "PRN", "AUX", "NUL"].into_iter().any(is) {
        return true;
    }
    match stem.as_bytes() {
        [port @ .., b'1'..=b'9'] => {
            port.eq_ignore_ascii_case(b"COM") || port.eq_ignore_ascii_case(b"LPT")
        }
        _ => false,
    }
}

/// The names met in one folder, to find those that differ only in case.
#[derive(Default)]
pub(crate) struct Siblings(HashSet<String>);

impl Siblings {
    /// False if an earlier name is the same on a case-insensitive system.
    pub(crate) fn insert(&mut self, name: &str) -> bool {
        self.0.insert(name.to_lowercase())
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
    }
}

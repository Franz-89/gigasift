//! How to start the uninstaller of a program, from the text that the program left in the registry.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UninstallCommand {
    /// The code of a product, in braces, for Windows Installer.
    Msi(String),
    File {
        path: PathBuf,
        arguments: OsString,
    },
    /// An address that another program answers to.
    Address(String),
}

const QUOTE: u16 = b'"' as u16;
const SPACE: u16 = b' ' as u16;
const STEAM: &str = "steam://uninstall/";

/// `None` unless it is certain what the text starts. `is_file` is asked of each place where the
/// name of the file could end.
pub(crate) fn parse_command(
    text: &OsStr,
    is_file: &dyn Fn(&Path) -> bool,
) -> Option<UninstallCommand> {
    let units: Vec<u16> = text.encode_wide().collect();
    let units = trimmed(&units);
    if let Some(text) = String::from_utf16(units).ok()
        && let Some(number) = text.strip_prefix(STEAM)
    {
        let number = !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
        return number.then_some(UninstallCommand::Address(text));
    }
    if let Some(product) = installer_product(units) {
        return Some(UninstallCommand::Msi(product));
    }
    let program = |units: &[u16]| {
        let path = PathBuf::from(OsString::from_wide(units));
        (on_a_drive(units) && runs(&path) && is_file(&path)).then_some(path)
    };
    let (path, rest) = if let Some(quoted) = units.strip_prefix(&[QUOTE]) {
        let end = quoted.iter().position(|&unit| unit == QUOTE)?;
        (program(&quoted[..end])?, &quoted[end + 1..])
    } else {
        // Windows would take the first that is there, and another file could have been put there.
        let ends = (0..=units.len()).filter(|&end| units.get(end).is_none_or(|&u| u == SPACE));
        let mut found = ends.filter_map(|end| Some((program(&units[..end])?, &units[end..])));
        let first = found.next()?;
        if found.next().is_some() {
            return None;
        }
        first
    };
    Some(UninstallCommand::File {
        path,
        arguments: OsString::from_wide(trimmed(rest)),
    })
}

/// The code in a command of Windows Installer, whether it is to remove the product or to change it.
fn installer_product(units: &[u16]) -> Option<String> {
    let text = String::from_utf16(units).ok()?.to_ascii_lowercase();
    let (program, rest) = match text.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"')?,
        None => text.split_once([' ', '/'])?,
    };
    let name = program.trim().rsplit('\\').next()?;
    if name != "msiexec" && name != "msiexec.exe" {
        return None;
    }
    let start = rest.find('{')?;
    product_code(rest.get(start..start + 38)?)
}

/// A product code as Windows Installer wants it. `None` if the text is not one.
pub(crate) fn product_code(text: &str) -> Option<String> {
    let inner = text.strip_prefix('{')?.strip_suffix('}')?;
    let groups: Vec<&str> = inner.split('-').collect();
    let right = groups.iter().map(|group| group.len()).eq([8, 4, 4, 4, 12])
        && groups
            .iter()
            .all(|group| group.bytes().all(|byte| byte.is_ascii_hexdigit()));
    right.then(|| text.to_ascii_uppercase())
}

fn trimmed(mut units: &[u16]) -> &[u16] {
    let space = |unit: &u16| matches!(*unit, 0x09 | 0x20);
    while let [first, rest @ ..] = units
        && space(first)
    {
        units = rest;
    }
    while let [rest @ .., last] = units
        && space(last)
    {
        units = rest;
    }
    units
}

/// Nothing is started from a server, nor from a folder that depends on where Gigasift is.
fn on_a_drive(units: &[u16]) -> bool {
    matches!(units, [letter, colon, bar, ..]
        if u8::try_from(*letter).is_ok_and(|letter| letter.is_ascii_alphabetic())
            && *colon == u16::from(b':') && *bar == u16::from(b'\\'))
}

fn runs(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str, files: &[&str]) -> Option<UninstallCommand> {
        parse_command(text.as_ref(), &|path| {
            files.iter().any(|file| Path::new(file) == path)
        })
    }

    fn file(path: &str, arguments: &str) -> Option<UninstallCommand> {
        Some(UninstallCommand::File {
            path: path.into(),
            arguments: arguments.into(),
        })
    }

    #[test]
    fn a_command_is_read_with_and_without_quotes() {
        let kite = r"C:\Paper Kite\unins.exe";
        let quoted = format!("\"{kite}\" /x \"a b\"");
        assert_eq!(parse(&quoted, &[kite]), file(kite, "/x \"a b\""));
        assert_eq!(parse(&format!(" {kite} /x "), &[kite]), file(kite, "/x"));
        assert_eq!(parse(kite, &[kite]), file(kite, ""));
        // Steam gives its own program the address of the game.
        let steam = r"C:\Steam\steam.exe";
        assert_eq!(
            parse(&format!("\"{steam}\" steam://uninstall/12"), &[steam]),
            file(steam, "steam://uninstall/12")
        );
    }

    #[test]
    fn an_ambiguous_command_is_not_run() {
        let (kite, paper) = (r"C:\Paper.exe Kite\unins.exe", r"C:\Paper.exe");
        assert_eq!(parse(kite, &[kite, paper]), None);
        assert_eq!(parse(kite, &[kite]), file(kite, ""));
        for text in [
            "",
            "   ",
            "\"",
            "\"C:\\Paper Kite\\unins.exe",
            "unins.exe /x",
            r"\\server\share\unins.exe",
            r"C:\Paper Kite\remove.cmd",
            r"C:\Gone\unins.exe",
            "rundll32.exe dfshim.dll,ShArpMaintain",
        ] {
            let files = [r"\\server\share\unins.exe", r"C:\Paper Kite\remove.cmd"];
            assert_eq!(parse(text, &files), None, "{text}");
        }
    }

    #[test]
    fn windows_installer_always_removes() {
        let code = "{0A1B2C3D-0000-1111-2222-333344445555}";
        for text in [
            format!("MsiExec.exe /I{code}"),
            format!("msiexec /x {}", code.to_lowercase()),
            format!("msiexec/x{code}"),
            format!("\"C:\\Windows\\System32\\msiexec.exe\" /X{code} /qb"),
        ] {
            let expected = Some(UninstallCommand::Msi(code.into()));
            assert_eq!(parse(&text, &[]), expected, "{text}");
        }
        assert_eq!(parse("msiexec /x{0A1B2C3D}", &[]), None);
        assert_eq!(parse("msiexec /x C:\\kite.msi", &[]), None);
    }

    #[test]
    fn only_the_address_that_removes_a_game_is_followed() {
        let address = "steam://uninstall/12345";
        let expected = Some(UninstallCommand::Address(address.into()));
        assert_eq!(parse(address, &[]), expected);
        for text in [
            "steam://uninstall/",
            "steam://uninstall/1/2",
            "steam://run/12345",
            "https://example.com/12345",
        ] {
            assert_eq!(parse(text, &[]), None, "{text}");
        }
    }
}

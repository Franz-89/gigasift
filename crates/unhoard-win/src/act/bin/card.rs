//! The two names of an entry of the Bin, and the card: the small file beside the content that says
//! what it was. Without a card that Windows can read, the content is neither shown nor restored.

use std::ffi::{OsStr, OsString};
use std::hash::{BuildHasher, RandomState};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

/// Version, size, and time of the deletion.
const HEAD: usize = 24;
/// Then, in version 1, which Windows wrote until 8.1, room for this many characters.
const OLD_ROOM: usize = 260;
/// The most a path can have, with the zero at its end.
pub(super) const LONGEST_PATH: usize = 32_767;
/// The most a card of a known version can have.
pub(super) const MOST_BYTES: u64 = (HEAD + 4 + 2 * LONGEST_PATH) as u64;

const CARD: &str = "$I";
const CONTENT: &str = "$R";
const LETTERS: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
/// Windows restores an item whole also if the name of its content has no extension, and a longer
/// one could make that name too long.
const LONGEST_EXTENSION: usize = 100;
/// The most the name of a content can have.
pub(super) const LONGEST_NAME: usize = CONTENT.len() + 6 + 1 + LONGEST_EXTENSION;

/// What a card says.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Card {
    /// Of a folder, that of all it holds.
    pub(super) size: u64,
    /// As Windows counts.
    pub(super) deleted: i64,
    /// Where the item was, without `\\?\` and without the zero at the end.
    pub(super) place: Vec<u16>,
}

impl Card {
    /// In version 2, the one of Windows 10 and 11. `None` for a place that no card can say.
    #[cfg_attr(not(test), expect(dead_code, reason = "for the move itself"))]
    pub(super) fn to_bytes(&self) -> Option<Vec<u8>> {
        let length = self.place.len() + 1;
        if self.place.is_empty() || self.place.contains(&0) || length > LONGEST_PATH {
            return None;
        }
        let mut bytes = Vec::with_capacity(HEAD + 4 + 2 * length);
        bytes.extend(2u64.to_le_bytes());
        bytes.extend(self.size.to_le_bytes());
        bytes.extend(self.deleted.to_le_bytes());
        bytes.extend((length as u32).to_le_bytes());
        let units = self.place.iter().chain(&[0]);
        bytes.extend(units.flat_map(|unit| unit.to_le_bytes()));
        Some(bytes)
    }

    /// `None` for whatever is not exactly a card of version 1 or 2: nothing is known of others, and
    /// Windows itself fails on some.
    pub(super) fn parse(bytes: &[u8]) -> Option<Self> {
        let (head, rest) = bytes.split_at_checked(HEAD)?;
        let number = |at: usize| Some(u64::from_le_bytes(head.get(at..at + 8)?.try_into().ok()?));
        // Where the path ends in its room is told by the first zero.
        let ending = |path: &[u8]| {
            let (units, []) = path.as_chunks::<2>() else {
                return None;
            };
            let units = units.iter().map(|&unit| u16::from_le_bytes(unit));
            let place: Vec<u16> = units.clone().take_while(|&unit| unit != 0).collect();
            Some((place, units.len()))
        };
        let place = match number(0)? {
            1 => {
                let (place, room) = ending(rest)?;
                (room == OLD_ROOM && place.len() < room).then_some(place)?
            }
            2 => {
                let (length, path) = rest.split_first_chunk::<4>()?;
                let length = u32::from_le_bytes(*length) as usize;
                let (place, room) = ending(path)?;
                (room == length && place.len() + 1 == room).then_some(place)?
            }
            _ => return None,
        };
        Some(Self {
            size: number(8)?,
            deleted: number(16)? as i64,
            place,
        })
    }
}

/// The names of an entry.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Names {
    pub(super) card: OsString,
    pub(super) content: OsString,
}

impl Names {
    /// For an item with this name. Whether they are free only making the entry tells.
    #[cfg_attr(not(test), expect(dead_code, reason = "for the move itself"))]
    pub(super) fn new(item: &OsStr) -> Self {
        // Each hasher starts from another random number.
        Self::numbered(item, RandomState::new().hash_one(0))
    }

    fn numbered(item: &OsStr, mut number: u64) -> Self {
        let mut rest = OsString::new();
        for _ in 0..6 {
            let letter = LETTERS[(number % LETTERS.len() as u64) as usize];
            rest.push(char::from(letter).encode_utf8(&mut [0; 4]));
            number /= LETTERS.len() as u64;
        }
        let extension = Path::new(item).extension();
        let extension = extension.filter(|text| text.encode_wide().count() <= LONGEST_EXTENSION);
        if let Some(extension) = extension {
            rest.push(".");
            rest.push(extension);
        }
        let with = |sign: &str| {
            let mut name = OsString::from(sign);
            name.push(&rest);
            name
        };
        Self {
            card: with(CARD),
            content: with(CONTENT),
        }
    }
}

/// What the name of an entry of the Bin says of it. The two of a pair have the same rest.
#[derive(PartialEq, Eq, Debug)]
pub(super) enum Part {
    Card(Vec<u16>),
    Content(Vec<u16>),
}

impl Part {
    /// `None` for what is neither. Windows finds one by the other in whatever case they are.
    pub(super) fn of(name: &OsStr) -> Option<Self> {
        let units: Vec<u16> = name.encode_wide().collect();
        let (sign, rest) = units.split_at_checked(CARD.len())?;
        let is = |sign_of: &str| OsString::from_wide(sign).eq_ignore_ascii_case(sign_of);
        let part = match () {
            () if is(CARD) => Self::Card,
            () if is(CONTENT) => Self::Content,
            () => return None,
        };
        Some(part(rest.iter().map(|&unit| upper(unit)).collect()))
    }
}

/// The capital of a character, if it is one unit too.
fn upper(unit: u16) -> u16 {
    let Some(whole) = char::from_u32(unit.into()) else {
        return unit;
    };
    let mut capitals = whole.to_uppercase();
    match (capitals.next(), capitals.next()) {
        (Some(capital), None) => u16::try_from(u32::from(capital)).unwrap_or(unit),
        _ => unit,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub fn card(place: &str, size: u64) -> Card {
        Card {
            size,
            deleted: 133_444_736_000_000_000,
            place: place.encode_utf16().collect(),
        }
    }

    /// As before Windows 10: no length, and always room for 260 characters.
    pub fn old_bytes(card: &Card) -> Vec<u8> {
        let mut bytes = card.to_bytes().unwrap();
        bytes[0] = 1;
        bytes.drain(24..28);
        bytes.resize(24 + 520, 0);
        bytes
    }

    #[test]
    fn a_card_is_written_as_windows_does() {
        let bytes = card(r"C:\a.b", 0x0102_0304_0506).to_bytes().unwrap();
        let expected = [
            &[2, 0, 0, 0, 0, 0, 0, 0][..],
            &[6, 5, 4, 3, 2, 1, 0, 0],
            &133_444_736_000_000_000i64.to_le_bytes(),
            &[7, 0, 0, 0],
            b"C\0:\0\\\0a\0.\0b\0\0\0",
        ];
        assert_eq!(bytes, expected.concat());
    }

    #[test]
    fn both_known_versions_are_read() {
        for place in [r"C:\a.b", r"D:\Cartella è\😀", ""] {
            let mut told = card(r"C:\x", 5_000_000_000);
            assert_eq!(Card::parse(&told.to_bytes().unwrap()), Some(told.clone()));
            let old = old_bytes(&told);
            assert_eq!(Card::parse(&old), Some(told.clone()));
            told.place = place.encode_utf16().collect();
            let written = told.to_bytes();
            assert_eq!(written.is_some(), !place.is_empty());
            if let Some(bytes) = written {
                assert_eq!(Card::parse(&bytes), Some(told));
            }
        }
        // The longest of the old ones fills its room but for the zero.
        let longest = card(&"p".repeat(259), 1);
        assert_eq!(Card::parse(&old_bytes(&longest)), Some(longest));
        // Whatever is left in the room after the zero says nothing.
        let told = card(r"C:\a", 5);
        let mut old = old_bytes(&told);
        old[24 + 2 * 5..].fill(7);
        assert_eq!(Card::parse(&old), Some(told));
        // Half of a surrogate pair, which NTFS allows.
        let odd = Card {
            place: vec![0xD800, 0x41],
            ..card("", 1)
        };
        assert_eq!(Card::parse(&odd.to_bytes().unwrap()), Some(odd));
    }

    #[test]
    fn whatever_else_is_no_card() {
        let whole = card(r"C:\folder\a.txt", 5).to_bytes().unwrap();
        let old = old_bytes(&card(r"C:\folder\a.txt", 5));
        for bytes in [&whole, &old] {
            for length in 0..bytes.len() {
                assert_eq!(Card::parse(&bytes[..length]), None, "{length}");
            }
            for more in 1..5 {
                let longer = [&bytes[..], &vec![0; more]].concat();
                assert_eq!(Card::parse(&longer), None, "{more}");
            }
            for version in [0u64, 3, 1 << 32, u64::MAX] {
                let mut other = bytes.clone();
                other[..8].copy_from_slice(&version.to_le_bytes());
                assert_eq!(Card::parse(&other), None, "{version}");
            }
        }
        let changed = |bytes: &[u8], at: usize, by: &[u8]| {
            let mut bytes = bytes.to_vec();
            bytes[at..at + by.len()].copy_from_slice(by);
            Card::parse(&bytes)
        };
        assert_eq!(changed(&whole, whole.len() - 2, b"x\0"), None, "no end");
        assert_eq!(changed(&whole, 30, &[0, 0]), None, "an early end");
        assert_eq!(changed(&whole, 24, &u32::MAX.to_le_bytes()), None);
        assert_eq!(changed(&whole, 24, &[0; 4]), None);
        assert_eq!(changed(&old, 24, &[b'x'; 520]), None, "no end");
        assert_eq!(Card::parse(&vec![0; whole.len()]), None);
    }

    #[test]
    fn a_place_that_no_card_can_say_has_none() {
        let longest = card(&"p".repeat(32_766), 1);
        let bytes = longest.to_bytes().unwrap();
        assert_eq!(bytes.len() as u64, MOST_BYTES);
        assert_eq!(Card::parse(&bytes), Some(longest));
        for place in ["", "a\0b", &"p".repeat(32_767)] {
            assert_eq!(card(place, 1).to_bytes(), None);
        }
    }

    #[test]
    fn an_entry_has_two_names_with_the_extension_of_the_item() {
        let names = |item: &str| {
            let names = Names::numbered(item.as_ref(), 36 + 10);
            let text = |name: OsString| name.into_string().unwrap();
            (text(names.card), text(names.content))
        };
        let expected = |rest: &str| (format!("$I{rest}"), format!("$R{rest}"));
        assert_eq!(names("a.txt"), expected("A10000.txt"));
        assert_eq!(names("a.tar.gz"), expected("A10000.gz"));
        for item in ["folder", ".hidden"] {
            assert_eq!(names(item), expected("A10000"));
        }
        let long = |length: usize| "è".repeat(length);
        let kept = expected(&format!("A10000.{}", long(100)));
        assert_eq!(names(&format!("a.{}", long(100))), kept);
        assert_eq!(names(&format!("a.{}", long(101))), expected("A10000"));
    }

    #[test]
    fn the_names_are_others_each_time() {
        let all: Vec<Names> = (0..20).map(|_| Names::new("a.txt".as_ref())).collect();
        for names in &all {
            let text = names.content.to_str().unwrap();
            let letters = &text.as_bytes()[2..8];
            assert!(letters.iter().all(|letter| LETTERS.contains(letter)));
            assert_eq!((text.len(), &text[8..]), (12, ".txt"));
            assert_eq!(names.card.to_str().unwrap()[2..], text[2..]);
        }
        // Two of two thousand million alike would already be strange.
        let different: std::collections::HashSet<_> =
            all.iter().map(|names| &names.content).collect();
        assert_eq!(different.len(), all.len());
    }

    #[test]
    fn a_card_and_its_content_are_known_by_their_names() {
        let part = |name: &str| Part::of(name.as_ref());
        let rest = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        assert_eq!(part("$IABC123.txt"), Some(Part::Card(rest("ABC123.TXT"))));
        assert_eq!(
            part("$rabc123.TXT"),
            Some(Part::Content(rest("ABC123.TXT")))
        );
        // One capital of two letters stays as it is, in both.
        assert_eq!(part("$Ièß"), Some(Part::Card(rest("Èß"))));
        for name in ["desktop.ini", "$", "I", "", "$X123456", "a$I", "R$123456"] {
            assert_eq!(part(name), None, "{name}");
        }
    }
}

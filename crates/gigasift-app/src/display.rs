//! How names and sizes are written.

/// Names come from the disk: control characters must not reach the terminal. They are shown by
/// their number, as are those that cannot be seen or that turn the direction of the text, so that
/// no two names look the same by them. No name on Windows has a `<` of its own.
pub fn printable(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    // The last one that is not a mere variant of the one before it.
    let mut base = None;
    while let Some(c) = chars.next() {
        let joins = c == '\u{200d}'
            && base.is_some_and(is_pictured)
            && chars.peek().copied().is_some_and(is_pictured);
        if !matches!(c, '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}') {
            base = Some(c);
        }
        if (c.is_control() || is_unseen(c)) && !joins {
            shown.push_str(&numbered(u32::from(c)));
        } else {
            shown.push(c);
        }
    }
    shown
}

fn numbered(c: u32) -> String {
    format!("<U+{c:04X}>")
}

/// Whether `c` leaves no trace on the screen of its own, or looks like a plain space.
fn is_unseen(c: char) -> bool {
    // The wide space of Chinese and Japanese text is seen as what it is, and a path copied
    // without its no-break spaces would name nothing.
    let space = c.is_whitespace() && !matches!(c, ' ' | '\u{3000}' | '\u{a0}' | '\u{202f}');
    space
        || matches!(
            c,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0e}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

/// Whether an emoji joiner can hold `c` to another: the blocks of the pictures.
fn is_pictured(c: char) -> bool {
    matches!(c, '\u{2194}'..='\u{2bff}' | '\u{1f000}'..='\u{1faff}')
}

/// What Windows gives as a name, in WTF-8. Half of a surrogate pair, which a name can have but
/// text cannot, is written by its number, as [`printable`] does.
pub fn spell_name(name: &[u8]) -> String {
    let mut text = String::with_capacity(name.len());
    let mut rest = name;
    while !rest.is_empty() {
        let valid = match str::from_utf8(rest) {
            Ok(_) => rest.len(),
            Err(error) => error.valid_up_to(),
        };
        let (good, bad) = rest.split_at(valid);
        text.push_str(&String::from_utf8_lossy(good));
        rest = match *bad {
            [0xed, second @ 0xa0..=0xbf, third @ 0x80..=0xbf, ..] => {
                let low = u32::from(second & 0x3f) << 6 | u32::from(third & 0x3f);
                text.push_str(&numbered(0xd000 | low));
                &bad[3..]
            }
            [_, ..] => {
                text.push(char::REPLACEMENT_CHARACTER);
                &bad[1..]
            }
            [] => bad,
        };
    }
    text
}

/// A name with invisible characters shown by their numbers.
pub fn display_name(name: &[u8]) -> String {
    printable(&spell_name(name))
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 1023.95 and more would print as "1024.0".
    while value >= 1023.95 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// The space in use that no entry accounts for; negative if the entries add up to more than
/// the volume uses.
pub fn unattributed(used: u64, allocated: u64) -> i128 {
    i128::from(used) - i128::from(allocated)
}

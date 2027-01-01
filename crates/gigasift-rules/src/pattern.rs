//! Matches one name against one component of a path: alternatives split by `|`,
//! in each of which one `*` stands for any text or one `#` for a number.
//! ASCII case is ignored.

pub(crate) fn matches(pattern: &str, name: &[u8]) -> bool {
    pattern.split('|').any(|one| {
        if let Some((prefix, suffix)) = one.split_once('*') {
            middle(name, prefix, suffix).is_some()
        } else if let Some((prefix, suffix)) = one.split_once('#') {
            middle(name, prefix, suffix)
                .is_some_and(|m| !m.is_empty() && m.iter().all(u8::is_ascii_digit))
        } else {
            name.eq_ignore_ascii_case(one.as_bytes())
        }
    })
}

/// What lies between the two ends of the name, if it has both.
fn middle<'a>(name: &'a [u8], prefix: &str, suffix: &str) -> Option<&'a [u8]> {
    let (start, rest) = name.split_at_checked(prefix.len())?;
    let (middle, end) = rest.split_at_checked(rest.len().checked_sub(suffix.len())?)?;
    let ends = start.eq_ignore_ascii_case(prefix.as_bytes())
        && end.eq_ignore_ascii_case(suffix.as_bytes());
    ends.then_some(middle)
}

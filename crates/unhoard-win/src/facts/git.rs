//! Whether Git tracks anything in a folder, read from the index of its repository. `git` is never
//! started: a repository can hold settings that make it run commands.
//!
//! All that is read is untrusted. What cannot be looked at or is not understood gives no answer.

#![cfg_attr(
    not(test),
    expect(dead_code, reason = "for the facts told to the suggestions")
)]

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::ptr;

use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_NO_RECALL;
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_SHA1_ALG_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptHash,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
    FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_READ_ATTRIBUTES, FileAttributeTagInfo,
};

use crate::local::{joined, resolve_local};
use crate::relative::{SHARE_ALL, reopen_through};
use crate::reparse::{is_away, is_link};
use crate::walk::query;

/// Room for some millions of files, which very few repositories have. The index is held in
/// memory as a whole, and one that is larger gives no answer.
const MOST_INDEX_BYTES: u64 = 256 << 20;
/// All names together. Version 4 writes only how a name differs from the one before, so that a
/// small index could stand for far more than memory holds.
const MOST_NAME_BYTES: usize = 256 << 20;
/// For the other files of a repository, which hold some lines.
const MOST_TEXT_BYTES: u64 = 1 << 20;

/// The ten numbers that describe the file, before its hash.
const STAT_BYTES: usize = 40;
const EXTENDED: u16 = 0x4000;
const NAME_LENGTH: u16 = 0x0FFF;
/// Of the extended flags, what has a meaning: left out of the checkout, and to be added.
const KNOWN_EXTENDED: u16 = 0x6000;
const KIND: u32 = 0o170_000;
/// A folder of a sparse index, and the commit of a submodule.
const FOLDER: u32 = 0o040_000;
const GITLINK: u32 = 0o160_000;

/// The indexes that have been read, for whoever asks about many folders of one repository.
#[derive(Default)]
pub(crate) struct Git {
    /// By the folder of the repository; `None` for one that gave no answer.
    read: HashMap<PathBuf, Option<Index>>,
}

impl Git {
    /// Whether the index of the repository around `folder` names it or anything below it.
    /// A folder that is a repository itself counts as tracked. `None` where that is not known.
    pub(crate) fn tracks(&mut self, folder: &Path) -> Option<bool> {
        // Links are followed only to this computer, and the names taken as the disk has them:
        // a short name or one in another case would not be found in the index.
        let folder = fs::canonicalize(resolve_local(folder).ok()?).ok()?;
        if look(&folder.join(".git")).ok()?.is_some() {
            return Some(true);
        }
        for root in folder.ancestors().skip(1) {
            let dot_git = root.join(".git");
            let Some(found) = look(&dot_git).ok()? else {
                continue;
            };
            let git = repository(root, dot_git, found)?;
            let inside = folder.strip_prefix(root).ok()?;
            let names: Option<Vec<&str>> = inside
                .components()
                .map(|name| name.as_os_str().to_str())
                .collect();
            let inside = fold(&names?.join("/"));
            let index = self
                .read
                .entry(git)
                .or_insert_with_key(|git| read_index(git));
            return index.as_ref().map(|index| index.tracks(&inside));
        }
        Some(false)
    }
}

/// What is at `path`, without following it; `None` if nothing is.
fn look(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The folder of the repository that `dot_git`, found in `root`, is or names.
fn repository(root: &Path, dot_git: PathBuf, found: fs::Metadata) -> Option<PathBuf> {
    let (dot_git, found) = if found.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        (dot_git, found)
    } else {
        let target = resolve_local(&dot_git).ok()?;
        let found = fs::symlink_metadata(&target).ok()?;
        (target, found)
    };
    if found.is_dir() {
        return Some(dot_git);
    }
    let text = read_text(&dot_git).ok()??;
    named_folder(root, text.strip_prefix("gitdir: ")?)
}

/// The folder that a file of Git names, relative to `base` or whole, if it is on this computer.
fn named_folder(base: &Path, text: &str) -> Option<PathBuf> {
    let text = text.trim_end_matches(['\r', '\n']).replace('/', r"\");
    let path = Path::new(&text);
    let mut parts = path.components();
    let target = match parts.next()? {
        Component::Prefix(prefix) => {
            // `C:name` starts wherever the drive happens to be.
            if parts.next() != Some(Component::RootDir) {
                return None;
            }
            let mut start = prefix.as_os_str().to_os_string();
            let rest: Vec<u16> = path.as_os_str().encode_wide().skip(start.len()).collect();
            start.push(r"\");
            joined(Path::new(&start), &rest)
        }
        // The units of a name that came from text are those of the text.
        _ => joined(base, &text.encode_utf16().collect::<Vec<_>>()),
    };
    resolve_local(&target).ok()
}

/// The whole of a file of at most `most` bytes, `None` if there is none. Nothing is downloaded
/// for it, and no link is followed.
fn read_file(path: &Path, most: u64) -> io::Result<Option<Vec<u8>>> {
    let entry = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL)
        .open(path);
    let entry = match entry {
        Ok(entry) => entry,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let size = readable_size(&entry)?;
    if size > most {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let file = reopen_through(&entry, FILE_GENERIC_READ, SHARE_ALL, FILE_OPEN_NO_RECALL)?;
    let mut data = Vec::new();
    data.try_reserve_exact(size as usize)?;
    file.take(most + 1).read_to_end(&mut data)?;
    if data.len() as u64 > most {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(Some(data))
}

/// The size of what can be read from this disk as the file it seems to be.
fn readable_size(file: &File) -> io::Result<u64> {
    let found = file.metadata()?;
    let attributes = found.file_attributes();
    let tag = if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        0
    } else {
        // SAFETY: the information class fills this type, which is made of integers only.
        let info: Option<FILE_ATTRIBUTE_TAG_INFO> = unsafe { query(file, FileAttributeTagInfo) };
        info.ok_or_else(io::Error::last_os_error)?.ReparseTag
    };
    if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 || is_link(tag) || is_away(attributes, tag) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(found.file_size())
}

/// [`read_file`] for a file of text.
fn read_text(path: &Path) -> io::Result<Option<String>> {
    let Some(data) = read_file(path, MOST_TEXT_BYTES)? else {
        return Ok(None);
    };
    String::from_utf8(data)
        .map(Some)
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

/// The index of the repository kept in `git`; `None` where it cannot tell.
fn read_index(git: &Path) -> Option<Index> {
    // A linked worktree has its own index and the settings of its repository.
    let shared = read_text(&git.join("commondir")).ok()?;
    let common = match &shared {
        Some(named) => named_folder(git, named)?,
        None => git.to_path_buf(),
    };
    let config = read_text(&common.join("config")).ok()?;
    let hash = object_format(config.as_deref().unwrap_or_default())?;
    match read_file(&git.join("index"), MOST_INDEX_BYTES).ok()? {
        Some(data) => parse(&data, hash, MOST_NAME_BYTES),
        None if shared.is_none() && never_committed(git) => Some(Index::default()),
        None => None,
    }
}

/// Whether a repository has no commit yet, which without an index means that nothing was added
/// either. With commits, Git always leaves an index behind: a missing one has been deleted, is
/// being made anew or is kept elsewhere, and the files may well be tracked.
fn never_committed(git: &Path) -> bool {
    let absent = |name: &str| matches!(look(&git.join(name)), Ok(None));
    let no_refs = |name: &str| match fs::read_dir(git.join(name)) {
        Ok(mut entries) => entries.next().is_none(),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    };
    let on_a_branch = read_text(&git.join("HEAD"))
        .ok()
        .flatten()
        .is_some_and(|head| head.starts_with("ref: "));
    on_a_branch
        && ["index.lock", "packed-refs", "reftable"]
            .into_iter()
            .all(absent)
        && ["refs/heads", "refs/remotes"].into_iter().all(no_refs)
}

/// The hash of a repository by its `config`; `None` for one that is not known.
fn object_format(config: &str) -> Option<Hash> {
    let mut hash = Some(Hash::Sha1);
    let mut extensions = false;
    for line in config.trim_start_matches('\u{feff}').lines() {
        let mut line = line.trim();
        if let Some(section) = line.strip_prefix('[') {
            let (name, rest) = section.split_once(']')?;
            extensions = name.trim().eq_ignore_ascii_case("extensions");
            line = rest.trim();
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if extensions && key.trim().eq_ignore_ascii_case("objectformat") {
            let value = value.split(['#', ';']).next().unwrap_or_default();
            let value = value.trim().trim_matches('"');
            hash = if value.eq_ignore_ascii_case("sha1") {
                Some(Hash::Sha1)
            } else if value.eq_ignore_ascii_case("sha256") {
                Some(Hash::Sha256)
            } else {
                None
            };
        }
    }
    hash
}

#[derive(Clone, Copy)]
enum Hash {
    Sha1,
    Sha256,
}

impl Hash {
    fn len(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
        }
    }

    fn sum(self, data: &[u8]) -> Option<Vec<u8>> {
        let algorithm = match self {
            Self::Sha1 => BCRYPT_SHA1_ALG_HANDLE,
            Self::Sha256 => BCRYPT_SHA256_ALG_HANDLE,
        };
        let length = u32::try_from(data.len()).ok()?;
        let mut sum = vec![0; self.len()];
        // SAFETY: the handle is one Windows gives for its algorithm, there is no key, `data` is
        // readable and `sum` writable for the lengths passed.
        let status = unsafe {
            BCryptHash(
                algorithm,
                ptr::null(),
                0,
                data.as_ptr(),
                length,
                sum.as_mut_ptr(),
                sum.len() as u32,
            )
        };
        (status >= 0).then_some(sum)
    }
}

/// The names of an index, folded and sorted. One that ends in `/` stands for all below it.
#[derive(Default)]
struct Index {
    names: Vec<String>,
}

impl Index {
    /// Whether anything is at `folder`, a folded path from the root of the work tree, or below.
    fn tracks(&self, folder: &str) -> bool {
        let has = |name: &str| {
            self.names
                .binary_search_by(|other| other.as_str().cmp(name))
                .is_ok()
        };
        let below = format!("{folder}/");
        let first = self.names.partition_point(|name| name < &below);
        has(folder)
            || self
                .names
                .get(first)
                .is_some_and(|name| name.starts_with(&below))
            || below.match_indices('/').any(|(at, _)| has(&below[..=at]))
    }
}

/// The same for two names that Windows takes as equal. It takes some more as equal than Windows
/// does, which errs on the side of tracked.
fn fold(name: &str) -> String {
    if name.is_ascii() {
        return name.to_ascii_lowercase();
    }
    name.chars()
        .map(|c| {
            let upper = single(c.to_uppercase(), c);
            single(upper.to_lowercase(), upper)
        })
        .collect()
}

/// A mapping of one character to one, or else `or`.
fn single(mut mapped: impl Iterator<Item = char>, or: char) -> char {
    match (mapped.next(), mapped.next()) {
        (Some(only), None) => only,
        _ => or,
    }
}

/// Takes bytes off the front of `data`.
fn take<'a>(data: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
    let (taken, rest) = data.split_at_checked(count)?;
    *data = rest;
    Some(taken)
}

fn take_u16(data: &mut &[u8]) -> Option<u16> {
    Some(u16::from_be_bytes(take(data, 2)?.try_into().ok()?))
}

fn take_u32(data: &mut &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(take(data, 4)?.try_into().ok()?))
}

/// The variable width number of version 4.
fn take_number(data: &mut &[u8]) -> Option<usize> {
    let mut byte = take(data, 1)?[0];
    let mut number = usize::from(byte & 0x7F);
    while byte & 0x80 != 0 {
        byte = take(data, 1)?[0];
        number = number.checked_add(1)?.checked_mul(128)? + usize::from(byte & 0x7F);
    }
    Some(number)
}

/// Takes a name and the zero that ends it.
fn take_name<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let end = data.iter().position(|&byte| byte == 0)?;
    let name = take(data, end)?;
    take(data, 1)?;
    Some(name)
}

/// Reads an index, whose names may have `most_name_bytes` in all. `None` for whatever is not
/// understood: a name that is missed would pass for one that is not tracked.
fn parse(data: &[u8], hash: Hash, most_name_bytes: usize) -> Option<Index> {
    let (mut data, sum) = data.split_at_checked(data.len().checked_sub(hash.len())?)?;
    // Left out where the settings say to skip it.
    if sum.iter().any(|&byte| byte != 0) && hash.sum(data)? != sum {
        return None;
    }
    if take(&mut data, 4)? != b"DIRC" {
        return None;
    }
    let version = take_u32(&mut data)?;
    if !(2..=4).contains(&version) {
        return None;
    }
    let count = take_u32(&mut data)?;

    // The count is not trusted with memory: each entry is taken from the data as it comes.
    let mut names = Vec::new();
    let mut name_bytes = 0;
    let mut name = Vec::new();
    let mut stage = 0;
    let mut folders = false;
    for first in (0..count).map(|at| at == 0) {
        let before = data.len();
        let fixed = take(&mut data, STAT_BYTES)?;
        let kind = u32::from_be_bytes(fixed[24..28].try_into().ok()?) & KIND;
        take(&mut data, hash.len())?;
        let flags = take_u16(&mut data)?;
        if flags & EXTENDED != 0 && (version == 2 || take_u16(&mut data)? & !KNOWN_EXTENDED != 0) {
            return None;
        }

        // How much of the name before stays, and what follows it.
        let (kept, added) = if version == 4 {
            let dropped = take_number(&mut data)?;
            let kept = name.len().checked_sub(dropped)?;
            (kept, take_name(&mut data)?)
        } else {
            let length = before - data.len();
            let added = take_name(&mut data)?;
            // Zeros up to a multiple of eight, one of which ended the name.
            let padding = 7 - (length + added.len()) % 8;
            if take(&mut data, padding)?.iter().any(|&byte| byte != 0) {
                return None;
            }
            (0, added)
        };
        // Git sorts by the bytes of the name and then by the stage, and has each only once.
        let next_stage = (flags >> 12) & 3;
        if !first && (added, next_stage) <= (&name[kept..], stage) {
            return None;
        }
        name.truncate(kept);
        name.extend_from_slice(added);
        stage = next_stage;
        if usize::from(flags & NAME_LENGTH) != name.len().min(usize::from(NAME_LENGTH)) {
            return None;
        }

        let whole = std::str::from_utf8(&name).ok()?;
        let plain = whole.strip_suffix('/');
        folders |= plain.is_some();
        if (plain.is_some() && kind != FOLDER)
            || plain
                .unwrap_or(whole)
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
        {
            return None;
        }
        let mut folded = fold(whole);
        if kind == GITLINK {
            folded.push('/');
        }
        name_bytes += folded.len();
        if name_bytes > most_name_bytes {
            return None;
        }
        names.push(folded);
    }

    let mut sparse = false;
    while !data.is_empty() {
        let signature = take(&mut data, 4)?;
        let length = take_u32(&mut data)?;
        take(&mut data, length as usize)?;
        match signature {
            b"sdir" => sparse = true,
            // Those that begin with a capital only speed Git up. Any other changes what the
            // entries mean, as the one of a split index, which keeps most of them elsewhere.
            [b'A'..=b'Z', ..] => {}
            _ => return None,
        }
    }
    if folders && !sparse {
        return None;
    }
    names.sort_unstable();
    Some(Index { names })
}

#[cfg(test)]
mod tests;

//! Whether Git tracks anything in a folder, read from the index of its repository. `git` is never
//! started: a repository can hold settings that make it run commands.
//!
//! All that is read is untrusted. What cannot be looked at or is not understood gives no answer:
//! that nothing is tracked is said only where it is certain.
//!
//! What the environment of a shell says, such as `GIT_INDEX_FILE`, `GIT_DIR` or `GIT_WORK_TREE`,
//! is not looked at: it is not that of whoever works in the repository.
//!
//! Every folder on the way is held open and what is in it is opened through that, so that nothing
//! put in its place afterwards has any effect.

#![cfg_attr(
    not(test),
    expect(dead_code, reason = "for the facts told to the suggestions")
)]

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::ptr;

use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_NO_RECALL;
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_SHA1_ALG_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptHash,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL, FILE_GENERIC_READ, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FileAttributeTagInfo,
};

use crate::act::item::place_of;
use crate::local::{MOST_LINKS, Root, joined, local_root, target_of};
use crate::relative::{SHARE_ALL, open_at, reopen, reopen_through};
use crate::reparse::{is_away, is_link};
use crate::walk::{Listing, Read as Listed, identity_of, query};

/// Room for some millions of files, which very few repositories have. The index is held in
/// memory as a whole, and one that is larger gives no answer.
const MOST_INDEX_BYTES: u64 = 256 << 20;
/// All names together. Version 4 writes only how a name differs from the one before, so that a
/// small index could stand for far more than memory holds.
const MOST_NAME_BYTES: usize = 256 << 20;
/// For the other files of a repository, which hold some lines.
/// What the indexes that have been read may take together before they are let go.
const MOST_KEPT_BYTES: usize = 512 << 20;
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
pub(crate) struct Git {
    /// By the folder of the repository, with what its index was when it was read; `None` for one
    /// that gave no answer.
    read: HashMap<PathBuf, (Stamp, Option<Index>)>,
    /// What `read` takes, and the most it may.
    kept: usize,
    room: usize,
}

impl Default for Git {
    fn default() -> Self {
        Self {
            read: HashMap::new(),
            kept: 0,
            room: MOST_KEPT_BYTES,
        }
    }
}

/// What tells that an index is the one that was read.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    size: u64,
    written: u64,
    /// `None` where the file system tells none.
    id: Option<[u8; 16]>,
}

/// The folder of a repository, held open.
struct Repository {
    folder: File,
    path: PathBuf,
}

/// The folders from the root of a volume to what a path leads to, all held open.
struct Chain {
    root: PathBuf,
    /// The root first, and last what the path leads to, which may be a file.
    items: Vec<File>,
}

impl Git {
    /// Whether the index of any repository around `folder` names it or anything below it.
    /// A folder that is a repository itself counts as tracked. `Some(false)` only where every
    /// repository on the way up says so; `None` where that is not known.
    pub(crate) fn tracks(&mut self, folder: &Path) -> Option<bool> {
        let chain = hold(folder).ok()?;
        let asked = chain.items.last()?;
        if !is_folder(asked) {
            return None;
        }
        // Names as the disk has them: a short name or one in another case would not be found in
        // an index.
        let names: Vec<OsString> = place_of(asked)
            .ok()?
            .split(|&unit| unit == u16::from(b'\\'))
            .filter(|name| !name.is_empty())
            .map(OsString::from_wide)
            .collect();
        let last = chain.items.len() - 1;
        if names.len() != last {
            return None;
        }
        if child(asked, ".git".as_ref()).ok()?.is_some() {
            return Some(true);
        }

        let mut known = true;
        // Where repositories lie between the folder and the one being asked.
        let mut nearer = Vec::new();
        for at in (0..last).rev() {
            let answer = match child(&chain.items[at], ".git".as_ref()) {
                Ok(None) => continue,
                Ok(Some(dot_git)) => {
                    let mut path = chain.root.clone();
                    path.extend(&names[..at]);
                    repository(&chain.items[at], &path, dot_git).and_then(|git| {
                        let inside = from_root(&names[at..])?;
                        let own: Option<Vec<String>> = nearer
                            .iter()
                            .map(|&deeper| from_root(&names[at..deeper]))
                            .collect();
                        self.ask(git, &inside, &own?)
                    })
                }
                Err(_) => None,
            };
            match answer {
                Some(true) => return Some(true),
                Some(false) => {}
                None => known = false,
            }
            nearer.push(at);
        }
        known.then_some(false)
    }

    /// What one repository says of `inside`, a folded path from the root of its work tree. `own`
    /// are those of the repositories in between.
    fn ask(&mut self, git: Repository, inside: &str, own: &[String]) -> Option<bool> {
        let entry = child(&git.folder, "index".as_ref()).ok()?;
        // Looked for after the index is open: whoever writes one has locked it before.
        if child(&git.folder, "index.lock".as_ref()).ok()?.is_some() {
            return None;
        }
        let Some(entry) = entry else {
            return never_committed(&git.folder).then_some(false);
        };
        let found = entry.metadata().ok()?;
        let stamp = Stamp {
            size: found.file_size(),
            written: found.last_write_time(),
            id: identity_of(&entry).map(|identity| identity.id),
        };
        if let Some((was, index)) = self.read.get(&git.path)
            && *was == stamp
        {
            return index.as_ref()?.tracks(inside, own);
        }
        let index = read_index(&git, &entry);
        let answer = index.as_ref().and_then(|index| index.tracks(inside, own));
        self.keep(git.path, stamp, index);
        answer
    }

    /// Keeps an index for the next question. When there is no more room all the others are let
    /// go, to be read again if they are asked for.
    fn keep(&mut self, path: PathBuf, stamp: Stamp, index: Option<Index>) {
        let cost = |path: &Path, index: &Option<Index>| {
            path.as_os_str().len() + index.as_ref().map_or(0, Index::bytes) + 128
        };
        if let Some((_, old)) = self.read.remove(&path) {
            self.kept -= cost(&path, &old);
        }
        let added = cost(&path, &index);
        if added > self.room {
            return;
        }
        if self.kept + added > self.room {
            self.read.clear();
            self.kept = 0;
        }
        self.kept += added;
        self.read.insert(path, (stamp, index));
    }
}

/// Names from the root of a work tree as an index has them, folded.
fn from_root(names: &[OsString]) -> Option<String> {
    let names: Option<Vec<&str>> = names.iter().map(|name| name.to_str()).collect();
    Some(fold(&names?.join("/")))
}

/// Opens what `path` leads to and every folder on the way, following links only to this
/// computer. Fails at a folder that would be fetched from the cloud, before anything in it.
fn hold(path: &Path) -> io::Result<Chain> {
    let mut path = path.to_path_buf();
    let mut links = 0;
    'link: loop {
        let mut components = path.components();
        let root = match local_root(components.next())? {
            Root::Folder(root) => root,
            Root::Network => return Err(io::ErrorKind::Unsupported.into()),
            Root::Substitute(target) => {
                links += 1;
                if links > MOST_LINKS {
                    return Err(io::ErrorKind::Unsupported.into());
                }
                path = target.join(components.skip(1).collect::<PathBuf>());
                continue;
            }
        };
        let top = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_NO_RECALL)
            .open(&root)?;
        let mut here = root.clone();
        let mut items = vec![top];
        while let Some(component) = components.next() {
            let name = match component {
                Component::RootDir | Component::CurDir => continue,
                Component::Normal(name) => name,
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            };
            let parent = &items[items.len() - 1];
            // Nothing is opened in a folder that is not wholly here.
            here_as_folder(parent)?;
            let item = child(parent, name)?.ok_or(io::ErrorKind::NotFound)?;
            let next = here.join(name);
            if let Some(target) = target_of(&item, &here, &next)? {
                links += 1;
                if links > MOST_LINKS {
                    return Err(io::ErrorKind::Unsupported.into());
                }
                path = target.join(components.collect::<PathBuf>());
                continue 'link;
            }
            here = next;
            items.push(item);
        }
        let last = &items[items.len() - 1];
        if is_folder(last) {
            here_as_folder(last)?;
        }
        return Ok(Chain { root, items });
    }
}

fn is_folder(item: &File) -> bool {
    item.metadata().is_ok_and(|found| found.is_dir())
}

/// Fails for a folder whose content is not on this disk.
fn here_as_folder(folder: &File) -> io::Result<()> {
    if is_away(folder.metadata()?.file_attributes(), 0) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(())
}

/// Opens what is called `name` in an open folder, without following it; `None` if nothing is.
fn child(folder: &File, name: &OsStr) -> io::Result<Option<File>> {
    match open_at(
        folder,
        name,
        FILE_READ_ATTRIBUTES,
        SHARE_ALL,
        FILE_OPEN_NO_RECALL,
    ) {
        Ok(item) => Ok(Some(item)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The repository that `dot_git`, found in the folder `parent` at `path`, is or names.
fn repository(parent: &File, path: &Path, dot_git: File) -> Option<Repository> {
    here_as_folder(parent).ok()?;
    let own = path.join(".git");
    let text = match target_of(&dot_git, path, &own).ok()? {
        Some(target) => {
            let mut chain = hold(&target).ok()?;
            let item = chain.items.pop()?;
            if is_folder(&item) {
                return Some(Repository {
                    folder: item,
                    path: target,
                });
            }
            read_open(&item, MOST_TEXT_BYTES).ok()?
        }
        None if is_folder(&dot_git) => {
            here_as_folder(&dot_git).ok()?;
            return Some(Repository {
                folder: dot_git,
                path: own,
            });
        }
        None => read_open(&dot_git, MOST_TEXT_BYTES).ok()?,
    };
    let text = String::from_utf8(text).ok()?;
    named_repository(path, text.strip_prefix("gitdir: ")?)
}

/// The folder that a file of Git names, relative to `base` or whole, if it is on this computer.
fn named_repository(base: &Path, text: &str) -> Option<Repository> {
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
    let folder = hold(&target).ok()?.items.pop()?;
    is_folder(&folder).then_some(Repository {
        folder,
        path: target,
    })
}

/// The whole of an open file of at most `most` bytes. Nothing is downloaded for it, and what
/// stands for another is not read.
fn read_open(item: &File, most: u64) -> io::Result<Vec<u8>> {
    let size = readable_size(item)?;
    if size > most {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let file = reopen_through(item, FILE_GENERIC_READ, SHARE_ALL, FILE_OPEN_NO_RECALL)?;
    let mut data = Vec::new();
    data.try_reserve_exact(size as usize)?;
    file.take(most + 1).read_to_end(&mut data)?;
    if data.len() as u64 > most {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(data)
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

/// The text of the file `name` of an open folder, `None` if there is none.
fn read_text(folder: &File, name: &str) -> io::Result<Option<String>> {
    let Some(item) = child(folder, name.as_ref())? else {
        return Ok(None);
    };
    String::from_utf8(read_open(&item, MOST_TEXT_BYTES)?)
        .map(Some)
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

/// The index of a repository, open as `entry`; `None` where it cannot tell.
fn read_index(git: &Repository, entry: &File) -> Option<Index> {
    // A linked worktree has its own index and the settings of its repository.
    let shared = read_text(&git.folder, "commondir").ok()?;
    let config = match &shared {
        Some(named) => read_text(&named_repository(&git.path, named)?.folder, "config"),
        None => read_text(&git.folder, "config"),
    };
    let hash = object_format(config.ok()?.as_deref().unwrap_or_default())?;
    parse(
        &read_open(entry, MOST_INDEX_BYTES).ok()?,
        hash,
        MOST_NAME_BYTES,
    )
}

/// Whether a repository has no commit yet, which without an index means that nothing was added
/// either. With commits, Git always leaves an index behind: a missing one has been deleted, is
/// being made anew or is kept elsewhere, and the files may well be tracked. So does a split
/// index without its own part, whose shared part is still there.
fn never_committed(git: &File) -> bool {
    let absent = |name: &str| matches!(child(git, name.as_ref()), Ok(None));
    // A linked worktree shares the commits of its repository, and is not asked further.
    let on_a_branch = read_text(git, "HEAD")
        .ok()
        .flatten()
        .is_some_and(|head| head.starts_with("ref: "));
    let no_refs = |name: &str| {
        let Ok(Some(refs)) = child(git, "refs".as_ref()) else {
            return absent("refs");
        };
        if here_as_folder(&refs).is_err() {
            return false;
        }
        match child(&refs, name.as_ref()) {
            Ok(Some(folder)) => matches!(any_name(&folder, |_| true), Ok(false)),
            found => matches!(found, Ok(None)),
        }
    };
    on_a_branch
        && ["commondir", "packed-refs", "reftable"]
            .into_iter()
            .all(absent)
        && ["heads", "remotes"].into_iter().all(no_refs)
        && matches!(
            any_name(git, |name| name
                .as_encoded_bytes()
                .to_ascii_lowercase()
                .starts_with(b"sharedindex.")),
            Ok(false)
        )
}

/// Whether an open folder has an entry whose name is `wanted`.
fn any_name(folder: &File, wanted: impl Fn(&OsStr) -> bool) -> io::Result<bool> {
    here_as_folder(folder)?;
    let access = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;
    let folder = reopen(folder, access, SHARE_ALL, FILE_OPEN_NO_RECALL)?;
    let mut listing = Listing::new(false);
    let mut buffer = vec![0u64; 8 * 1024];
    loop {
        match listing.read(&folder, &mut buffer)? {
            Listed::Entries(entries, damaged) => {
                if entries.iter().any(|entry| wanted(&entry.name)) {
                    return Ok(true);
                }
                if damaged > 0 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
            Listed::IdsRefused => {}
            Listed::End => return Ok(false),
        }
    }
}

/// The hash of a repository by its `config`; `None` for one that is not known. A value that goes
/// on on the next line is not put together, and counts as not known.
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

/// The names of an index, folded.
#[derive(Default)]
struct Index {
    /// Sorted. One that ends in `/` stands for all below it.
    names: Vec<String>,
    /// Those of them that are submodules, sorted too.
    submodules: Vec<String>,
    /// Those that have a part which may be a short name.
    short: Vec<String>,
}

impl Index {
    /// Whether anything is at `folder`, a folded path from the root of the work tree, or below.
    /// A submodule above it that is in `own` answers for itself and does not count. `None` if a
    /// short name among the entries may stand for the folder.
    fn tracks(&self, folder: &str, own: &[String]) -> Option<bool> {
        let among = |names: &[String], name: &str| {
            names
                .binary_search_by(|other| other.as_str().cmp(name))
                .is_ok()
        };
        let below = format!("{folder}/");
        let first = self.names.partition_point(|name| name < &below);
        let found = among(&self.names, folder)
            || self
                .names
                .get(first)
                .is_some_and(|name| name.starts_with(&below))
            || below.match_indices('/').any(|(at, _)| {
                let above = &below[..at];
                among(&self.names, &below[..=at])
                    || (at < folder.len()
                        && among(&self.submodules, above)
                        && !own.iter().any(|own| own == above))
            });
        if found {
            return Some(true);
        }
        let may_be_meant = self.short.iter().any(|name| {
            let covers = name.ends_with('/') || among(&self.submodules, name);
            let parts = name.trim_end_matches('/').split('/');
            let mut pairs = parts.clone().zip(folder.split('/'));
            (covers || parts.count() >= folder.split('/').count())
                && pairs
                    .clone()
                    .all(|(entry, asked)| entry == asked || is_short_name(entry))
                // Where all are the same, what was found above has had its say.
                && pairs.any(|(entry, asked)| entry != asked)
        });
        (!may_be_meant).then_some(false)
    }

    /// What it takes in memory, or thereabouts.
    fn bytes(&self) -> usize {
        [&self.names, &self.submodules, &self.short]
            .into_iter()
            .flatten()
            .map(|name| name.len() + size_of::<String>())
            .sum()
    }
}

/// Whether a name has the shape of the short names that Windows gives beside long ones: at most
/// eight characters ending in `~` and a number, and at most three after a dot.
fn is_short_name(name: &str) -> bool {
    let (base, extension) = name.split_once('.').unwrap_or((name, ""));
    let stem = base.trim_end_matches(|c: char| c.is_ascii_digit());
    stem.len() < base.len()
        && stem.ends_with('~')
        && base.chars().count() <= 8
        && extension.chars().count() <= 3
        && !extension.contains('.')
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
    let mut submodules = Vec::new();
    let mut short = Vec::new();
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
        if plain.is_some() != (kind == FOLDER)
            || plain
                .unwrap_or(whole)
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
        {
            return None;
        }
        let folded = fold(whole);
        name_bytes += folded.len();
        if name_bytes > most_name_bytes {
            return None;
        }
        if kind == GITLINK {
            submodules.push(folded.clone());
        }
        if folded.split('/').any(is_short_name) {
            short.push(folded.clone());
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
    submodules.sort_unstable();
    Some(Index {
        names,
        submodules,
        short,
    })
}

#[cfg(test)]
mod tests;

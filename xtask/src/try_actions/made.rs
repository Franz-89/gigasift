//! What a trial makes, one entry at a time and only where nothing is, with the identity of each,
//! so that nothing that came from elsewhere is moved with it.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::mem::{self, MaybeUninit};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use gigasift_core::record::Flags;
use gigasift_core::tree::Tree;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
    FileIdInfo, GetFileInformationByHandleEx,
};

/// Volume and file id; `None` if the question failed, or if what came back is no id.
pub(super) type Identity = Option<(u64, [u8; 16])>;

#[derive(PartialEq, Eq, Debug)]
struct Entry {
    folder: bool,
    id: (u64, [u8; 16]),
    /// Of a file.
    size: u64,
}

/// What the trial made, by path.
pub(super) struct Made {
    entries: BTreeMap<PathBuf, Entry>,
    identify: fn(&File) -> Identity,
}

impl Default for Made {
    fn default() -> Self {
        Self::identified_by(identity)
    }
}

impl Made {
    /// With `identify` for the question of which file a handle is of.
    pub(super) fn identified_by(identify: fn(&File) -> Identity) -> Self {
        Self {
            entries: BTreeMap::new(),
            identify,
        }
    }

    #[cfg(test)]
    pub(super) fn identify_by(&mut self, identify: fn(&File) -> Identity) {
        self.identify = identify;
    }

    /// Fails if anything is at `path`.
    pub(super) fn folder(&mut self, path: &Path) -> io::Result<()> {
        fs::create_dir(path)?;
        let (_, entry) = look(path, self.identify)?;
        self.entries.insert(path.to_owned(), entry);
        Ok(())
    }

    /// Fails, with nothing written, if anything is at `path`.
    pub(super) fn file(&mut self, path: &Path, content: &[u8]) -> io::Result<File> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(content)?;
        let entry = Entry {
            folder: false,
            id: known((self.identify)(&file))?,
            size: content.len() as u64,
        };
        self.entries.insert(path.to_owned(), entry);
        Ok(file)
    }

    /// Whether the folder at `root` holds what was made, and nothing else.
    pub(super) fn on_disk(&self, root: &Path) -> Result<(), String> {
        let other = |path: &Path| format!("{} is not as it was made", path.display());
        let mut pending = vec![root.to_owned()];
        let mut seen = 0;
        while let Some(path) = pending.pop() {
            let (link, found) = look(&path, self.identify).map_err(|_| other(&path))?;
            if link || self.entries.get(&path) != Some(&found) {
                return Err(other(&path));
            }
            seen += 1;
            if found.folder {
                for entry in fs::read_dir(&path).map_err(|_| other(&path))? {
                    pending.push(entry.map_err(|_| other(&path))?.path());
                }
            }
        }
        match seen == self.entries.len() {
            true => Ok(()),
            false => Err(format!("{} is not as it was made", root.display())),
        }
    }

    /// Whether the scan of the folder at `root` saw what was made, and nothing else. A scan by
    /// walking makes up the ids of folders, and of files too where `lasting` says no.
    pub(super) fn in_tree(
        &self,
        root: &Path,
        tree: &Tree,
        lasting: impl Fn(u64) -> bool,
    ) -> Result<(), String> {
        let other = |path: &Path| format!("{} is not as it was made", path.display());
        let mut pending = vec![tree.root()];
        let mut seen = 0;
        while let Some(node) = pending.pop() {
            let mut path = root.to_owned();
            for name in tree.path(node).iter().skip(1) {
                path.push(str::from_utf8(name).map_err(|_| other(root))?);
            }
            let made = self.entries.get(&path).ok_or_else(|| other(&path))?;
            let flags = tree.flags(node);
            let folder = flags.contains(Flags::DIRECTORY);
            let file_id = tree.file_id(node);
            let same_id = folder
                || !lasting(file_id)
                || u128::from_le_bytes(made.id.1) == u128::from(file_id);
            let same_size = folder || tree.own(node).logical == made.size;
            if flags.contains(Flags::LINK) || folder != made.folder || !same_id || !same_size {
                return Err(other(&path));
            }
            seen += 1;
            pending.extend(tree.children(node));
        }
        match seen == self.entries.len() {
            true => Ok(()),
            false => Err(other(root)),
        }
    }
}

/// Whether what is at `path` is a link, and what it is, asked of the entry itself.
fn look(path: &Path, identify: fn(&File) -> Identity) -> io::Result<(bool, Entry)> {
    let entry = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let found = entry.metadata()?;
    let folder = found.is_dir();
    // Only what stands for another name: a sync program marks what it keeps in other ways.
    let link = found.file_type().is_symlink();
    let entry = Entry {
        folder,
        id: known(identify(&entry))?,
        size: if folder { 0 } else { found.len() },
    };
    Ok((link, entry))
}

/// Without an identity nothing can be said to be what was made.
fn known(identity: Identity) -> io::Result<(u64, [u8; 16])> {
    identity.ok_or_else(|| io::Error::other("the disk does not tell one file from another"))
}

fn identity(file: &File) -> Identity {
    let mut info = MaybeUninit::<FILE_ID_INFO>::zeroed();
    // SAFETY: the handle is open and `info` is writable for the size passed.
    let read = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            info.as_mut_ptr().cast(),
            mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if read == 0 {
        return None;
    }
    // SAFETY: plain integers, zeroed before the call filled them.
    let info = unsafe { info.assume_init() };
    let id = info.FileId.Identifier;
    // All zeros or all ones stand for "no id".
    (id != [0; 16] && id != [0xff; 16]).then_some((info.VolumeSerialNumber, id))
}

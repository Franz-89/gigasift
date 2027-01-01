//! What a file is, as far as its name tells.

use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FileKind {
    Video,
    Image,
    Audio,
    Document,
    Archive,
    Program,
    /// Of the system itself, whatever its name ends with.
    System,
    Other,
}

impl FileKind {
    pub const ALL: [Self; 8] = [
        Self::Video,
        Self::Image,
        Self::Audio,
        Self::Document,
        Self::Archive,
        Self::Program,
        Self::System,
        Self::Other,
    ];

    /// By the name alone, so never [`Self::System`].
    pub fn of_name(name: &str) -> Self {
        by_name(name.as_bytes())
    }
}

const KINDS: [(FileKind, &[&str]); 6] = [
    (
        FileKind::Video,
        &[
            "3gp", "avi", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "mts", "ogv",
            "ts", "vob", "webm", "wmv",
        ],
    ),
    (
        FileKind::Image,
        &[
            "arw", "avif", "bmp", "cr2", "cr3", "dng", "exr", "gif", "heic", "heif", "ico", "jpeg",
            "jpg", "jxl", "kra", "nef", "orf", "png", "psb", "psd", "raf", "raw", "rw2", "svg",
            "tga", "tif", "tiff", "webp", "xcf",
        ],
    ),
    (
        FileKind::Audio,
        &[
            "aac", "aif", "aiff", "alac", "ape", "flac", "m4a", "m4b", "mid", "midi", "mp3", "oga",
            "ogg", "opus", "wav", "wma",
        ],
    ),
    (
        FileKind::Document,
        &[
            "azw3", "csv", "doc", "docx", "epub", "htm", "html", "key", "log", "md", "mobi",
            "numbers", "odp", "ods", "odt", "pages", "pdf", "ppt", "pptx", "pst", "rtf", "tex",
            "txt", "xls", "xlsb", "xlsm", "xlsx",
        ],
    ),
    (
        FileKind::Archive,
        &[
            "7z", "bz2", "cab", "dmg", "gz", "img", "iso", "jar", "lz4", "rar", "tar", "tbz",
            "tgz", "txz", "vdi", "vhd", "vhdx", "vmdk", "wim", "xz", "zip", "zst",
        ],
    ),
    (
        FileKind::Program,
        &[
            "apk",
            "app",
            "appx",
            "appxbundle",
            "bat",
            "cmd",
            "com",
            "deb",
            "dll",
            "dylib",
            "exe",
            "msi",
            "msix",
            "msixbundle",
            "msp",
            "ocx",
            "pkg",
            "ps1",
            "pyd",
            "rpm",
            "scr",
            "sh",
            "so",
        ],
    ),
];

/// The folders of Windows in the root of its volume, without regard to case.
const SYSTEM_FOLDERS: [&[u8]; 4] = [
    b"windows",
    b"$extend",
    b"system volume information",
    b"$winreagent",
];
/// What the memory of the computer is kept in, and the files of NTFS itself.
const SYSTEM_FILES: [&[u8]; 11] = [
    b"pagefile.sys",
    b"hiberfil.sys",
    b"swapfile.sys",
    b"$mft",
    b"$mftmirr",
    b"$logfile",
    b"$bitmap",
    b"$badclus",
    b"$secure",
    b"$upcase",
    b"$boot",
];

/// By the letters after the last dot. Not of files of the system.
fn by_name(name: &[u8]) -> FileKind {
    let Some(dot) = name.iter().rposition(|&byte| byte == b'.') else {
        return FileKind::Other;
    };
    // A name that is nothing but its ending says nothing.
    let ending = &name[dot + 1..];
    if dot == 0 || ending.is_empty() {
        return FileKind::Other;
    }
    KINDS
        .iter()
        .find(|(_, endings)| {
            (endings.iter()).any(|known| known.as_bytes().eq_ignore_ascii_case(ending))
        })
        .map_or(FileKind::Other, |(kind, _)| *kind)
}

/// Whether everything in this folder is of the system. Only where the whole volume was scanned:
/// its root is named after a drive.
pub(super) fn is_of_system(tree: &Tree, folder: NodeId) -> bool {
    let mut first = None;
    let mut node = folder;
    while let Some(parent) = tree.parent(node) {
        first = Some(node);
        node = parent;
    }
    first.is_some_and(|first| is_volume(tree) && is_one_of(tree.name(first), &SYSTEM_FOLDERS))
}

/// `in_system` is what [`is_of_system`] says of its folder.
pub(super) fn kind_of(tree: &Tree, file: NodeId, in_system: bool) -> FileKind {
    let name = tree.name(file);
    let top = tree.parent(file) == Some(tree.root());
    if in_system
        || tree.flags(file).contains(Flags::SYNTHETIC)
        || (top && is_volume(tree) && is_one_of(name, &SYSTEM_FILES))
    {
        FileKind::System
    } else {
        by_name(name)
    }
}

fn is_volume(tree: &Tree) -> bool {
    matches!(tree.name(tree.root()), [letter, b':'] | [letter, b':', b'\\']
        if letter.is_ascii_alphabetic())
}

fn is_one_of(name: &[u8], known: &[&[u8]]) -> bool {
    known.iter().any(|known| known.eq_ignore_ascii_case(name))
}

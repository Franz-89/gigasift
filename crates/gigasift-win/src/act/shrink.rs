//! Compresses files where they are, as Windows does for its own programs: a filter of Windows
//! reads them, and whoever opens one sees what was there before. Opening one to write brings it
//! back to its full size.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::{mem, ptr};

use gigasift_actions::{
    Failure, InPlace, InPlaceItem, InPlaceOutcome, InPlacePlan, InPlaceStop, Pressed, Unfit,
    Warning, run_in_place,
};
use gigasift_archive::{Platform as _, estimate_in_place};
use gigasift_core::scan::Progress;
use gigasift_core::tree::NodeId;
use windows_sys::Wdk::Storage::FileSystem::{FileFsSizeInformation, NtQueryVolumeInformationFile};
use windows_sys::Win32::Foundation::{
    ERROR_COMPRESSION_NOT_BENEFICIAL, ERROR_OBJECT_NOT_EXTERNALLY_BACKED,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_SPARSE_FILE,
    FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_PROVIDER_COMPRESSION_XPRESS8K, FILE_SHARE_READ, FILE_WRITE_ATTRIBUTES, WOF_PROVIDER_FILE,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};
use windows_sys::Win32::System::Ioctl::{
    FILE_PROVIDER_CURRENT_VERSION, FILE_PROVIDER_EXTERNAL_INFO_V1, FSCTL_DELETE_EXTERNAL_BACKING,
    FSCTL_SET_EXTERNAL_BACKING, WOF_CURRENT_VERSION, WOF_EXTERNAL_INFO,
};

use super::archive::{compressed_in_place, standard_info, volume_of_file};
use super::item::{Grip, Held, basic_info, failure, regrip};
use super::operate::{log_folder, open_log, places_now};
use super::{ArchivePlatform, NotBegun, WinPlatform, disk_path};
use crate::relative::SHARE_ALL;
use crate::volume::QuietErrors;
use crate::walk::os_name;

#[cfg(test)]
mod tests;

/// Opened only while no one else can write, and only by who may. Windows checks no right when it
/// compresses, so this asks for that of changing the attributes, which goes with that of writing.
/// Asking to write the content itself would bring a compressed file back.
const PRESSING: Grip = Grip {
    access: FILE_GENERIC_READ | FILE_WRITE_ATTRIBUTES,
    share: FILE_SHARE_READ,
};

/// The methods of Windows from the fastest to the smallest are XPRESS of 4, 8 and 16 KiB and LZX.
/// This one is read fast and is close to the third in size.
const METHOD: u32 = FILE_PROVIDER_COMPRESSION_XPRESS8K;

#[repr(C)]
struct Backing {
    wof: WOF_EXTERNAL_INFO,
    file: FILE_PROVIDER_EXTERNAL_INFO_V1,
}

fn control(file: &File, code: u32, input: Option<&Backing>) -> io::Result<()> {
    let length = input.map_or(0, |_| mem::size_of::<Backing>() as u32);
    let input = input.map_or(ptr::null(), |input| ptr::from_ref(input).cast());
    let mut returned = 0;
    // SAFETY: the handle is open and synchronous, `input` is null or readable for `length`, and
    // there is no output but the count.
    let done = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            code,
            input,
            length,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn is_code(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code as i32)
}

fn compress(file: &File) -> Result<Pressed, Failure> {
    let attributes = basic_info(file).map_err(failure)?.FileAttributes;
    if attributes & (FILE_ATTRIBUTE_ENCRYPTED | FILE_ATTRIBUTE_SPARSE_FILE) != 0 {
        return Ok(Pressed::Special);
    }
    // The older compression of NTFS would be lost when the file is brought back.
    if attributes & FILE_ATTRIBUTE_COMPRESSED != 0 || compressed_in_place(file) {
        return Ok(Pressed::Already);
    }
    let backing = Backing {
        wof: WOF_EXTERNAL_INFO {
            Version: WOF_CURRENT_VERSION,
            Provider: WOF_PROVIDER_FILE,
        },
        file: FILE_PROVIDER_EXTERNAL_INFO_V1 {
            Version: FILE_PROVIDER_CURRENT_VERSION,
            Algorithm: METHOD,
            Flags: 0,
        },
    };
    match control(file, FSCTL_SET_EXTERNAL_BACKING, Some(&backing)) {
        Ok(()) => Ok(Pressed::Done),
        Err(error) if is_code(&error, ERROR_COMPRESSION_NOT_BENEFICIAL) => Ok(Pressed::NotSmaller),
        Err(error) => Err(failure(error)),
    }
}

fn decompress(file: &File) -> Result<Pressed, Failure> {
    if !compressed_in_place(file) {
        return Ok(Pressed::Already);
    }
    match control(file, FSCTL_DELETE_EXTERNAL_BACKING, None) {
        Ok(()) => Ok(Pressed::Done),
        Err(error) if is_code(&error, ERROR_OBJECT_NOT_EXTERNALLY_BACKED) => Ok(Pressed::Already),
        Err(error) => Err(failure(error)),
    }
}

/// `FILE_FS_SIZE_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct VolumeUnits {
    total: i64,
    free: i64,
    sectors_per_unit: u32,
    bytes_per_sector: u32,
}

/// The unit in which the volume of the file gives its space.
fn allocation_unit(file: &File) -> io::Result<u64> {
    let mut status = IO_STATUS_BLOCK::default();
    let mut sizes = VolumeUnits::default();
    // SAFETY: the handle is open and synchronous, and both outputs are writable, the second for
    // the size passed.
    let told = unsafe {
        NtQueryVolumeInformationFile(
            file.as_raw_handle(),
            &mut status,
            (&raw mut sizes).cast(),
            mem::size_of_val(&sizes) as u32,
            FileFsSizeInformation,
        )
    };
    let unit = u64::from(sizes.sectors_per_unit) * u64::from(sizes.bytes_per_sector);
    if told < 0 || unit == 0 {
        return Err(io::Error::other("the unit of the volume is unknown"));
    }
    Ok(unit)
}

impl InPlace for WinPlatform {
    fn on_disk(&self, held: &Held) -> Result<u64, Failure> {
        let sizes = standard_info(held.item()).map_err(failure)?;
        let size = |size: i64| u64::try_from(size).unwrap_or(0);
        // NTFS sets room aside for a file that was just written, and gives it back once closed.
        let unit = allocation_unit(held.item()).map_err(failure)?;
        let full = size(sizes.EndOfFile).checked_next_multiple_of(unit);
        Ok(size(sizes.AllocationSize).min(full.unwrap_or(u64::MAX)))
    }

    fn compress(&self, held: &Held) -> Result<Pressed, Failure> {
        let _quiet = QuietErrors::new();
        compress(&regrip(held.item(), PRESSING)?)
    }

    fn decompress(&self, held: &Held) -> Result<Pressed, Failure> {
        let _quiet = QuietErrors::new();
        decompress(&regrip(held.item(), PRESSING)?)
    }

    fn free_space(&self) -> Result<u64, Failure> {
        ArchivePlatform
            .free_space(Path::new(&self.root))
            .map_err(failure)
    }
}

impl WinPlatform {
    /// Whether Windows can compress files where they are on this disk: only on NTFS, and never
    /// for a share.
    pub fn compresses_in_place(&self) -> bool {
        let _quiet = QuietErrors::new();
        !self.shared
            && super::item::open_root(&self.root)
                .and_then(|(folder, _)| volume_of_file(&folder))
                .is_ok_and(|system| system.name.eq_ignore_ascii_case("NTFS"))
    }
}

/// Carries out a plan on the disk it was made for, and writes it in the log of operations. The
/// protected places are read anew: nothing is done if one of them no longer allows an item.
///
/// The tree is not brought up to date. The sizes on the disk of what was done are right again
/// after a refresh or a new scan.
pub fn operate_in_place(
    platform: &WinPlatform,
    plan: &InPlacePlan<'_>,
    progress: &Progress,
) -> io::Result<InPlaceOutcome> {
    let tree = plan.tree();
    if tree.number() != platform.tree_number {
        return Err(NotBegun::OtherScan.into());
    }
    if !platform.compresses_in_place() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let root = PathBuf::from(os_name(tree.name(tree.root())));
    let places = places_now(tree, &root)?;
    let chosen: Vec<NodeId> = plan.items().iter().map(|item| item.node).collect();
    let now = InPlacePlan::new(tree, &places, plan.way(), &chosen).map_err(io::Error::other)?;
    if let Some(&(node, why)) = now.refused().first() {
        let path = disk_path(&tree.path(node));
        return Err(match why {
            Unfit::Guard(refusal) => NotBegun::Protected {
                node,
                path,
                refusal,
            }
            .into(),
            Unfit::Synced(at) => NotBegun::Warned {
                node,
                path,
                warning: Warning::InSynced(at),
            }
            .into(),
            Unfit::Link => io::ErrorKind::InvalidInput.into(),
        });
    }
    in_place(
        platform,
        plan,
        &log_folder().map_err(NotBegun::Log)?,
        progress,
    )
}

/// [`operate_in_place`] for a plan that is allowed, with the log in `folder`.
fn in_place(
    platform: &WinPlatform,
    plan: &InPlacePlan<'_>,
    folder: &Path,
    progress: &Progress,
) -> io::Result<InPlaceOutcome> {
    let (_held, mut journal) = open_log(folder).map_err(NotBegun::Log)?;
    let mut outcome = run_in_place(plan, platform, &mut journal, progress);
    if let Err(error) = journal.finish()
        && outcome.stopped.is_none()
    {
        let unrecorded = true;
        outcome.stopped = Some(InPlaceStop::Ledger { error, unrecorded });
    }
    Ok(outcome)
}

/// What the files of an item would take on the disk if compressed, from samples of them. It only
/// reads, and nothing that is in the cloud. `None` if cancelled.
pub fn estimate_item(
    plan: &InPlacePlan<'_>,
    item: &InPlaceItem,
    progress: &Progress,
) -> Option<u64> {
    let _quiet = QuietErrors::new();
    let tree = plan.tree();
    // One compressed already stays as it is.
    let (done, full): (Vec<NodeId>, Vec<NodeId>) = item
        .files
        .iter()
        .partition(|&&file| tree.own(file).allocated < tree.own(file).logical);
    let done = done.iter().map(|&file| tree.own(file).allocated);
    let sizes: Vec<u64> = full.iter().map(|&file| tree.own(file).logical).collect();
    let read = &mut |file: usize, offset: u64, buffer: &mut [u8]| {
        let file = OpenOptions::new()
            .access_mode(FILE_GENERIC_READ)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_OPEN_NO_RECALL | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(disk_path(&tree.path(full[file])))?;
        file.seek_read(buffer, offset)
    };
    let pressed = estimate_in_place(&sizes, read, progress)?;
    Some(done.fold(pressed, u64::saturating_add))
}

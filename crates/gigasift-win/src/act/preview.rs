//! A small picture of an image on the disk, made by the components of Windows.

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapFrameDecode,
    IWICBitmapSource, IWICImagingFactory, WICBitmapCacheOnLoad, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeMedianCut,
    WICBitmapTransformFlipHorizontal, WICBitmapTransformFlipVertical, WICBitmapTransformOptions,
    WICBitmapTransformRotate0, WICBitmapTransformRotate90, WICBitmapTransformRotate180,
    WICBitmapTransformRotate270, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToUInt16;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::{PCWSTR, w};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, SYNCHRONIZE,
};
use windows_sys::Win32::System::SystemServices::{IO_REPARSE_TAG_DEDUP, IO_REPARSE_TAG_WOF};

use gigasift_app::duplicates::{CopyFile, Picture, Previewer};

use super::dupes::Form;
use super::item::{basic_info, io_error, listed};
use super::operate::disk_path;
use crate::ntfs::record;
use crate::reparse::{is_away, is_cloud};
use crate::walk;

/// A longer file is not read for a preview.
const LARGEST_FILE: u64 = 64 << 20;
/// Nor is one that says it has more pixels than this, as a few bytes can claim any number.
const MOST_PIXELS: u64 = 150_000_000;
/// The `Orientation` that a camera writes in its photos.
const ORIENTATION: PCWSTR = w!("/app1/ifd/{ushort=274}");

pub(crate) struct WinPreviewer;

impl Previewer for WinPreviewer {
    fn preview(&self, file: &CopyFile, width: u32, height: u32) -> Option<Picture> {
        preview(file, width, height).ok()
    }
}

/// The image in `file`, made to fit `width` and `height`. An error if it is no longer the file
/// that was scanned, if it is not all on this disk, or if Windows cannot read it as an image.
/// It can take long: call it off the UI thread.
fn preview(file: &CopyFile, width: u32, height: u32) -> io::Result<Picture> {
    let content = read(file)?;
    if !is_image(&content) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let _com = Com::enter()?;
    Ok(decode(&content, width.max(1), height.max(1))?)
}

fn read(wanted: &CopyFile) -> io::Result<Vec<u8>> {
    let changed = || io::Error::other("it is not what was scanned");
    let away = || io::Error::other("it is not all on this disk");
    if wanted.size == 0 || wanted.size > LARGEST_FILE {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let path = disk_path(&wanted.parts);
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::ErrorKind::InvalidFilename.into());
    };
    // Only the listing tells all about the cloud, and it has to be known before the file is open.
    let folder = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | SYNCHRONIZE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)?;
    let entry = listed(&folder, name).map_err(io_error)?;
    if is_away(entry.attributes, entry.tag) {
        return Err(away());
    }
    // The two ways of scanning differ on files without a date.
    let dates = [
        walk::unix_time(entry.written),
        record::unix_time(entry.written as u64),
    ];
    if entry.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
        || entry.logical != wanted.size
        || !dates.contains(&wanted.modified)
    {
        return Err(changed());
    }

    let mut file = open(&path, FILE_FLAG_OPEN_REPARSE_POINT)?;
    let form = Form::of(&file)?;
    match form.point {
        _ if form.away => return Err(away()),
        // Windows makes their content of what the disk holds.
        Some(IO_REPARSE_TAG_WOF | IO_REPARSE_TAG_DEDUP) => file = open(&path, 0)?,
        Some(tag) if !is_cloud(tag) => return Err(changed()),
        _ => {}
    }
    let mut content = Vec::with_capacity(wanted.size as usize);
    (&file).take(wanted.size + 1).read_to_end(&mut content)?;
    if content.len() as u64 != wanted.size
        || basic_info(&file)?.LastWriteTime != entry.written
        || Form::of(&file)?.away
    {
        return Err(changed());
    }
    Ok(content)
}

/// Asks for nothing to be brought back from a cloud.
fn open(path: &Path, flags: u32) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_NO_RECALL | flags)
        .open(path)
}

/// By its first bytes, as a name says nothing. What is not one of these never reaches a decoder.
fn is_image(content: &[u8]) -> bool {
    let brand = content.get(4..12).unwrap_or_default();
    let starts = |magic: &[u8]| content.starts_with(magic);
    starts(b"\xFF\xD8\xFF")
        || starts(b"\x89PNG\r\n\x1A\n")
        || starts(b"GIF8")
        || starts(b"BM")
        || starts(b"II*\0")
        || starts(b"MM\0*")
        || starts(b"RIFF") && content.get(8..12) == Some(b"WEBP")
        || [b"ftypheic", b"ftypheix", b"ftypmif1", b"ftypavif"]
            .iter()
            .any(|known| brand == &known[..])
}

struct Com;

impl Com {
    fn enter() -> io::Result<Self> {
        // SAFETY: This initializes COM on the calling thread, and the drop balances it.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: This balances a successful initialization on this thread.
        unsafe { CoUninitialize() };
    }
}

fn decode(content: &[u8], width: u32, height: u32) -> windows::core::Result<Picture> {
    // SAFETY: COM is initialized on this thread. All the objects are dropped before the end of
    // this function, and so before `content`, which the stream reads without copying it.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(content)?;
        let decoder = factory.CreateDecoderFromStream(
            &stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        let frame = decoder.GetFrame(0)?;
        let (mut from_width, mut from_height) = (0, 0);
        frame.GetSize(&mut from_width, &mut from_height)?;
        if u64::from(from_width) * u64::from(from_height) > MOST_PIXELS
            || from_width == 0
            || from_height == 0
        {
            return Err(io::Error::from(io::ErrorKind::FileTooLarge).into());
        }
        let turn = turn_of(&frame);
        let lying = turn.0 & 1 != 0;
        let (room_width, room_height) = if lying {
            (height, width)
        } else {
            (width, height)
        };
        let (to_width, to_height) = fitted(from_width, from_height, room_width, room_height);
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(&frame, to_width, to_height, WICBitmapInterpolationModeFant)?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            &scaler,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeMedianCut,
        )?;
        // Turning asks for the rows out of order.
        let small = factory.CreateBitmapFromSource(&converter, WICBitmapCacheOnLoad)?;
        let turned = factory.CreateBitmapFlipRotator()?;
        turned.Initialize(&small, turn)?;
        pixels(&turned.into())
    }
}

/// # Safety
///
/// COM must be initialized on this thread.
unsafe fn pixels(source: &IWICBitmapSource) -> windows::core::Result<Picture> {
    let (mut width, mut height) = (0, 0);
    // SAFETY: Both slots are writable, and the buffer is as long as its rows say.
    unsafe {
        source.GetSize(&mut width, &mut height)?;
        let mut pixels = vec![0; width as usize * height as usize * 4];
        source.CopyPixels(std::ptr::null(), width * 4, &mut pixels)?;
        Ok(Picture {
            width,
            height,
            pixels,
        })
    }
}

/// How a photo is to be turned to stand upright. Most images say nothing of it.
fn turn_of(frame: &IWICBitmapFrameDecode) -> WICBitmapTransformOptions {
    // SAFETY: COM is initialized on this thread, and the value is written before it is read.
    let said = unsafe {
        frame.GetMetadataQueryReader().and_then(|reader| {
            let mut value = Default::default();
            reader.GetMetadataByName(ORIENTATION, &mut value)?;
            PropVariantToUInt16(&value)
        })
    };
    let both = |turn: WICBitmapTransformOptions, flip: WICBitmapTransformOptions| {
        WICBitmapTransformOptions(turn.0 | flip.0)
    };
    match said {
        Ok(2) => WICBitmapTransformFlipHorizontal,
        Ok(3) => WICBitmapTransformRotate180,
        Ok(4) => WICBitmapTransformFlipVertical,
        Ok(5) => both(
            WICBitmapTransformRotate270,
            WICBitmapTransformFlipHorizontal,
        ),
        Ok(6) => WICBitmapTransformRotate90,
        Ok(7) => both(WICBitmapTransformRotate90, WICBitmapTransformFlipHorizontal),
        Ok(8) => WICBitmapTransformRotate270,
        _ => WICBitmapTransformRotate0,
    }
}

/// The largest size of the same shape that fits the room. A small image is not made larger.
fn fitted(width: u32, height: u32, room_width: u32, room_height: u32) -> (u32, u32) {
    if width <= room_width && height <= room_height {
        return (width, height);
    }
    let [w, h, rw, rh] = [width, height, room_width, room_height].map(u64::from);
    let (to_width, to_height) = if w * rh > h * rw {
        (rw, h * rw / w)
    } else {
        (w * rh / h, rh)
    };
    (to_width.max(1) as u32, to_height.max(1) as u32)
}

#[cfg(test)]
mod tests;

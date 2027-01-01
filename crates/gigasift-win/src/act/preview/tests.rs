use std::ffi::OsStr;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::time::{Duration, UNIX_EPOCH};

use tempfile::TempDir;
use windows::Win32::Graphics::Imaging::{
    GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, IWICBitmapFrameEncode,
    WICBitmapEncoderNoCache,
};
use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, SetFileAttributesW};

use super::*;

const DATE: i64 = 1_700_000_000;
const BLUE: [u8; 3] = [255, 0, 0];
const RED: [u8; 3] = [0, 0, 255];

/// A bitmap of 24 bits a pixel, with its left half blue and the rest red.
fn bitmap(width: u32, height: u32) -> Vec<u8> {
    let row = (width as usize * 3).next_multiple_of(4);
    let mut file = header(width, height, (row * height as usize) as u32);
    for _ in 0..height {
        let start = file.len();
        for x in 0..width {
            file.extend(if x < width / 2 { BLUE } else { RED });
        }
        file.resize(start + row, 0);
    }
    file
}

fn header(width: u32, height: u32, length: u32) -> Vec<u8> {
    let mut file = b"BM".to_vec();
    for field in [54u32.saturating_add(length), 0, 54, 40, width, height] {
        file.extend(field.to_le_bytes());
    }
    file.extend(1u16.to_le_bytes());
    file.extend(24u16.to_le_bytes());
    for field in [0u32, length, 0, 0, 0, 0] {
        file.extend(field.to_le_bytes());
    }
    file
}

/// As a camera writes a photo that was taken with this orientation. The first quarter of what it
/// writes is blue, and the rest red.
fn photo(folder: &Path, width: u32, height: u32, orientation: u8) -> Vec<u8> {
    let path = folder.join("made.jpg");
    let _com = Com::enter().unwrap();
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let first = |x, y| x < width / 2 && y < height / 2;
    let places = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
    let pixels: Vec<u8> = places
        .flat_map(|(x, y)| if first(x, y) { BLUE } else { RED })
        .collect();
    // SAFETY: COM is initialized, and the name and the pixels outlive every call.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
        let stream = factory.CreateStream().unwrap();
        stream
            .InitializeFromFilename(PCWSTR(name.as_ptr()), GENERIC_WRITE)
            .unwrap();
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())
            .unwrap();
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .unwrap();
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        encoder
            .CreateNewFrame(&mut frame, std::ptr::null_mut())
            .unwrap();
        let frame = frame.unwrap();
        frame.Initialize(None).unwrap();
        frame.SetSize(width, height).unwrap();
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format).unwrap();
        frame.WritePixels(height, width * 3, &pixels).unwrap();
        frame.Commit().unwrap();
        encoder.Commit().unwrap();
    }
    let made = fs::read(&path).unwrap();
    let mut exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
    exif.extend([orientation, 0, 0, 0, 0, 0, 0]);
    let mut file = made[..2].to_vec();
    file.extend([0xFF, 0xE1]);
    file.extend((exif.len() as u16 + 2).to_be_bytes());
    file.extend(exif);
    file.extend(&made[2..]);
    file
}

/// Writes it with a date, and describes it as its scan would.
fn written(folder: &TempDir, name: &str, content: &[u8]) -> CopyFile {
    let path = folder.path().join(name);
    fs::write(&path, content).unwrap();
    let file = File::options().write(true).open(&path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(DATE as u64))
        .unwrap();
    let parts = [folder.path().as_os_str(), OsStr::new(name)];
    CopyFile {
        parts: parts.map(|part| part.as_encoded_bytes().to_vec()).to_vec(),
        size: content.len() as u64,
        modified: DATE,
    }
}

fn pixel(picture: &Picture, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * picture.width + x) * 4) as usize;
    picture.pixels[at..at + 4].try_into().unwrap()
}

#[test]
fn an_image_is_made_to_fit_and_never_larger() {
    let folder = tempfile::tempdir().unwrap();
    let file = written(&folder, "wide.bmp", &bitmap(400, 200));
    let picture = preview(&file, 100, 100).unwrap();
    assert_eq!((picture.width, picture.height), (100, 50));
    assert_eq!(picture.pixels.len(), 100 * 50 * 4);
    assert_eq!(pixel(&picture, 10, 25), [255, 0, 0, 255]);
    assert_eq!(pixel(&picture, 90, 25), [0, 0, 255, 255]);

    let small = written(&folder, "small", &bitmap(8, 4));
    let picture = preview(&small, 100, 100).unwrap();
    assert_eq!((picture.width, picture.height), (8, 4));
}

#[test]
fn a_photo_stands_upright() {
    let folder = tempfile::tempdir().unwrap();
    let blue = |[blue, _, red, _]: [u8; 4]| blue > 200 && red < 60;
    // Where the first quarter belongs, for each way of holding the camera.
    let (left, right, top, bottom) = (false, true, false, true);
    let corners = [
        (left, top),
        (right, top),
        (right, bottom),
        (left, bottom),
        (left, top),
        (right, top),
        (right, bottom),
        (left, bottom),
    ];
    for (corner, orientation) in corners.into_iter().zip(1..) {
        let photo = photo(folder.path(), 160, 80, orientation);
        let file = written(&folder, "photo.jpg", &photo);
        let picture = preview(&file, 80, 80).unwrap();
        let (width, height) = if orientation < 5 { (80, 40) } else { (40, 80) };
        assert_eq!((picture.width, picture.height), (width, height));
        for at in [(left, top), (right, top), (left, bottom), (right, bottom)] {
            let place = |far, length| if far { length * 3 / 4 } else { length / 4 };
            let color = pixel(&picture, place(at.0, width), place(at.1, height));
            assert_eq!(blue(color), at == corner, "{orientation}, {at:?}");
        }
    }
}

#[test]
fn what_is_no_whole_image_gives_an_error() {
    let folder = tempfile::tempdir().unwrap();
    let cut = &photo(folder.path(), 160, 80, 1)[..60];
    for (name, content) in [
        ("text.png", &b"not an image at all"[..]),
        ("cut.jpg", cut),
        // As many pixels as a few bytes can claim.
        ("huge.bmp", &header(60_000, 60_000, 0)),
        ("none.bmp", &header(0, 0, 0)),
    ] {
        let file = written(&folder, name, content);
        assert!(preview(&file, 100, 100).is_err(), "{name}");
    }
}

#[test]
fn a_file_that_changed_or_is_in_the_cloud_is_not_opened() {
    let folder = tempfile::tempdir().unwrap();
    let file = written(&folder, "photo.bmp", &bitmap(8, 8));
    assert!(preview(&file, 9, 9).is_ok());
    for changed in [
        CopyFile {
            size: file.size + 1,
            ..file.clone()
        },
        CopyFile {
            modified: DATE + 1,
            ..file.clone()
        },
    ] {
        assert!(preview(&changed, 9, 9).is_err());
    }

    let path = folder.path().join("photo.bmp");
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the name ends with a zero.
    assert_ne!(
        unsafe { SetFileAttributesW(name.as_ptr(), FILE_ATTRIBUTE_OFFLINE) },
        0
    );
    let why = preview(&file, 9, 9).unwrap_err();
    assert!(why.to_string().contains("not all on this disk"), "{why}");

    fs::remove_file(&path).unwrap();
    assert!(preview(&file, 9, 9).is_err());
}

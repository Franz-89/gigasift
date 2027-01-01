//! What the figures were measured on. Nothing that tells this PC from another of its kind.

use std::fmt::Write;
use std::fs::OpenOptions;
use std::mem;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::ptr;
use std::thread;

use gigasift_win::volume::Volume;
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR,
    STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

pub fn describe(volume: &Volume) -> String {
    let processor = processor().unwrap_or_else(|| "unknown".to_string());
    let threads = thread::available_parallelism().map_or(0, |count| count.get());
    let disk = match volume.rotational {
        Some(true) => "rotational",
        Some(false) => "SSD",
        None => "unknown kind",
    };
    let bus = bus(&volume.root).map_or("unknown", bus_name);
    let mut out = String::from("| Machine | |\n|---|---|\n");
    let _ = write!(
        out,
        "| Processor | {processor} |\n\
         | Logical processors | {threads} |\n\
         | Memory (GiB) | {:.0} |\n\
         | Disk | {disk}, {bus} |\n",
        memory() as f64 / (1u64 << 30) as f64,
    );
    out
}

fn processor() -> Option<String> {
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let key = wide(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0");
    let value = wide("ProcessorNameString");
    let mut name = [0u16; 128];
    let mut size = mem::size_of_val(&name) as u32;
    // SAFETY: both names are null-terminated and `name` is writable for `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            name.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    let end = name.iter().position(|&unit| unit == 0)?;
    // Kept from breaking the table.
    let name = String::from_utf16_lossy(&name[..end]).replace('|', " ");
    Some(name.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn memory() -> u64 {
    let mut status = MEMORYSTATUSEX {
        dwLength: mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` is writable and states its own size.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return 0;
    }
    status.ullTotalPhys
}

/// How the disk of a drive is attached; `None` if Windows does not say.
fn bus(root: &str) -> Option<i32> {
    // Opened without any right: enough to ask what it is.
    let device = OpenOptions::new()
        .access_mode(0)
        .open(format!(r"\\.\{}", root.trim_end_matches('\\')))
        .ok()?;
    let question = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    // Only the fixed part is taken: what follows it names the disk.
    let mut answer = STORAGE_DEVICE_DESCRIPTOR::default();
    let mut written = 0;
    // SAFETY: the handle is open, both structures are valid for the sizes passed and the call
    // is synchronous.
    let answered = unsafe {
        DeviceIoControl(
            device.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const question).cast(),
            mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            (&raw mut answer).cast(),
            mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() as u32,
            &mut written,
            ptr::null_mut(),
        )
    };
    let needed = mem::offset_of!(STORAGE_DEVICE_DESCRIPTOR, RawPropertiesLength);
    (answered != 0 && written as usize >= needed).then_some(answer.BusType)
}

/// The values of `STORAGE_BUS_TYPE`.
fn bus_name(bus: i32) -> &'static str {
    match bus {
        1 => "SCSI",
        2 => "ATAPI",
        3 => "ATA",
        7 => "USB",
        8 => "RAID",
        9 => "iSCSI",
        10 => "SAS",
        11 => "SATA",
        12 => "SD",
        13 => "MMC",
        14 | 15 => "virtual",
        16 => "Storage Spaces",
        17 => "NVMe",
        _ => "other bus",
    }
}

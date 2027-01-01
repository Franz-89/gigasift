//! Reading the registry of Windows. Nothing here writes to it.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::ptr;

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS,
};
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::System::Registry::{
    HKEY, KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegEnumKeyExW, RegEnumValueW,
    RegOpenKeyExW, RegQueryValueExW,
};

/// A folder as some source names it.
#[derive(Debug, PartialEq)]
pub(crate) struct Written {
    pub text: OsString,
    /// The variables in it are meant to be expanded.
    pub expands: bool,
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

impl Written {
    /// With its variables replaced, where that is meant and possible.
    pub fn whole(self) -> OsString {
        let units: Vec<u16> = self.text.encode_wide().collect();
        let expanded = self.expands.then(|| expanded(&units)).flatten();
        expanded.map_or(self.text, |units| OsString::from_wide(&units))
    }
}

/// With the variables in it replaced. `None` if Windows cannot tell them.
pub(crate) fn expanded(units: &[u16]) -> Option<Vec<u16>> {
    let source: Vec<u16> = units.iter().copied().chain([0]).collect();
    let mut buffer = vec![0u16; 512];
    loop {
        // SAFETY: `source` is null-terminated and `buffer` is writable for the length passed.
        let needed = unsafe {
            ExpandEnvironmentStringsW(source.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32)
        } as usize;
        // No path is longer than this.
        if needed == 0 || needed > 1 << 16 {
            return None;
        }
        if needed <= buffer.len() {
            buffer.truncate(needed - 1);
            return Some(buffer);
        }
        buffer.resize(needed, 0);
    }
}

/// An open key of the registry.
pub(crate) struct Key(pub HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by `Key::open`, which is its only owner.
        unsafe { RegCloseKey(self.0) };
    }
}

fn registry_error(code: u32) -> io::Error {
    io::Error::from_raw_os_error(code as i32)
}

impl Key {
    /// `None` if there is no such key.
    pub fn open(parent: HKEY, path: &OsStr, view: u32) -> io::Result<Option<Self>> {
        let path = wide(path);
        let mut key = ptr::null_mut();
        // SAFETY: `parent` is open, `path` is null-terminated and `key` is writable.
        let code = unsafe { RegOpenKeyExW(parent, path.as_ptr(), 0, KEY_READ | view, &mut key) };
        match code {
            ERROR_SUCCESS => Ok(Some(Self(key))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            code => Err(registry_error(code)),
        }
    }

    pub fn subkeys(&self) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        // The longest name of a key, with its null.
        let mut name = [0u16; 256];
        for index in 0.. {
            let mut length = name.len() as u32;
            // SAFETY: the key is open, `name` is writable for `length` and the
            // other outputs are not wanted.
            let code = unsafe {
                RegEnumKeyExW(
                    self.0,
                    index,
                    name.as_mut_ptr(),
                    &mut length,
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            match code {
                ERROR_SUCCESS => names.push(OsString::from_wide(&name[..length as usize])),
                ERROR_NO_MORE_ITEMS => break,
                code => return Err(registry_error(code)),
            }
        }
        Ok(names)
    }

    /// A value that is text; `None` if there is none, and `InvalidData` if it is
    /// of another type.
    pub fn text(&self, name: &OsStr) -> io::Result<Option<Written>> {
        let name = wide(name);
        let mut data = vec![0u16; 512];
        loop {
            let mut kind = 0;
            let mut size = (data.len() * 2) as u32;
            // SAFETY: the key is open, `name` is null-terminated and `data` is
            // writable for `size` bytes.
            let code = unsafe {
                RegQueryValueExW(
                    self.0,
                    name.as_ptr(),
                    ptr::null(),
                    &mut kind,
                    data.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            match code {
                ERROR_SUCCESS => {
                    return value_text(kind, &data[..size as usize / 2])
                        .map_err(|()| io::ErrorKind::InvalidData.into());
                }
                ERROR_FILE_NOT_FOUND => return Ok(None),
                ERROR_MORE_DATA => data.resize(size as usize / 2 + 1, 0),
                code => return Err(registry_error(code)),
            }
        }
    }

    /// The bytes of a value and its type; `None` if there is none.
    pub fn bytes(&self, name: &OsStr) -> io::Result<Option<(u32, Vec<u8>)>> {
        let name = wide(name);
        let mut data = vec![0u8; 256];
        loop {
            let mut kind = 0;
            let mut size = data.len() as u32;
            // SAFETY: the key is open, `name` is null-terminated and `data` is
            // writable for `size` bytes.
            let code = unsafe {
                RegQueryValueExW(
                    self.0,
                    name.as_ptr(),
                    ptr::null(),
                    &mut kind,
                    data.as_mut_ptr(),
                    &mut size,
                )
            };
            match code {
                ERROR_SUCCESS => {
                    data.truncate(size as usize);
                    return Ok(Some((kind, data)));
                }
                ERROR_FILE_NOT_FOUND => return Ok(None),
                ERROR_MORE_DATA => data.resize(size as usize, 0),
                code => return Err(registry_error(code)),
            }
        }
    }

    /// A value that is a number of 32 bits; `None` if there is none or it is of another type.
    pub fn number(&self, name: &OsStr) -> io::Result<Option<u32>> {
        let found = self.bytes(name)?;
        Ok(found.and_then(|(kind, data)| {
            let data = (kind == REG_DWORD).then_some(data)?;
            Some(u32::from_le_bytes(data.try_into().ok()?))
        }))
    }

    pub fn value_names(&self) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        // The longest name of a value, with its null.
        let mut name = vec![0u16; 16_384];
        for index in 0.. {
            let mut length = name.len() as u32;
            // SAFETY: the key is open, `name` is writable for `length` and the
            // data is not wanted.
            let code = unsafe {
                RegEnumValueW(
                    self.0,
                    index,
                    name.as_mut_ptr(),
                    &mut length,
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            match code {
                ERROR_SUCCESS => names.push(OsString::from_wide(&name[..length as usize])),
                ERROR_NO_MORE_ITEMS => break,
                code => return Err(registry_error(code)),
            }
        }
        Ok(names)
    }
}

/// The text of a value of the registry.
pub(crate) fn value_text(kind: u32, data: &[u16]) -> Result<Option<Written>, ()> {
    if kind != REG_SZ && kind != REG_EXPAND_SZ {
        return if data.is_empty() { Ok(None) } else { Err(()) };
    }
    let end = data.iter().position(|&unit| unit == 0);
    let data = &data[..end.unwrap_or(data.len())];
    Ok(Some(Written {
        text: OsString::from_wide(data),
        expands: kind == REG_EXPAND_SZ,
    }))
}

/// Each key below `path`, if it is there.
pub(crate) fn each_subkey(
    hive: HKEY,
    path: &str,
    view: u32,
    mut visit: impl FnMut(&Key) -> io::Result<()>,
) -> io::Result<()> {
    let Some(key) = Key::open(hive, path.as_ref(), view)? else {
        return Ok(());
    };
    for name in key.subkeys()? {
        if let Some(subkey) = Key::open(key.0, &name, view)? {
            visit(&subkey)?;
        }
    }
    Ok(())
}

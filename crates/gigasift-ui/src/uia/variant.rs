//! Safe helpers for COM `VARIANT` and `SAFEARRAY` values used by UI Automation.

use std::mem::ManuallyDrop;
use windows::Win32::{
    Foundation::{E_OUTOFMEMORY, VARIANT_FALSE, VARIANT_TRUE},
    System::{
        Com::SAFEARRAY,
        Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement},
        Variant::{
            VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_BSTR, VT_EMPTY,
            VT_I4, VT_UNKNOWN,
        },
    },
};
use windows_core::{BSTR, Error, IUnknown, Interface, Result};

fn variant(vt: VARENUM, value: VARIANT_0_0_0) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: value,
            }),
        },
    }
}

pub(super) fn variant_empty() -> VARIANT {
    variant(VT_EMPTY, VARIANT_0_0_0 { lVal: 0 })
}

pub(super) fn variant_i32(value: i32) -> VARIANT {
    variant(VT_I4, VARIANT_0_0_0 { lVal: value })
}

pub(super) fn variant_bool(value: bool) -> VARIANT {
    variant(
        VT_BOOL,
        VARIANT_0_0_0 {
            boolVal: if value { VARIANT_TRUE } else { VARIANT_FALSE },
        },
    )
}

pub(super) fn variant_bstr(value: &str) -> VARIANT {
    variant(
        VT_BSTR,
        VARIANT_0_0_0 {
            bstrVal: ManuallyDrop::new(BSTR::from(value)),
        },
    )
}

fn array(
    kind: VARENUM,
    len: usize,
    mut element: impl FnMut(usize) -> *const core::ffi::c_void,
) -> Result<*mut SAFEARRAY> {
    let len = u32::try_from(len).map_err(|_| Error::from_hresult(E_OUTOFMEMORY))?;
    // SAFETY: The caller supplies one pointer to each element of the declared type.
    let array = unsafe { SafeArrayCreateVector(kind, 0, len) };
    if array.is_null() {
        return Err(Error::from_hresult(E_OUTOFMEMORY));
    }
    for index in 0..len as i32 {
        // SAFETY: The index is in bounds. COM copies the element or adds a reference.
        if let Err(error) = unsafe { SafeArrayPutElement(array, &index, element(index as usize)) } {
            // SAFETY: The partially populated array is still owned here.
            let _ = unsafe { SafeArrayDestroy(array) };
            return Err(error);
        }
    }
    Ok(array)
}

pub(super) fn runtime_id(values: &[i32]) -> Result<*mut SAFEARRAY> {
    array(VT_I4, values.len(), |index| {
        (&raw const values[index]).cast()
    })
}

pub(super) fn selection(items: &[IUnknown]) -> Result<*mut SAFEARRAY> {
    array(VT_UNKNOWN, items.len(), |index| items[index].as_raw())
}

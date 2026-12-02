//! `mcjolt-payload-host` — the stub DLL that `mcjolt pack` turns into a
//! "jar as a DLL".
//!
//! A packed file is this DLL's bytes, followed by the jar, followed by a 24-byte
//! footer. The host finds its own file on disk, reads the footer from the end,
//! and serves the jar through a tiny C ABI, so any language with `LoadLibrary`
//! can pull the jar back out:
//!
//! ```text
//! mcjolt_abi_version() -> u32                    // 1
//! mcjolt_has_payload() -> i32                    // 1 when the footer parsed
//! mcjolt_payload_size() -> u64                   // jar length in bytes
//! mcjolt_payload_ptr()  -> *const u8             // jar bytes, valid for the process
//! mcjolt_payload_name(buf, cap) -> i32           // original jar file name (UTF-8, NUL ended)
//! mcjolt_extract_wide(path) -> i32               // 0 = written to `path` (UTF-16)
//! mcjolt_extract_beside() -> i32                 // 0 = written next to the DLL
//! ```
//!
//! Footer layout (little endian), read from the end of the file:
//! `abi u32 | jar_len u64 | name_len u32 | "MCJOLTD1"`.
//! The layout is duplicated in `mcjolt-cli/src/lib.rs` on purpose: keeping this
//! crate dependency-free is what lets the stub stay a few kilobytes.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

const MAGIC: &[u8; 8] = b"MCJOLTD1";
const FOOTER_LEN: usize = 24;
const ABI_VERSION: u32 = 1;

struct Payload {
    bytes: Vec<u8>,
    name: String,
}

static PAYLOAD: OnceLock<Option<Payload>> = OnceLock::new();

fn payload() -> Option<&'static Payload> {
    PAYLOAD.get_or_init(load_payload).as_ref()
}

fn load_payload() -> Option<Payload> {
    let path = module_path()?;
    let data = std::fs::read(path).ok()?;
    if data.len() <= FOOTER_LEN {
        return None;
    }

    let footer = &data[data.len() - FOOTER_LEN..];
    if &footer[16..24] != MAGIC {
        return None;
    }
    let abi = u32::from_le_bytes(footer[0..4].try_into().ok()?);
    if abi != ABI_VERSION {
        return None;
    }
    let jar_len = u64::from_le_bytes(footer[4..12].try_into().ok()?) as usize;
    let name_len = u32::from_le_bytes(footer[12..16].try_into().ok()?) as usize;

    let total = FOOTER_LEN.checked_add(jar_len)?.checked_add(name_len)?;
    if data.len() < total {
        return None;
    }
    let jar_start = data.len() - total;
    let name_start = jar_start + jar_len;

    Some(Payload {
        bytes: data[jar_start..name_start].to_vec(),
        name: String::from_utf8_lossy(&data[name_start..name_start + name_len]).into_owned(),
    })
}

/// Path of the DLL file itself (not the host process).
#[cfg(windows)]
fn module_path() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleExW(flags: u32, address: *const u16, module: *mut *mut c_void) -> i32;
        fn GetModuleFileNameW(module: *mut c_void, buffer: *mut u16, len: u32) -> u32;
    }

    unsafe {
        let mut handle: *mut c_void = std::ptr::null_mut();
        let address = mcjolt_abi_version as *const u16;
        if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, address, &mut handle) == 0 {
            return None;
        }
        let mut buffer = vec![0u16; 32 * 1024];
        let len = GetModuleFileNameW(handle, buffer.as_mut_ptr(), buffer.len() as u32) as usize;
        if len == 0 {
            return None;
        }
        let text = std::ffi::OsString::from_wide(&buffer[..len]);
        Some(PathBuf::from(text))
    }
}

/// Non-Windows fallback: good enough to keep the crate compiling elsewhere, the
/// packed-DLL format itself is a Windows artifact.
#[cfg(not(windows))]
fn module_path() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

#[no_mangle]
pub extern "C" fn mcjolt_abi_version() -> u32 {
    ABI_VERSION
}

#[no_mangle]
pub extern "C" fn mcjolt_has_payload() -> i32 {
    if payload().is_some() {
        1
    } else {
        0
    }
}

#[no_mangle]
pub extern "C" fn mcjolt_payload_size() -> u64 {
    payload().map(|p| p.bytes.len() as u64).unwrap_or(0)
}

/// Jar bytes. Valid until the process exits (a `OnceLock<Vec<u8>>`), so callers
/// may keep the pointer instead of copying.
#[no_mangle]
pub extern "C" fn mcjolt_payload_ptr() -> *const u8 {
    match payload() {
        Some(p) => p.bytes.as_ptr(),
        None => std::ptr::null(),
    }
}

/// Original jar file name as UTF-8. Copies at most `cap - 1` bytes plus a NUL and
/// always returns the full name length, so a caller can size its buffer first.
#[no_mangle]
pub extern "C" fn mcjolt_payload_name(buffer: *mut u8, cap: usize) -> i32 {
    let Some(p) = payload() else { return -1 };
    let name = p.name.as_bytes();
    if !buffer.is_null() && cap > 0 {
        let n = name.len().min(cap - 1);
        unsafe {
            std::ptr::copy_nonoverlapping(name.as_ptr(), buffer, n);
            *buffer.add(n) = 0;
        }
    }
    name.len() as i32
}

/// Write the payload to `path` (UTF-16, NUL terminated). 0 means success.
#[no_mangle]
pub extern "C" fn mcjolt_extract_wide(path: *const u16) -> i32 {
    if path.is_null() {
        return -2;
    }
    let Some(p) = payload() else { return -1 };
    let target = unsafe { wide_to_string(path) };
    if target.is_empty() {
        return -2;
    }
    match std::fs::write(&target, &p.bytes) {
        Ok(()) => 0,
        Err(_) => -3,
    }
}

/// Write the payload next to the DLL, under its original jar name.
#[no_mangle]
pub extern "C" fn mcjolt_extract_beside() -> i32 {
    let Some(p) = payload() else { return -1 };
    let Some(dir) = module_path().and_then(|path| path.parent().map(|dir| dir.to_path_buf())) else {
        return -2;
    };
    let name = if p.name.is_empty() {
        "payload.jar".to_string()
    } else {
        p.name.clone()
    };
    match std::fs::write(dir.join(name), &p.bytes) {
        Ok(()) => 0,
        Err(_) => -3,
    }
}

unsafe fn wide_to_string(ptr: *const u16) -> String {
    const LIMIT: usize = 32 * 1024;
    let mut len = 0usize;
    while len < LIMIT && *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

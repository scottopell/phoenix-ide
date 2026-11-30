//! The C boundary. All `unsafe` in the native Markdown path is in this file;
//! `include/phoenix_markdown.h` states the contract.

#![deny(unsafe_op_in_unsafe_fn)]

// A parser panic is caught to show the message as source, which takes unwinding.
// This holds whichever of a profile, the build script or RUSTFLAGS sets it.
#[cfg(not(panic = "unwind"))]
compile_error!("phoenix-markdown-ffi must be built with panic = \"unwind\"");

pub mod encode;

use std::panic::catch_unwind;

pub const MAX_LENGTH: usize = 4 * 1024 * 1024;

#[repr(C)]
pub struct Buffer {
    pub data: *mut u8,
    pub len: usize,
}

impl Buffer {
    const EMPTY: Self = Self {
        data: std::ptr::null_mut(),
        len: 0,
    };
}

/// Parses without crossing the boundary: the error code, or the encoded document.
///
/// # Errors
/// The code the header documents.
pub fn parse_bytes(source: &[u8], first_block_index: u32) -> Result<Vec<u8>, i32> {
    if source.len() > MAX_LENGTH {
        return Err(3);
    }
    let source = std::str::from_utf8(source).map_err(|_| 1)?;
    catch_unwind(|| encode::document(&phoenix_markdown::parse(source, first_block_index)))
        .map_err(|_| 2)
}

/// # Safety
/// Unless `len` is over `MAX_LENGTH`, `source` points to `len` readable bytes or
/// is null. `out` is null or points to a writable `Buffer`.
#[no_mangle]
pub unsafe extern "C" fn phx_md_parse(
    source: *const u8,
    len: usize,
    first_block_index: u32,
    out: *mut Buffer,
) -> i32 {
    if out.is_null() {
        return 4;
    }
    // SAFETY: `out` is non-null and writable by contract.
    unsafe { out.write(Buffer::EMPTY) };
    if source.is_null() && len > 0 {
        return 4;
    }
    if len > MAX_LENGTH {
        return 3;
    }
    let bytes = if len == 0 {
        &[][..]
    } else {
        // SAFETY: non-null and readable for `len` bytes by contract.
        unsafe { std::slice::from_raw_parts(source, len) }
    };
    let encoded = match parse_bytes(bytes, first_block_index) {
        Ok(encoded) => encoded.into_boxed_slice(),
        Err(code) => return code,
    };
    let len = encoded.len();
    let data = Box::into_raw(encoded).cast();
    // SAFETY: `out` is non-null and writable by contract.
    unsafe { out.write(Buffer { data, len }) };
    0
}

/// # Safety
/// `buffer` came from `phx_md_parse` and has not been freed.
#[no_mangle]
pub unsafe extern "C" fn phx_md_free(buffer: Buffer) {
    if !buffer.data.is_null() {
        let slice = std::ptr::slice_from_raw_parts_mut(buffer.data, buffer.len);
        // SAFETY: the pointer and length are those of the box `phx_md_parse` leaked.
        drop(unsafe { Box::from_raw(slice) });
    }
}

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
    data: *mut u8,
    len: usize,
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
/// `source` points to `len` readable bytes, or is null with `len` 0. `out` is
/// null or points to a writable `Buffer`.
#[no_mangle]
pub unsafe extern "C" fn phx_md_parse(
    source: *const u8,
    len: usize,
    first_block_index: u32,
    out: *mut Buffer,
) -> i32 {
    if out.is_null() || (source.is_null() && len > 0) {
        return 4;
    }
    let bytes = if source.is_null() || len == 0 {
        &[][..]
    } else if len > MAX_LENGTH {
        // SAFETY: `out` is non-null and writable by contract.
        unsafe { out.write(Buffer::EMPTY) };
        return 3;
    } else {
        // SAFETY: non-null and readable for `len` bytes by contract.
        unsafe { std::slice::from_raw_parts(source, len) }
    };
    let (code, buffer) = match parse_bytes(bytes, first_block_index) {
        Ok(encoded) => {
            let encoded = encoded.into_boxed_slice();
            let len = encoded.len();
            (
                0,
                Buffer {
                    data: Box::into_raw(encoded).cast(),
                    len,
                },
            )
        }
        Err(code) => (code, Buffer::EMPTY),
    };
    // SAFETY: `out` is non-null and writable by contract.
    unsafe { out.write(buffer) };
    code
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

//! `rename` that fails instead of replacing an existing entry.

#[cfg(target_os = "linux")]
pub(super) unsafe fn renameat_exclusive(
    directory: libc::c_int,
    source: *const libc::c_char,
    destination_directory: libc::c_int,
    destination: *const libc::c_char,
) -> libc::c_int {
    // SAFETY: caller supplies valid descriptors and NUL-terminated names.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            directory,
            source,
            destination_directory,
            destination,
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        0
    } else {
        -1
    }
}

#[cfg(target_os = "macos")]
pub(super) unsafe fn renameat_exclusive(
    directory: libc::c_int,
    source: *const libc::c_char,
    destination_directory: libc::c_int,
    destination: *const libc::c_char,
) -> libc::c_int {
    // SAFETY: caller supplies valid descriptors and NUL-terminated names.
    unsafe {
        libc::renameatx_np(
            directory,
            source,
            destination_directory,
            destination,
            libc::RENAME_EXCL,
        )
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub(super) unsafe fn renameat_exclusive(
    _directory: libc::c_int,
    _source: *const libc::c_char,
    _destination_directory: libc::c_int,
    _destination: *const libc::c_char,
) -> libc::c_int {
    -1
}

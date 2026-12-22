use std::{ffi::c_void, mem::MaybeUninit, os::fd::RawFd, ptr::NonNull};

unsafe extern "C" {
    fn filesec_init() -> *mut c_void;
    fn filesec_free(fsec: *mut c_void);
    fn filesec_query_property(
        fsec: *mut c_void,
        property: libc::c_int,
        valid: *mut libc::c_int,
    ) -> libc::c_int;
    fn filesec_get_property(
        fsec: *mut c_void,
        property: libc::c_int,
        value: *mut c_void,
    ) -> libc::c_int;
    #[cfg_attr(target_arch = "x86_64", link_name = "fstatx_np$INODE64")]
    fn fstatx_np(fd: RawFd, stat: *mut libc::stat, fsec: *mut c_void) -> libc::c_int;
}

// Darwin sys/fcntl.h properties. RAW points to storage owned by the filesec.
const FILESEC_ACL: libc::c_int = 5;
const FILESEC_ACL_RAW: libc::c_int = 100;
const FILESEC_ACL_ALLOCSIZE: libc::c_int = 101;

struct FileSec(NonNull<c_void>);

impl Drop for FileSec {
    fn drop(&mut self) {
        unsafe { filesec_free(self.0.as_ptr()) };
    }
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    File,
    Ancestor,
}

pub(super) fn protected_stat(fd: RawFd, kind: Kind) -> Result<libc::stat, &'static str> {
    const UNVERIFIED: &str = "cannot verify Gmail Desktop protected path ACL";
    let fsec = FileSec(NonNull::new(unsafe { filesec_init() }).ok_or(UNVERIFIED)?);
    let raw = fsec.0.as_ptr();
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    let mut present = 0;
    if unsafe { fstatx_np(fd, stat.as_mut_ptr(), raw) } != 0
        || unsafe { filesec_query_property(raw, FILESEC_ACL, &raw mut present) } != 0
    {
        return Err(UNVERIFIED);
    }
    if present != 0 {
        if matches!(kind, Kind::File) {
            return Err("Gmail Desktop protected file has an extended ACL");
        }
        let mut acl = std::ptr::null::<u8>();
        let mut len = 0_usize;
        if unsafe { filesec_get_property(raw, FILESEC_ACL_RAW, (&raw mut acl).cast()) } != 0
            || unsafe { filesec_get_property(raw, FILESEC_ACL_ALLOCSIZE, (&raw mut len).cast()) }
                != 0
            || acl.is_null()
            || acl.addr() == 1 // FILESEC_REMOVE_ACL sentinel
            || !(HEADER..=MAX_SIZE).contains(&len)
        {
            return Err(UNVERIFIED);
        }
        // SAFETY: the successful stat owns `len` initialized ACL bytes until `fsec` is freed.
        if !non_mutating(unsafe { std::slice::from_raw_parts(acl, len) }) {
            return Err("Gmail Desktop ancestor has an unsafe or unverifiable extended ACL");
        }
    }
    Ok(unsafe { stat.assume_init() })
}

// Native kauth_filesec layout from sys/kauth.h: magic, two GUIDs, count, flags;
// each kauth_ace holds a GUID, flags (including the kind) and a rights mask.
const HEADER: usize = 44;
const ACE: usize = 24;
const MAX_ENTRIES: usize = 128;
const MAX_SIZE: usize = HEADER + ACE * MAX_ENTRIES;
const MAGIC: u32 = 0x012c_c16d;
const PERMIT: u32 = 1;
const DENY: u32 = 2;
const NON_MUTATING: u32 = (1 << 1) // LIST_DIRECTORY
    | (1 << 3) // SEARCH
    | (1 << 7) // READ_ATTRIBUTES
    | (1 << 9) // READ_EXTATTRIBUTES
    | (1 << 11) // READ_SECURITY
    | (1 << 20); // SYNCHRONIZE
const DELETE: u32 = 1 << 4;

fn non_mutating(acl: &[u8]) -> bool {
    if !(HEADER..=MAX_SIZE).contains(&acl.len()) {
        return false;
    }
    let word = |bytes: &[u8]| u32::from_ne_bytes(bytes.try_into().unwrap());
    let count = word(&acl[36..40]) as usize;
    if word(&acl[..4]) != MAGIC
        || word(&acl[40..44]) != 0
        || !(1..=MAX_ENTRIES).contains(&count)
        || acl.len() != HEADER + count * ACE
    {
        return false;
    }
    acl[HEADER..].chunks_exact(ACE).all(|entry| {
        // A full-word match rejects inheritance, propagation and unknown flags.
        let allowed = match word(&entry[16..20]) {
            PERMIT => NON_MUTATING,
            DENY => NON_MUTATING | DELETE,
            _ => return false,
        };
        let rights = word(&entry[20..24]);
        rights != 0 && rights & !allowed == 0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unassessable_native_acl_words() {
        let mut acl = [0_u8; HEADER + 2 * ACE];
        for (offset, value) in [
            (0, MAGIC),
            (36, 2),
            (HEADER + 16, DENY),
            (HEADER + 20, DELETE),
            (HEADER + ACE + 16, PERMIT),
            (HEADER + ACE + 20, 1 << 3),
        ] {
            acl[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
        }
        assert!(non_mutating(&acl));
        for end in 0..acl.len() {
            assert!(!non_mutating(&acl[..end]));
        }
        for (offset, value) in [
            (0, !MAGIC),
            (36, u32::MAX),
            (40, 1 << 31),
            (HEADER + 16, DENY | (1 << 31)),
            (HEADER + ACE + 16, PERMIT | (1 << 5)),
            (HEADER + ACE + 20, DELETE),
            (HEADER + ACE + 20, 1 << 31),
        ] {
            let mut mutant = acl;
            mutant[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
            assert!(!non_mutating(&mutant));
        }
    }
}

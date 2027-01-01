use super::{fd_identity, open_directory_nofollow, require_private_fd, DbError, DbResult};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct Home {
    path: PathBuf,
    fd: OwnedFd,
    identity: String,
    device: u64,
    parent_identity: std::sync::Mutex<Option<String>>,
}

#[derive(Debug)]
struct Chain {
    path: PathBuf,
    fds: Vec<OwnedFd>,
    identities: Vec<String>,
}

fn error(message: impl Into<String>) -> DbError {
    DbError::Serialization(message.into())
}

fn open_child(parent: &OwnedFd, name: &std::ffi::OsStr) -> DbResult<OwnedFd> {
    let name = std::ffi::CString::new(name.as_bytes()).map_err(|_| error("NUL in path"))?;
    let raw = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Err(error(std::io::Error::last_os_error().to_string()));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

type AclPtr = *mut libc::c_void;

unsafe extern "C" {
    fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> AclPtr;
    fn acl_init(count: libc::c_int) -> AclPtr;
    fn acl_free(value: AclPtr) -> libc::c_int;
    fn acl_get_entry(acl: AclPtr, index: libc::c_int, entry: *mut AclPtr) -> libc::c_int;
    fn acl_create_entry(acl: *mut AclPtr, entry: *mut AclPtr) -> libc::c_int;
    fn acl_get_tag_type(entry: AclPtr, tag: *mut libc::c_int) -> libc::c_int;
    fn acl_set_tag_type(entry: AclPtr, tag: libc::c_int) -> libc::c_int;
    fn acl_get_qualifier(entry: AclPtr) -> AclPtr;
    fn acl_set_qualifier(entry: AclPtr, qualifier: *const libc::c_void) -> libc::c_int;
    fn acl_get_permset_mask_np(entry: AclPtr, mask: *mut u64) -> libc::c_int;
    fn acl_set_permset_mask_np(entry: AclPtr, mask: u64) -> libc::c_int;
    fn acl_size(acl: AclPtr) -> libc::ssize_t;
    fn acl_copy_ext(buffer: *mut libc::c_void, acl: AclPtr, size: libc::ssize_t) -> libc::ssize_t;
}

struct Acl(AclPtr);
impl Drop for Acl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                acl_free(self.0);
            }
        }
    }
}

fn export_acl(acl: &Acl) -> DbResult<Vec<u8>> {
    let size = unsafe { acl_size(acl.0) };
    if !(1..=65536).contains(&size) {
        return Err(error("invalid ACL export size"));
    }
    let mut bytes = vec![0u8; size as usize];
    if unsafe { acl_copy_ext(bytes.as_mut_ptr().cast(), acl.0, size) } != size {
        return Err(error("incomplete ACL export"));
    }
    Ok(bytes)
}

fn narrow_ancestor_acl(fd: &OwnedFd) -> DbResult<()> {
    if !super::has_extended_acl(fd)? {
        return Ok(());
    }
    let original = Acl(unsafe { acl_get_fd_np(fd.as_raw_fd(), 0x100) });
    if original.0.is_null() {
        return Err(error("cannot read ancestor ACL"));
    }
    verify_ancestor_acl(&original, 128)
}

fn allowed_ancestor_entry(tag: i32, mask: u64) -> bool {
    const SEARCH_AND_METADATA: u64 = (1 << 3) | (1 << 7) | (1 << 9) | (1 << 11);
    (tag == 2 && mask == 16) || (tag == 1 && (mask == 8 || mask == SEARCH_AND_METADATA))
}

fn verify_ancestor_acl(original: &Acl, max_entries: usize) -> DbResult<()> {
    let expected = export_acl(original)?;
    let mut reconstructed = Acl(unsafe { acl_init(128) });
    if reconstructed.0.is_null() {
        return Err(error("cannot allocate ancestor ACL"));
    }
    let mut index = 0;
    for n in 0..=max_entries {
        if n == max_entries {
            return if export_acl(&reconstructed)? == expected {
                Ok(())
            } else {
                Err(error("ancestor ACL contains flags or omitted entries"))
            };
        }
        let mut entry = std::ptr::null_mut();
        if unsafe { acl_get_entry(original.0, index, &mut entry) } != 0 {
            if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINVAL) {
                return Err(error("cannot enumerate ancestor ACL"));
            }
            return if export_acl(&reconstructed)? == expected {
                Ok(())
            } else {
                Err(error("ancestor ACL contains flags or omitted entries"))
            };
        }
        if entry.is_null() {
            return Err(error("invalid ancestor ACL entry"));
        }
        let mut tag = 0;
        let mut mask = 0u64;
        if unsafe { acl_get_tag_type(entry, &mut tag) } != 0
            || unsafe { acl_get_permset_mask_np(entry, &mut mask) } != 0
            || !allowed_ancestor_entry(tag, mask)
        {
            return Err(error("unsupported ancestor ACL grant or denial"));
        }
        let qualifier = Acl(unsafe { acl_get_qualifier(entry) });
        if qualifier.0.is_null() {
            return Err(error("missing ancestor ACL qualifier"));
        }
        let mut copy = std::ptr::null_mut();
        if unsafe { acl_create_entry(&mut reconstructed.0, &mut copy) } != 0
            || copy.is_null()
            || unsafe { acl_set_tag_type(copy, tag) } != 0
            || unsafe { acl_set_qualifier(copy, qualifier.0) } != 0
            || unsafe { acl_set_permset_mask_np(copy, mask) } != 0
        {
            return Err(error("cannot reconstruct ancestor ACL"));
        }
        index = -1;
    }
    Err(error("too many ancestor ACL entries"))
}

fn require_ancestor_fd(fd: &OwnedFd) -> DbResult<()> {
    narrow_ancestor_acl(fd)?;
    let file = std::fs::File::from(fd.try_clone().map_err(|e| error(e.to_string()))?);
    let metadata = file.metadata().map_err(|e| error(e.to_string()))?;
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
        return Err(error("ancestor is not owned and protected"));
    }
    Ok(())
}

fn local_apfs(fd: &OwnedFd) -> DbResult<u64> {
    let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::fstatfs(fd.as_raw_fd(), fs.as_mut_ptr()) } != 0 {
        return Err(error(std::io::Error::last_os_error().to_string()));
    }
    let fs = unsafe { fs.assume_init() };
    if unsafe { std::ffi::CStr::from_ptr(fs.f_fstypename.as_ptr()) }.to_bytes() != b"apfs"
        || fs.f_flags & libc::MNT_LOCAL as u32 == 0
    {
        return Err(error("managed Projects require a local APFS volume"));
    }
    let file = std::fs::File::from(fd.try_clone().map_err(|e| error(e.to_string()))?);
    Ok(file.metadata().map_err(|e| error(e.to_string()))?.dev())
}

impl Home {
    pub(super) fn pin(path: &Path) -> DbResult<Arc<Self>> {
        let fd = open_directory_nofollow(path)?;
        require_ancestor_fd(&fd)?;
        let device = local_apfs(&fd)?;
        let identity = fd_identity(&fd)?;
        let home = Arc::new(Self {
            path: path.to_owned(),
            fd,
            identity,
            device,
            parent_identity: std::sync::Mutex::new(None),
        });
        home.revalidate()?;
        Ok(home)
    }

    pub(super) fn require_account_home(&self) -> DbResult<()> {
        let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        let mut buffer = vec![0u8; 65536];
        let status = unsafe {
            libc::getpwuid_r(
                libc::geteuid(),
                entry.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status != 0 || result.is_null() {
            return Err(error("cannot resolve the effective account home"));
        }
        let entry = unsafe { entry.assume_init() };
        if entry.pw_dir.is_null() {
            return Err(error("account home is absent"));
        }
        let bytes = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) }.to_bytes();
        let account_home = Path::new(std::ffi::OsStr::from_bytes(bytes));
        let account_fd = open_directory_nofollow(account_home)?;
        if fd_identity(&account_fd)? != self.identity {
            return Err(error(
                "configured home does not match the effective account home",
            ));
        }
        Ok(())
    }

    pub(super) fn available(&self) -> bool {
        self.walk(&self.path.join("Developer")).is_ok()
    }

    pub(super) fn prepare(self: &Arc<Self>, roots: &[(PathBuf, String)]) -> DbResult<()> {
        let mut pinned = self
            .parent_identity
            .lock()
            .map_err(|_| error("parent identity lock poisoned"))?;
        let paths: Vec<_> = roots.iter().map(|(path, _)| path.clone()).collect();
        let observed = Observed::inspect(self.clone(), &paths)?;
        if observed
            .roots
            .iter()
            .zip(roots)
            .any(|(chain, (_, expected))| chain.terminal() != expected.as_str())
        {
            return Err(error("captured managed Project root changed"));
        }
        let (_, identity) = observed.acquire_parent()?;
        if pinned
            .as_ref()
            .is_some_and(|previous| *previous != identity)
        {
            return Err(error("managed Project parent changed"));
        }
        *pinned = Some(identity);
        Ok(())
    }

    pub(super) fn open(self: &Arc<Self>, roots: &[PathBuf]) -> DbResult<OwnedFd> {
        let mut pinned = self
            .parent_identity
            .lock()
            .map_err(|_| error("parent identity lock poisoned"))?;
        let mut unique = roots.to_vec();
        unique.sort();
        unique.dedup();
        let observed = Observed::inspect(self.clone(), &unique)?;
        let parent = observed
            .parent
            .as_ref()
            .ok_or_else(|| error("managed Project parent unavailable"))?;
        let fd = parent
            .fds
            .last()
            .expect("parent")
            .try_clone()
            .map_err(|e| error(e.to_string()))?;
        require_private_fd(&fd)?;
        let identity = fd_identity(&fd)?;
        if pinned
            .as_ref()
            .is_some_and(|previous| *previous != identity)
        {
            return Err(error("managed Project parent changed"));
        }
        observed.revalidate()?;
        *pinned = Some(identity);
        Ok(fd)
    }

    fn revalidate(&self) -> DbResult<()> {
        let reopened = open_directory_nofollow(&self.path)?;
        require_ancestor_fd(&self.fd)?;
        require_ancestor_fd(&reopened)?;
        if local_apfs(&self.fd)? != self.device
            || local_apfs(&reopened)? != self.device
            || fd_identity(&self.fd)? != self.identity
            || fd_identity(&reopened)? != self.identity
        {
            return Err(error("managed Project home changed"));
        }
        Ok(())
    }

    fn walk(&self, path: &Path) -> DbResult<Chain> {
        self.revalidate()?;
        let relative = path
            .strip_prefix(&self.path)
            .map_err(|_| error("path outside managed Project home"))?;
        if relative.as_os_str().is_empty() {
            return Err(error("managed Project root must be below home"));
        }
        let mut current = self.fd.try_clone().map_err(|e| error(e.to_string()))?;
        let mut fds = Vec::new();
        let mut identities = vec![self.identity.clone()];
        for part in relative.components() {
            let Component::Normal(name) = part else {
                return Err(error("invalid managed Project path"));
            };
            let child = open_child(&current, name)?;
            if local_apfs(&child)? != self.device {
                return Err(error("managed Project path crossed volume"));
            }
            let actual_parent = open_child(&child, std::ffi::OsStr::new(".."))?;
            if fd_identity(&actual_parent)? != fd_identity(&current)? {
                return Err(error("managed Project ancestry is ambiguous"));
            }
            identities.push(fd_identity(&child)?);
            fds.push(current);
            current = child;
        }
        fds.push(current);
        Ok(Chain {
            path: path.to_owned(),
            fds,
            identities,
        })
    }
}

impl Chain {
    fn terminal(&self) -> &str {
        self.identities.last().expect("home identity")
    }

    fn revalidate(&self, home: &Home) -> DbResult<()> {
        let fresh = home.walk(&self.path)?;
        if fresh.identities != self.identities || self.fds.len() != self.identities.len() {
            return Err(error("managed Project path changed"));
        }
        for (fd, identity) in self.fds.iter().zip(&self.identities) {
            if local_apfs(fd)? != home.device || fd_identity(fd)? != *identity {
                return Err(error("managed Project descriptor changed"));
            }
        }
        Ok(())
    }
}

pub(super) struct Observed {
    home: Arc<Home>,
    roots: Vec<Chain>,
    parent: Option<Chain>,
    developer: Chain,
}

impl Observed {
    pub(super) fn inspect(home: Arc<Home>, roots: &[PathBuf]) -> DbResult<Self> {
        let developer_path = home.path.join("Developer");
        let parent_path = developer_path.join("Phoenix");
        let developer = home.walk(&developer_path)?;
        let mut chains = Vec::with_capacity(roots.len());
        for root in roots {
            chains.push(home.walk(root)?);
        }
        for (i, left) in chains.iter().enumerate() {
            for right in chains.iter().skip(i + 1) {
                if left.identities.contains(&right.terminal().to_owned())
                    || right.identities.contains(&left.terminal().to_owned())
                {
                    return Err(error("managed Project roots overlap"));
                }
            }
        }
        let parent = match home.walk(&parent_path) {
            Ok(chain) => Some(chain),
            Err(_) => {
                // Only ENOENT is allowed for the final parent component.
                let name = std::ffi::CString::new("Phoenix").expect("static name");
                let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
                let rc = unsafe {
                    libc::fstatat(
                        developer.fds.last().expect("developer").as_raw_fd(),
                        name.as_ptr(),
                        stat.as_mut_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                };
                if rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT) {
                    return Err(error("managed Project parent unavailable"));
                }
                None
            }
        };
        for root in &chains {
            if let Some(parent) = &parent {
                if root.identities.contains(&parent.terminal().to_owned())
                    || parent.identities.contains(&root.terminal().to_owned())
                {
                    return Err(error("managed Project parent overlaps a root"));
                }
            } else if developer.identities.contains(&root.terminal().to_owned()) {
                return Err(error("planned managed Project parent overlaps a root"));
            }
        }
        let result = Self {
            home,
            roots: chains,
            parent,
            developer,
        };
        result.revalidate()?;
        Ok(result)
    }

    pub(super) fn revalidate(&self) -> DbResult<()> {
        self.developer.revalidate(&self.home)?;
        require_ancestor_fd(self.developer.fds.last().expect("developer"))?;
        if let Some(parent) = &self.parent {
            parent.revalidate(&self.home)?;
        } else {
            let name = c"Phoenix";
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            let rc = unsafe {
                libc::fstatat(
                    self.developer.fds.last().expect("developer").as_raw_fd(),
                    name.as_ptr(),
                    stat.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT) {
                return Err(error("planned managed Project parent changed"));
            }
        }
        for root in &self.roots {
            root.revalidate(&self.home)?;
        }
        Ok(())
    }

    pub(super) fn acquire_parent(&self) -> DbResult<(OwnedFd, String)> {
        self.revalidate()?;
        let developer = self.developer.fds.last().expect("developer");
        if self.parent.is_none() {
            require_ancestor_fd(developer)?;
            if unsafe { libc::mkdirat(developer.as_raw_fd(), c"Phoenix".as_ptr(), 0o700) } != 0 {
                return Err(error(std::io::Error::last_os_error().to_string()));
            }
        }
        let acquired = open_child(developer, std::ffi::OsStr::new("Phoenix"))?;
        let acquired_identity = fd_identity(&acquired)?;
        if self
            .parent
            .as_ref()
            .is_some_and(|parent| parent.terminal() != acquired_identity)
        {
            return Err(error("managed Project parent changed during acquisition"));
        }
        let paths: Vec<PathBuf> = self.roots.iter().map(|root| root.path.clone()).collect();
        let fresh = Self::inspect(self.home.clone(), &paths)?;
        if self
            .roots
            .iter()
            .zip(&fresh.roots)
            .any(|(before, after)| before.identities != after.identities)
        {
            return Err(error(
                "managed Project roots changed during parent acquisition",
            ));
        }
        let parent = fresh
            .parent
            .as_ref()
            .ok_or_else(|| error("managed Project parent disappeared"))?;
        if fresh.developer.identities != self.developer.identities
            || parent.terminal() != acquired_identity
        {
            return Err(error("managed Project parent changed during acquisition"));
        }
        let fd = parent
            .fds
            .last()
            .expect("parent")
            .try_clone()
            .map_err(|e| error(e.to_string()))?;
        require_private_fd(&fd)?;
        let identity = fd_identity(&fd)?;
        fresh.revalidate()?;
        Ok((fd, identity))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};

    unsafe extern "C" {
        fn acl_get_flagset_np(object: AclPtr, flags: *mut AclPtr) -> libc::c_int;
        fn acl_add_flag_np(flags: AclPtr, flag: libc::c_int) -> libc::c_int;
        fn acl_set_fd_np(fd: libc::c_int, acl: AclPtr, kind: libc::c_int) -> libc::c_int;
    }

    fn test_acl(entries: &[(i32, u64, bool)]) -> Acl {
        let mut acl = Acl(unsafe { acl_init(128) });
        assert!(!acl.0.is_null());
        let qualifier: [u8; 16] = [
            0xff, 0xff, 0xee, 0xee, 0xdd, 0xdd, 0xcc, 0xcc, 0xbb, 0xbb, 0xaa, 0xaa, 0, 0, 0, 12,
        ];
        for &(tag, mask, inherited) in entries {
            let mut entry = std::ptr::null_mut();
            assert_eq!(unsafe { acl_create_entry(&mut acl.0, &mut entry) }, 0);
            assert_eq!(unsafe { acl_set_tag_type(entry, tag) }, 0);
            assert_eq!(
                unsafe { acl_set_qualifier(entry, qualifier.as_ptr().cast()) },
                0
            );
            assert_eq!(unsafe { acl_set_permset_mask_np(entry, mask) }, 0);
            if inherited {
                let mut flags = std::ptr::null_mut();
                assert_eq!(unsafe { acl_get_flagset_np(entry, &mut flags) }, 0);
                assert_eq!(unsafe { acl_add_flag_np(flags, 1 << 5) }, 0);
            }
        }
        acl
    }

    #[test]
    fn ancestor_acl_reconstruction_refuses_extra_permissions_flags_and_omissions() {
        let allowed = test_acl(&[(2, 16, false), (1, 8, false)]);
        verify_ancestor_acl(&allowed, 128).unwrap();
        let metadata = 8 | (1 << 7) | (1 << 9) | (1 << 11);
        verify_ancestor_acl(&test_acl(&[(1, metadata, false)]), 128).unwrap();
        assert!(verify_ancestor_acl(&test_acl(&[(1, metadata | (1 << 8), false)]), 128).is_err());
        assert!(verify_ancestor_acl(&test_acl(&[(1, metadata | (1 << 4), false)]), 128).is_err());
        assert!(!allowed_ancestor_entry(1, metadata | (1 << 40)));
        assert!(verify_ancestor_acl(&test_acl(&[(1, metadata, true)]), 128).is_err());
        assert!(verify_ancestor_acl(&allowed, 1).is_err());
        assert!(verify_ancestor_acl(&test_acl(&[(1, 12, false)]), 128).is_err());
        assert!(verify_ancestor_acl(&test_acl(&[(2, 16, true)]), 128).is_err());

        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(root.join("Developer"))
            .unwrap();
        let developer = open_directory_nofollow(&root.join("Developer")).unwrap();
        let home = Home::pin(&root).unwrap();
        let observed = Observed::inspect(home, &[]).unwrap();
        let extra = test_acl(&[(1, 12, false)]);
        assert_eq!(
            unsafe { acl_set_fd_np(developer.as_raw_fd(), extra.0, 0x100) },
            0
        );
        assert!(observed.acquire_parent().is_err());
        assert!(!root.join("Developer/Phoenix").exists());
    }

    #[test]
    #[ignore = "requires the intended account home on local APFS"]
    fn account_home_binding_is_read_only() {
        let environment = phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect();
        let home = Home::pin(environment.home()).expect("account home must be supported");
        home.require_account_home()
            .expect("HOME must match effective account home");
    }

    fn supplied_authority(
        root: &Path,
        paths: &[PathBuf],
    ) -> super::super::ExternalCompositionParent {
        let home = Home::pin(root).unwrap();
        let captured: Vec<_> = paths
            .iter()
            .map(|path| {
                (
                    path.clone(),
                    fd_identity(&open_directory_nofollow(path).unwrap()).unwrap(),
                )
            })
            .collect();
        home.prepare(&captured).unwrap();
        super::super::ExternalCompositionParent {
            path: root.join("Developer/Phoenix"),
            identity: String::new(),
            home: Some(home),
            fixture: None,
            qualification_anchor: None,
        }
    }

    #[test]
    fn supplied_single_checkout_custody_uses_pinned_home_authority() {
        use super::super::{compose_workspace_links, open_authorized_parent, ParentKind};
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        for name in ["Developer", "checkout"] {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(root.join(name))
                .unwrap();
        }
        let checkout = root.join("checkout");
        assert!(std::process::Command::new("git")
            .arg("init")
            .arg(&checkout)
            .status()
            .unwrap()
            .success());
        let identity = fd_identity(&open_directory_nofollow(&checkout).unwrap()).unwrap();
        let authority = supplied_authority(&root, std::slice::from_ref(&checkout));
        let open = || {
            open_authorized_parent(
                &authority.path,
                checkout.to_str().unwrap(),
                &identity,
                &[],
                ParentKind::External,
                Some(&authority),
            )
        };
        let parent_id = fd_identity(&open().unwrap()).unwrap();
        let custody = authority.path.join("custody");
        let (custody_id, _) = compose_workspace_links(
            &custody,
            &[],
            &[],
            &parent_id,
            checkout.to_str().unwrap(),
            &identity,
            ParentKind::External,
            Some(&authority),
            [],
        )
        .unwrap();
        assert_eq!(
            fd_identity(&open_directory_nofollow(&custody).unwrap()).unwrap(),
            custody_id
        );
        assert_eq!(fd_identity(&open().unwrap()).unwrap(), parent_id);
        assert!(checkout.join(".git").is_dir());
        assert!(open_authorized_parent(
            &authority.path,
            authority.path.to_str().unwrap(),
            &parent_id,
            &[],
            ParentKind::External,
            Some(&authority)
        )
        .is_err());
        std::fs::rename(&authority.path, root.join("Developer/old")).unwrap();
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&authority.path)
            .unwrap();
        assert!(open().is_err());
        assert!(checkout.join(".git").is_dir());
    }

    #[test]
    fn supplied_composition_reopen_checks_home_roots_and_links() {
        use super::super::{
            compose_workspace_links, open_authorized_parent, verify_workspace_paths_named,
            ParentKind,
        };
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        for name in ["Developer", "first", "second", "shared"] {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(root.join(name))
                .unwrap();
        }
        let targets = [root.join("first"), root.join("second"), root.join("shared")];
        let ids: [String; 3] = std::array::from_fn(|i| {
            fd_identity(&open_directory_nofollow(&targets[i]).unwrap()).unwrap()
        });
        let authority = supplied_authority(&root, &targets);
        let source = targets[0].to_str().unwrap();
        let parent_id = fd_identity(
            &open_authorized_parent(
                &authority.path,
                source,
                &ids[0],
                &targets,
                ParentKind::External,
                Some(&authority),
            )
            .unwrap(),
        )
        .unwrap();
        let destination = authority.path.join("workspace");
        let names = ["0-direct", "1-direct", "2-shared"];
        let (directory, links) = compose_workspace_links(
            &destination,
            &targets,
            &ids,
            &parent_id,
            source,
            &ids[0],
            ParentKind::External,
            Some(&authority),
            names,
        )
        .unwrap();
        let verify = || {
            verify_workspace_paths_named(
                &destination,
                &parent_id,
                &ids[0],
                source,
                ParentKind::External,
                Some(&authority),
                &directory,
                &targets,
                &ids,
                &links,
                names,
            )
        };
        verify().unwrap();
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(targets[0].join("nested"))
            .unwrap();
        assert!(open_authorized_parent(
            &authority.path,
            source,
            &ids[0],
            &[targets[0].clone(), targets[0].join("nested")],
            ParentKind::External,
            Some(&authority)
        )
        .is_err());
        std::fs::rename(&targets[1], root.join("old-second")).unwrap();
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&targets[1])
            .unwrap();
        assert!(verify().is_err());
        std::fs::remove_dir(&targets[1]).unwrap();
        std::fs::rename(root.join("old-second"), &targets[1]).unwrap();
        verify().unwrap();
        std::fs::remove_file(destination.join(names[2])).unwrap();
        symlink(&targets[0], destination.join(names[2])).unwrap();
        assert!(verify().is_err());
    }

    #[test]
    fn planned_parent_is_checked_before_creation_and_rechecked_on_open() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let home = Home::pin(&root).expect("test requires a private local APFS home");
        for name in ["Developer", "first", "second", "shared"] {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(root.join(name))
                .unwrap();
        }
        let roots = vec![root.join("first"), root.join("second"), root.join("shared")];
        let parent = root.join("Developer/Phoenix");
        let mut captured: Vec<_> = roots
            .iter()
            .map(|path| {
                (
                    path.clone(),
                    fd_identity(&open_directory_nofollow(path).unwrap()).unwrap(),
                )
            })
            .collect();
        captured[0].1 = captured[1].1.clone();
        assert!(home.prepare(&captured).is_err());
        assert!(!parent.exists());
        let observed = Observed::inspect(home.clone(), &roots).unwrap();
        assert!(!parent.exists());
        symlink(&roots[0], root.join("alias")).unwrap();
        assert!(Observed::inspect(home.clone(), &[root.join("alias"), roots[1].clone()]).is_err());
        assert!(
            Observed::inspect(home.clone(), &[root.join("Developer"), roots[1].clone()]).is_err()
        );
        assert!(!parent.exists());
        std::fs::set_permissions(
            root.join("Developer"),
            std::fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        assert!(observed.acquire_parent().is_err());
        assert!(!parent.exists());
        std::fs::set_permissions(
            root.join("Developer"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        observed.acquire_parent().unwrap();
        let prior = Observed::inspect(home.clone(), &roots).unwrap();
        std::fs::rename(&parent, root.join("Developer/replaced")).unwrap();
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&parent)
            .unwrap();
        assert!(prior.acquire_parent().is_err());
        std::fs::remove_dir(&parent).unwrap();
        std::fs::rename(root.join("Developer/replaced"), &parent).unwrap();
        let fd = home.open(&roots).unwrap();
        let identity = fd_identity(&fd).unwrap();
        std::fs::rename(&parent, root.join("Developer/old")).unwrap();
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&parent)
            .unwrap();
        assert_ne!(
            identity,
            fd_identity(&open_directory_nofollow(&parent).unwrap()).unwrap()
        );
        assert!(home.open(&roots).is_err());
    }
}

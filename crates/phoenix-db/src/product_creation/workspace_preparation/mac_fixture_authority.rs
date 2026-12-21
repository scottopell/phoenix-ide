use super::{
    fd_identity, open_directory_nofollow, require_private_fd, DbError, DbResult,
    ExternalCompositionParent,
};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct Custody {
    _temporary: tempfile::TempDir,
    common: PathBuf,
    paths: [PathBuf; 3],
    held: [OwnedFd; 4],
    identities: [String; 4],
}

fn local_apfs(fd: &OwnedFd) -> DbResult<()> {
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::fstatfs(fd.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(DbError::Serialization(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    let stat = unsafe { stat.assume_init() };
    let name = unsafe { std::ffi::CStr::from_ptr(stat.f_fstypename.as_ptr()) };
    if name.to_bytes() != b"apfs" || stat.f_flags & libc::MNT_LOCAL as u32 == 0 {
        return Err(DbError::Serialization("fixture requires local APFS".into()));
    }
    Ok(())
}

fn open_child(common: &OwnedFd, name: &str) -> DbResult<OwnedFd> {
    let name = std::ffi::CString::new(name).expect("fixed name");
    let fd = unsafe {
        libc::openat(
            common.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(DbError::Serialization(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

impl Custody {
    fn create() -> DbResult<Arc<Self>> {
        let temporary = tempfile::tempdir().map_err(|e| DbError::Serialization(e.to_string()))?;
        let common = std::fs::canonicalize(temporary.path())
            .map_err(|e| DbError::Serialization(e.to_string()))?;
        let common_fd = open_directory_nofollow(&common)?;
        require_private_fd(&common_fd)?;
        local_apfs(&common_fd)?;
        for name in ["checkout", "shared", "parent"] {
            let name = std::ffi::CString::new(name).expect("static name");
            if unsafe { libc::mkdirat(common_fd.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
                return Err(DbError::Serialization(
                    std::io::Error::last_os_error().to_string(),
                ));
            }
        }
        let paths = [
            common.join("checkout"),
            common.join("shared"),
            common.join("parent"),
        ];
        let checkout_fd = open_child(&common_fd, "checkout")?;
        let shared_fd = open_child(&common_fd, "shared")?;
        let parent_fd = open_child(&common_fd, "parent")?;
        let held = [common_fd, checkout_fd, shared_fd, parent_fd];
        let mut identities = Vec::new();
        for fd in &held {
            require_private_fd(fd)?;
            local_apfs(fd)?;
            identities.push(fd_identity(fd)?);
        }
        if identities
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != 4
        {
            return Err(DbError::Serialization("fixture siblings overlap".into()));
        }
        let identities = identities
            .try_into()
            .map_err(|_| DbError::Serialization("fixture identities incomplete".into()))?;
        let custody = Arc::new(Self {
            _temporary: temporary,
            common,
            paths,
            held,
            identities,
        });
        custody.revalidate()?;
        Ok(custody)
    }

    fn revalidate(&self) -> DbResult<()> {
        let paths = [&self.common, &self.paths[0], &self.paths[1], &self.paths[2]];
        for (i, path) in paths.into_iter().enumerate() {
            let reopened = open_directory_nofollow(path)?;
            require_private_fd(&self.held[i])?;
            require_private_fd(&reopened)?;
            local_apfs(&reopened)?;
            if i > 0 {
                let relative = open_child(&self.held[0], ["checkout", "shared", "parent"][i - 1])?;
                require_private_fd(&relative)?;
                if fd_identity(&relative)? != self.identities[i] {
                    return Err(DbError::Serialization("fixture child changed".into()));
                }
            }
            if fd_identity(&self.held[i])? != self.identities[i]
                || fd_identity(&reopened)? != self.identities[i]
            {
                return Err(DbError::Serialization("fixture identity changed".into()));
            }
        }
        Ok(())
    }

    pub(super) fn open(
        &self,
        parent: &Path,
        targets: &[PathBuf],
        relationship: impl Fn(&Path, &Path) -> Result<Option<&'static str>, String>,
    ) -> DbResult<OwnedFd> {
        if parent != self.paths[2]
            || targets
                != [
                    self.paths[0].clone(),
                    self.paths[1].clone(),
                    self.paths[0].clone(),
                ]
        {
            return Err(DbError::Serialization(
                "fixture roots or parent changed or overlap".into(),
            ));
        }
        self.revalidate()?;
        for target in targets {
            if parent.starts_with(target)
                || target.starts_with(parent)
                || relationship(parent, target)
                    .map_err(DbError::Serialization)?
                    .is_some()
            {
                return Err(DbError::Serialization(
                    "external parent overlaps a supplied root".into(),
                ));
            }
        }
        self.revalidate()?;
        let fd = open_directory_nofollow(parent)?;
        require_private_fd(&fd)?;
        if fd_identity(&fd)? != self.identities[3] {
            return Err(DbError::Serialization("fixture parent changed".into()));
        }
        Ok(fd)
    }

    fn authority(self: &Arc<Self>) -> ExternalCompositionParent {
        ExternalCompositionParent {
            path: self.paths[2].clone(),
            fixture: Some(Arc::clone(self)),
        }
    }
}

#[test]
fn controlled_apfs_external_parent_revalidates_and_rejects_substitution() {
    use super::{open_authorized_parent_with_relationship, ParentKind};
    let custody = Custody::create().unwrap();
    let checkout = &custody.paths[0];
    let shared = &custody.paths[1];
    let parent = &custody.paths[2];
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(checkout)
        .status()
        .unwrap()
        .success());
    let authority = custody.authority();
    let open = |authority: &ExternalCompositionParent, source: &Path, targets: &[PathBuf]| {
        open_authorized_parent_with_relationship(
            parent,
            source.to_str().unwrap(),
            "unused",
            targets,
            ParentKind::External,
            Some(authority),
            crate::project_root_observation::physical_relationship,
        )
    };
    open(&authority, checkout, &[checkout.clone(), shared.clone()]).unwrap();
    let fresh = custody.authority();
    open(&fresh, checkout, &[checkout.clone(), shared.clone()]).unwrap();
    assert!(open(&fresh, checkout, &[checkout.clone(), parent.clone()]).is_err());
    assert!(open(&fresh, checkout, &[checkout.clone(), checkout.clone()]).is_err());
    assert!(fresh
        .open_with_relationship(
            &[checkout.clone(), shared.clone(), checkout.clone()],
            |_, _| Err("relationship unavailable".into())
        )
        .is_err());
    assert!(fresh
        .open_with_relationship(
            &[checkout.clone(), shared.clone(), checkout.clone()],
            |_, _| Ok(Some("overlap"))
        )
        .is_err());
    let saved = shared.with_extension("during-open");
    let changed = std::cell::Cell::new(false);
    assert!(fresh
        .open_with_relationship(
            &[checkout.clone(), shared.clone(), checkout.clone()],
            |_, _| {
                if !changed.replace(true) {
                    std::fs::rename(shared, &saved).unwrap();
                    std::fs::create_dir(shared).unwrap();
                }
                Ok(None)
            }
        )
        .is_err());
    std::fs::remove_dir(shared).unwrap();
    std::fs::rename(saved, shared).unwrap();
    open(
        &custody.authority(),
        checkout,
        &[checkout.clone(), shared.clone()],
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(open(&fresh, checkout, &[checkout.clone(), shared.clone()]).is_err());
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700)).unwrap();
    for path in [shared, checkout, parent] {
        let saved = path.with_extension("saved");
        std::fs::rename(path, &saved).unwrap();
        std::fs::create_dir(path).unwrap();
        assert!(open(&fresh, checkout, &[checkout.clone(), shared.clone()]).is_err());
        std::fs::remove_dir(path).unwrap();
        std::fs::rename(saved, path).unwrap();
        open(
            &custody.authority(),
            checkout,
            &[checkout.clone(), shared.clone()],
        )
        .unwrap();
    }
}

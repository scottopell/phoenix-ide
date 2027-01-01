#[cfg(unix)]
mod parent_first;
mod supplied;

#[cfg(target_os = "macos")]
mod mac_home;

use super::*;

struct VerifiedWorkspace {
    directory_identity: String,
    parent_identity: String,
    parent_kind: ParentKind,
    identities: [String; 2],
    links: [String; 2],
    destination: String,
    targets: [std::path::PathBuf; 2],
    registration: String,
    common: String,
    source: String,
    source_identity: crate::project_root_observation::CheckoutIdentity,
    exact_checkout_oid: String,
}

fn open_directory_nofollow(path: &std::path::Path) -> DbResult<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let err = || DbError::Serialization(std::io::Error::last_os_error().to_string());
    let root = std::ffi::CString::new("/").expect("static path");
    let fd = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return Err(err());
    }
    let mut current = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    if !path.is_absolute() {
        return Err(DbError::Serialization("parent is not absolute".into()));
    }
    for component in path.components() {
        match component {
            std::path::Component::RootDir => (),
            std::path::Component::Normal(name) => {
                let name = std::ffi::CString::new(name.as_bytes())
                    .map_err(|_| DbError::Serialization("NUL in path".into()))?;
                let fd = unsafe {
                    libc::openat(
                        current.as_raw_fd(),
                        name.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                    )
                };
                if fd < 0 {
                    return Err(err());
                }
                current = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
            }
            std::path::Component::Prefix(_)
            | std::path::Component::CurDir
            | std::path::Component::ParentDir => {
                return Err(DbError::Serialization("invalid parent path".into()))
            }
        }
    }
    Ok(current)
}

#[cfg(target_os = "macos")]
fn has_extended_acl(fd: &std::os::fd::OwnedFd) -> DbResult<bool> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn filesec_init() -> *mut libc::c_void;
        fn filesec_free(fsec: *mut libc::c_void);
        fn filesec_query_property(
            fsec: *mut libc::c_void,
            property: libc::c_int,
            valid: *mut libc::c_int,
        ) -> libc::c_int;
        #[cfg_attr(target_arch = "x86_64", link_name = "fstatx_np$INODE64")]
        fn fstatx_np(
            fd: libc::c_int,
            stat: *mut libc::stat,
            fsec: *mut libc::c_void,
        ) -> libc::c_int;
    }
    let fsec = unsafe { filesec_init() };
    if fsec.is_null() {
        return Err(DbError::Serialization(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    let mut valid = 0;
    let result = unsafe {
        if fstatx_np(fd.as_raw_fd(), stat.as_mut_ptr(), fsec) != 0 {
            Err(std::io::Error::last_os_error())
        } else if filesec_query_property(fsec, 5, &mut valid) != 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    unsafe {
        filesec_free(fsec);
    }
    result.map_err(|e| DbError::Serialization(e.to_string()))?;
    Ok(valid != 0)
}

#[cfg(target_os = "macos")]
fn reject_extended_acl(fd: &std::os::fd::OwnedFd) -> DbResult<()> {
    if has_extended_acl(fd)? {
        return Err(DbError::Serialization(
            "workspace parent has an extended ACL".into(),
        ));
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
fn require_private_directory(path: &std::path::Path) -> DbResult<()> {
    let fd = open_directory_nofollow(path)?;
    require_private_fd(&fd)
}

fn require_private_fd(fd: &std::os::fd::OwnedFd) -> DbResult<()> {
    use std::os::unix::fs::MetadataExt;
    #[cfg(target_os = "macos")]
    reject_extended_acl(fd)?;
    let file = std::fs::File::from(
        fd.try_clone()
            .map_err(|e| DbError::Serialization(e.to_string()))?,
    );
    let metadata = file
        .metadata()
        .map_err(|e| DbError::Serialization(e.to_string()))?;
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
        return Err(DbError::Serialization(
            "workspace parent is not private".into(),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ParentKind {
    Managed,
    External,
}

impl ParentKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::External => "external",
        }
    }
    fn parse(value: &str) -> DbResult<Self> {
        match value {
            "managed" => Ok(Self::Managed),
            "external" => Ok(Self::External),
            _ => Err(DbError::Serialization(
                "invalid composition parent kind".into(),
            )),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ExternalCompositionParent {
    path: std::path::PathBuf,
    identity: String,
    #[cfg(target_os = "macos")]
    home: Option<std::sync::Arc<mac_home::Home>>,
    #[cfg(all(target_os = "macos", any(test, feature = "test-support")))]
    fixture: Option<std::sync::Arc<mac_fixture_authority::Custody>>,
    #[cfg(all(target_os = "macos", any(test, feature = "test-support")))]
    qualification_anchor: Option<(std::path::PathBuf, String)>,
}

impl ExternalCompositionParent {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn observe(path: &std::path::Path) -> DbResult<Self> {
        let fd = open_directory_nofollow(path)?;
        require_private_fd(&fd)?;
        let identity = fd_identity(&fd)?;
        if crate::project_root_observation::directory_identity(path)
            .map_err(DbError::Serialization)?
            != identity
        {
            return Err(DbError::Serialization("external parent changed".into()));
        }
        Ok(Self {
            path: path.to_owned(),
            identity,
            #[cfg(target_os = "macos")]
            home: None,
            #[cfg(all(target_os = "macos", any(test, feature = "test-support")))]
            fixture: None,
            #[cfg(all(target_os = "macos", any(test, feature = "test-support")))]
            qualification_anchor: None,
        })
    }

    #[cfg(all(target_os = "macos", any(test, feature = "test-support")))]
    fn open_assuming_qualification_topology(
        &self,
        anchor: &std::path::Path,
        anchor_identity: &str,
        targets: &[std::path::PathBuf],
        managed_plan: bool,
        relationship: impl Fn(
            &std::path::Path,
            &std::path::Path,
        ) -> Result<Option<&'static str>, String>,
    ) -> DbResult<std::os::fd::OwnedFd> {
        let root = open_directory_nofollow(anchor)?;
        mac_fixture_authority::local_apfs(&root)?;
        if fd_identity(&root)? != anchor_identity {
            return Err(DbError::Serialization(
                "qualification anchor changed".into(),
            ));
        }
        let device = anchor_identity.split(':').next();
        for path in std::iter::once(&self.path).chain(targets.iter()) {
            if path == anchor || !path.starts_with(anchor) {
                return Err(DbError::Serialization(
                    "qualification path outside anchor".into(),
                ));
            }
            let fd = open_directory_nofollow(path)?;
            mac_fixture_authority::local_apfs(&fd)?;
            let identity = fd_identity(&fd)?;
            if identity.split(':').next() != device
                || crate::project_root_observation::directory_identity(path)
                    .map_err(DbError::Serialization)?
                    != identity
            {
                return Err(DbError::Serialization(
                    "qualification path changed or crossed volume".into(),
                ));
            }
        }
        if (managed_plan && targets.is_empty())
            || (!managed_plan
                && (targets.len() != 3 || targets[0] == targets[1] || targets[1] == targets[2]))
        {
            return Err(DbError::Serialization(
                "qualification requires the configured Project roots".into(),
            ));
        }
        let paths: Vec<&std::path::Path> = std::iter::once(self.path.as_path())
            .chain(targets.iter().map(std::path::PathBuf::as_path))
            .collect();
        for (i, left) in paths.iter().enumerate() {
            for (j, right) in paths.iter().enumerate().skip(i + 1) {
                if !managed_plan && i == 1 && j == 3 && left == right {
                    continue;
                }
                if left == right
                    || left.starts_with(right)
                    || right.starts_with(left)
                    || relationship(left, right)
                        .map_err(DbError::Serialization)?
                        .is_some()
                {
                    return Err(DbError::Serialization("qualification roots overlap".into()));
                }
            }
        }
        let fd = open_directory_nofollow(&self.path)?;
        require_private_fd(&fd)?;
        if fd_identity(&fd)? != self.identity {
            return Err(DbError::Serialization("external parent changed".into()));
        }
        Ok(fd)
    }

    #[cfg(all(test, target_os = "linux"))]
    fn open(&self, targets: &[std::path::PathBuf]) -> DbResult<std::os::fd::OwnedFd> {
        self.open_with_relationship(
            targets,
            crate::project_root_observation::physical_relationship,
        )
    }

    #[cfg(target_os = "linux")]
    fn open_with_relationship(
        &self,
        targets: &[std::path::PathBuf],
        relationship: impl Fn(
            &std::path::Path,
            &std::path::Path,
        ) -> Result<Option<&'static str>, String>,
    ) -> DbResult<std::os::fd::OwnedFd> {
        for target in targets {
            if self.path.starts_with(target) || target.starts_with(&self.path) {
                return Err(DbError::Serialization(
                    "external parent overlaps a supplied root".into(),
                ));
            }
            if let Some(reason) =
                relationship(&self.path, target).map_err(DbError::Serialization)?
            {
                return Err(DbError::Serialization(format!(
                    "external parent overlaps a Project root: {reason}"
                )));
            }
        }
        let fd = open_directory_nofollow(&self.path)?;
        require_private_fd(&fd)?;
        if fd_identity(&fd)? != self.identity
            || crate::project_root_observation::directory_identity(&self.path)
                .map_err(DbError::Serialization)?
                != self.identity
        {
            return Err(DbError::Serialization("external parent changed".into()));
        }
        Ok(fd)
    }

    fn open_managed_plan_with_relationship(
        &self,
        targets: &[std::path::PathBuf],
        relationship: impl Fn(
            &std::path::Path,
            &std::path::Path,
        ) -> Result<Option<&'static str>, String>,
    ) -> DbResult<std::os::fd::OwnedFd> {
        #[cfg(target_os = "macos")]
        if let Some(home) = &self.home {
            return home.open(targets);
        }
        #[cfg(all(target_os = "macos", any(test, feature = "test-support")))]
        if let Some((anchor, identity)) = &self.qualification_anchor {
            if self.fixture.is_some() {
                return self.open_with_relationship(targets, relationship);
            }
            return self.open_assuming_qualification_topology(
                anchor,
                identity,
                targets,
                true,
                relationship,
            );
        }
        self.open_with_relationship(targets, relationship)
    }

    #[cfg(not(target_os = "linux"))]
    fn open_with_relationship(
        &self,
        targets: &[std::path::PathBuf],
        relationship: impl Fn(
            &std::path::Path,
            &std::path::Path,
        ) -> Result<Option<&'static str>, String>,
    ) -> DbResult<std::os::fd::OwnedFd> {
        let _ = (&targets, &relationship);
        #[cfg(target_os = "macos")]
        if let Some(home) = &self.home {
            return home.open(targets);
        }
        #[cfg(all(target_os = "macos", any(test, feature = "test-support")))]
        if let Some(custody) = &self.fixture {
            return custody.open(&self.path, targets, relationship);
        }
        #[cfg(all(target_os = "macos", any(test, feature = "test-support")))]
        if let Some((anchor, identity)) = &self.qualification_anchor {
            return self.open_assuming_qualification_topology(
                anchor,
                identity,
                targets,
                false,
                relationship,
            );
        }
        Err(DbError::Serialization(
            "external composition physical separation unavailable on this platform".into(),
        ))
    }
}

#[cfg(all(target_os = "macos", any(test, feature = "test-support")))]
pub(crate) mod mac_fixture_authority;

fn open_private_parent(
    parent: &std::path::Path,
    expected_source: &str,
) -> DbResult<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let private_root = parent
        .parent()
        .ok_or_else(|| DbError::Serialization("missing private root".into()))?;
    let source = private_root
        .parent()
        .ok_or_else(|| DbError::Serialization("missing source".into()))?;
    if parent.file_name() != Some(std::ffi::OsStr::new("compositions"))
        || private_root.file_name() != Some(std::ffi::OsStr::new(".phoenix"))
    {
        return Err(DbError::Serialization("invalid private parent".into()));
    }
    let source_fd = open_directory_nofollow(source)?;
    if fd_identity(&source_fd)? != expected_source {
        return Err(DbError::Serialization("source checkout changed".into()));
    }
    let open_child =
        |fd: &std::os::fd::OwnedFd, name: &std::ffi::CStr| -> DbResult<std::os::fd::OwnedFd> {
            let raw = unsafe {
                libc::openat(
                    fd.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                )
            };
            if raw < 0 {
                return Err(DbError::Serialization(
                    std::io::Error::last_os_error().to_string(),
                ));
            }
            Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(raw) })
        };
    let private_fd = open_child(&source_fd, c".phoenix")?;
    require_private_fd(&private_fd)?;
    let parent_fd = open_child(&private_fd, c"compositions")?;
    require_private_fd(&parent_fd)?;
    if fd_identity(&source_fd)?
        != crate::project_root_observation::directory_identity(source)
            .map_err(DbError::Serialization)?
        || fd_identity(&private_fd)?
            != crate::project_root_observation::directory_identity(private_root)
                .map_err(DbError::Serialization)?
        || fd_identity(&parent_fd)?
            != crate::project_root_observation::directory_identity(parent)
                .map_err(DbError::Serialization)?
    {
        return Err(DbError::Serialization(
            "workspace parent chain changed".into(),
        ));
    }
    Ok(parent_fd)
}

async fn require_live_lease(
    query: impl std::future::Future<Output = DbResult<Option<i64>>>,
    now: impl FnOnce() -> i64,
) -> DbResult<()> {
    let lease = query.await?;
    if lease.is_none_or(|until| until <= now()) {
        return Err(DbError::Serialization("preparation claim lost".into()));
    }
    Ok(())
}

fn open_authorized_parent(
    parent: &std::path::Path,
    source: &str,
    source_identity: &str,
    targets: &[std::path::PathBuf],
    kind: ParentKind,
    external: Option<&ExternalCompositionParent>,
) -> DbResult<std::os::fd::OwnedFd> {
    open_authorized_parent_with_relationship(
        parent,
        source,
        source_identity,
        targets,
        kind,
        external,
        crate::project_root_observation::physical_relationship,
    )
}

#[allow(clippy::too_many_arguments)]
fn open_authorized_parent_with_relationship(
    parent: &std::path::Path,
    source: &str,
    source_identity: &str,
    targets: &[std::path::PathBuf],
    kind: ParentKind,
    external: Option<&ExternalCompositionParent>,
    relationship: impl Fn(&std::path::Path, &std::path::Path) -> Result<Option<&'static str>, String>,
) -> DbResult<std::os::fd::OwnedFd> {
    match kind {
        ParentKind::Managed => {
            if parent != std::path::Path::new(source).join(".phoenix/compositions") {
                return Err(DbError::Serialization("managed parent changed".into()));
            }
            open_private_parent(parent, source_identity)
        }
        ParentKind::External => {
            let authority = external.ok_or_else(|| {
                DbError::Serialization("external parent authority unavailable".into())
            })?;
            if authority.path != parent {
                return Err(DbError::Serialization(
                    "external parent authority changed".into(),
                ));
            }
            let mut roots = targets.to_vec();
            roots.push(std::path::PathBuf::from(source));
            authority.open_with_relationship(&roots, relationship)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_workspace_paths(
    destination: &std::path::Path,
    parent_identity: &str,
    source_identity: &str,
    source: &str,
    parent_kind: ParentKind,
    external: Option<&ExternalCompositionParent>,
    directory_identity: &str,
    targets: &[std::path::PathBuf; 2],
    identities: &[String; 2],
    links: &[String; 2],
) -> DbResult<()> {
    verify_workspace_paths_named(
        destination,
        parent_identity,
        source_identity,
        source,
        parent_kind,
        external,
        directory_identity,
        targets,
        identities,
        links,
        ["0-managed", "1-shared"],
    )
}

#[allow(clippy::too_many_arguments)]
fn verify_workspace_paths_named<const N: usize>(
    destination: &std::path::Path,
    parent_identity: &str,
    source_identity: &str,
    source: &str,
    parent_kind: ParentKind,
    external: Option<&ExternalCompositionParent>,
    directory_identity: &str,
    targets: &[std::path::PathBuf; N],
    identities: &[String; N],
    links: &[String; N],
    names: [&str; N],
) -> DbResult<()> {
    use std::os::unix::fs::MetadataExt;
    let parent = destination
        .parent()
        .ok_or_else(|| DbError::Serialization("missing parent".into()))?;
    let parent_fd = open_authorized_parent(
        parent,
        source,
        source_identity,
        targets,
        parent_kind,
        external,
    )?;
    if fd_identity(&parent_fd)? != parent_identity
        || crate::project_root_observation::directory_identity(destination)
            .map_err(DbError::Serialization)?
            != directory_identity
    {
        return Err(DbError::Serialization("workspace directory changed".into()));
    }
    for n in 0..N {
        let path = destination.join(names[n]);
        let metadata =
            std::fs::symlink_metadata(&path).map_err(|e| DbError::Serialization(e.to_string()))?;
        if format!("{}:{}", metadata.dev(), metadata.ino()) != links[n]
            || std::fs::read_link(path).map_err(|e| DbError::Serialization(e.to_string()))?
                != targets[n]
            || crate::project_root_observation::directory_identity(&targets[n])
                .map_err(DbError::Serialization)?
                != identities[n]
        {
            return Err(DbError::Serialization("workspace mapping changed".into()));
        }
    }
    Ok(())
}

fn is_detached_at_pin(
    symbolic: Option<i32>,
    head_ok: bool,
    head: &[u8],
    again: Option<i32>,
    expected: &str,
) -> bool {
    symbolic == Some(1)
        && again == Some(1)
        && head_ok
        && std::str::from_utf8(head).ok().map(str::trim) == Some(expected)
}

fn verify_checkout_head(path: &std::path::Path, expected: &str) -> DbResult<()> {
    let run = |args: &[&str]| -> DbResult<std::process::Output> {
        let mut command = phoenix_core::git::command();
        for (key, _) in std::env::vars_os() {
            if key.as_encoded_bytes().starts_with(b"GIT_") {
                command.env_remove(key);
            }
        }
        command
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args(args)
            .current_dir(path)
            .output()
            .map_err(|e| DbError::Serialization(e.to_string()))
    };
    let symbolic = run(&["symbolic-ref", "-q", "HEAD"])?;
    let head = run(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    let symbolic_again = run(&["symbolic-ref", "-q", "HEAD"])?;
    if !is_detached_at_pin(
        symbolic.status.code(),
        head.status.success(),
        &head.stdout,
        symbolic_again.status.code(),
        expected,
    ) {
        return Err(DbError::Serialization(
            "managed checkout HEAD changed".into(),
        ));
    }
    Ok(())
}

fn fd_identity(fd: &std::os::fd::OwnedFd) -> DbResult<String> {
    use std::os::unix::fs::MetadataExt;
    let file = std::fs::File::from(
        fd.try_clone()
            .map_err(|e| DbError::Serialization(e.to_string()))?,
    );
    let m = file
        .metadata()
        .map_err(|e| DbError::Serialization(e.to_string()))?;
    Ok(format!("{}:{}", m.dev(), m.ino()))
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn compose_workspace_links<const N: usize>(
    destination: &std::path::Path,
    targets: &[std::path::PathBuf; N],
    identities: &[String; N],
    parent_identity: &str,
    source: &str,
    source_identity: &str,
    parent_kind: ParentKind,
    external: Option<&ExternalCompositionParent>,
    names: [&str; N],
) -> DbResult<(String, [String; N])> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let parent = destination
        .parent()
        .ok_or_else(|| DbError::Serialization("missing parent".into()))?;
    let name = destination
        .file_name()
        .ok_or_else(|| DbError::Serialization("missing destination name".into()))?;
    let name = std::ffi::CString::new(name.as_bytes())
        .map_err(|_| DbError::Serialization("NUL in destination".into()))?;
    let parent_fd = open_authorized_parent(
        parent,
        source,
        source_identity,
        targets,
        parent_kind,
        external,
    )?;
    if fd_identity(&parent_fd)? != parent_identity
        || crate::project_root_observation::directory_identity(parent)
            .map_err(DbError::Serialization)?
            != parent_identity
    {
        return Err(DbError::Serialization("workspace parent changed".into()));
    }
    if unsafe { libc::mkdirat(parent_fd.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
        return Err(DbError::Serialization(format!(
            "exclusive workspace mkdir failed: {}",
            std::io::Error::last_os_error()
        )));
    }
    let fd = unsafe {
        libc::openat(
            parent_fd.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return Err(DbError::Serialization(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    let directory_fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    let directory = fd_identity(&directory_fd)?;
    if crate::project_root_observation::directory_identity(destination)
        .map_err(DbError::Serialization)?
        != directory
    {
        return Err(DbError::Serialization("workspace directory changed".into()));
    }
    let mut links = Vec::new();
    for n in 0..N {
        if crate::project_root_observation::directory_identity(&targets[n])
            .map_err(DbError::Serialization)?
            != identities[n]
        {
            return Err(DbError::Serialization("captured target changed".into()));
        }
        let exposure = destination.join(names[n]);
        let target = std::ffi::CString::new(targets[n].as_os_str().as_bytes())
            .map_err(|_| DbError::Serialization("NUL in target".into()))?;
        let name = std::ffi::CString::new(names[n]).expect("fixed name");
        if unsafe { libc::symlinkat(target.as_ptr(), directory_fd.as_raw_fd(), name.as_ptr()) } != 0
        {
            return Err(DbError::Serialization(
                std::io::Error::last_os_error().to_string(),
            ));
        }
        let m = std::fs::symlink_metadata(&exposure)
            .map_err(|e| DbError::Serialization(e.to_string()))?;
        if std::fs::read_link(&exposure).map_err(|e| DbError::Serialization(e.to_string()))?
            != targets[n]
        {
            return Err(DbError::Serialization("link target changed".into()));
        }
        links.push(format!("{}:{}", m.dev(), m.ino()));
    }
    if fd_identity(&open_authorized_parent(
        parent,
        source,
        source_identity,
        targets,
        parent_kind,
        external,
    )?)? != parent_identity
        || fd_identity(&parent_fd)? != parent_identity
        || fd_identity(&directory_fd)? != directory
        || crate::project_root_observation::directory_identity(parent)
            .map_err(DbError::Serialization)?
            != parent_identity
        || crate::project_root_observation::directory_identity(destination)
            .map_err(DbError::Serialization)?
            != directory
    {
        return Err(DbError::Serialization("workspace directory changed".into()));
    }
    for n in 0..N {
        let link = destination.join(names[n]);
        let m =
            std::fs::symlink_metadata(&link).map_err(|e| DbError::Serialization(e.to_string()))?;
        if format!("{}:{}", m.dev(), m.ino()) != links[n]
            || std::fs::read_link(link).map_err(|e| DbError::Serialization(e.to_string()))?
                != targets[n]
            || crate::project_root_observation::directory_identity(&targets[n])
                .map_err(DbError::Serialization)?
                != identities[n]
        {
            return Err(DbError::Serialization(
                "workspace changed during preparation".into(),
            ));
        }
    }
    let links = links
        .try_into()
        .map_err(|_| DbError::Serialization("incomplete workspace".into()))?;
    Ok((directory, links))
}

#[allow(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    reason = "verify the entire one-shot composition"
)]
fn compose_workspace(
    destination: &std::path::Path,
    targets: &[std::path::PathBuf; 2],
    identities: [String; 2],
    parent_identity: &str,
    registration: String,
    common: String,
    source: String,
    source_identity: crate::project_root_observation::CheckoutIdentity,
    exact_checkout_oid: String,
    parent_kind: ParentKind,
    external: Option<&ExternalCompositionParent>,
) -> DbResult<VerifiedWorkspace> {
    let (directory, links) = compose_workspace_links(
        destination,
        targets,
        &identities,
        parent_identity,
        &source,
        &source_identity.checkout,
        parent_kind,
        external,
        ["0-managed", "1-shared"],
    )?;
    let checkout = crate::project_root_observation::checkout_identity(&targets[0])
        .map_err(DbError::Serialization)?;
    let fingerprint = phoenix_core::git::observe_linked_worktree_fingerprint(&targets[0])
        .ok_or_else(|| DbError::Serialization("missing registration".into()))?;
    if checkout.checkout != identities[0]
        || format!("{}:{}", checkout.git_dir, fingerprint) != registration
        || checkout.common_dir != common
    {
        return Err(DbError::Serialization("checkout witness changed".into()));
    }
    crate::project_root_observation::verify_checkout_identity(
        std::path::Path::new(&source),
        &source_identity,
    )
    .map_err(DbError::Serialization)?;
    verify_checkout_head(&targets[0], &exact_checkout_oid)?;
    Ok(VerifiedWorkspace {
        directory_identity: directory,
        parent_identity: parent_identity.to_owned(),
        parent_kind,
        identities,
        links,
        destination: destination
            .to_str()
            .ok_or_else(|| DbError::Serialization("non UTF-8 destination".into()))?
            .to_owned(),
        targets: targets.clone(),
        registration,
        common,
        source,
        source_identity,
        exact_checkout_oid,
    })
}

impl Database {
    #[cfg(target_os = "macos")]
    pub(super) fn prepare_mac_managed_project_parent(
        &self,
        capture: &crate::project_root_observation::ValidatedProjectCapture,
    ) -> DbResult<()> {
        let authority = self
            .external_composition_parent
            .as_ref()
            .ok_or_else(|| DbError::Serialization("managed Project parent unavailable".into()))?;
        let Some(home) = &authority.home else {
            return Ok(());
        };
        capture.verify_current().map_err(DbError::Serialization)?;
        let mut paths = Vec::new();
        for (kind, configured, resolved, checkout, directory) in capture.roots() {
            let configured = std::path::PathBuf::from(configured);
            if crate::project_root_observation::directory_identity(&configured)
                .map_err(DbError::Serialization)?
                != crate::project_root_observation::directory_identity(std::path::Path::new(
                    resolved,
                ))
                .map_err(DbError::Serialization)?
            {
                return Err(DbError::Serialization(
                    "managed Project root changed".into(),
                ));
            }
            let expected = match (kind.as_str(), checkout, directory) {
                ("git_checkout", Some(checkout), None) => &checkout.checkout,
                ("directory", None, Some(directory)) => directory,
                _ => {
                    return Err(DbError::Serialization(
                        "invalid captured Project root".into(),
                    ))
                }
            };
            paths.push((configured, expected.clone()));
        }
        home.prepare(&paths)?;
        capture.verify_current().map_err(DbError::Serialization)?;
        Ok(())
    }

    /// The configured composition and effect-custody namespace, not workspace authority.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[must_use]
    pub fn project_custody_parent(&self) -> Option<&std::path::Path> {
        self.external_composition_parent
            .as_ref()
            .map(|parent| parent.path.as_path())
    }

    #[must_use]
    pub fn managed_project_parent_available(&self) -> bool {
        self.external_composition_parent
            .as_ref()
            .is_some_and(|authority| {
                #[cfg(target_os = "macos")]
                if let Some(home) = &authority.home {
                    return home.available();
                }
                open_directory_nofollow(&authority.path)
                    .and_then(|fd| {
                        require_private_fd(&fd)?;
                        if fd_identity(&fd)? != authority.identity {
                            return Err(DbError::Serialization("external parent changed".into()));
                        }
                        Ok(())
                    })
                    .is_ok()
            })
    }

    /// Bind the managed Project layout to an explicitly pinned local APFS home.
    ///
    /// # Errors
    /// Returns an error if the home cannot be pinned on local APFS.
    #[cfg(target_os = "macos")]
    pub fn with_mac_managed_project_home(self, home: &std::path::Path) -> DbResult<Self> {
        let pinned = mac_home::Home::pin(home)?;
        pinned.require_account_home()?;
        self.bind_mac_managed_project_home(home, pinned)
    }

    #[cfg(all(target_os = "macos", feature = "test-support"))]
    pub fn with_disposable_mac_managed_project_home(
        self,
        home: &std::path::Path,
    ) -> DbResult<Self> {
        let pinned = mac_home::Home::pin(home)?;
        self.bind_mac_managed_project_home(home, pinned)
    }

    #[cfg(target_os = "macos")]
    fn bind_mac_managed_project_home(
        mut self,
        home: &std::path::Path,
        pinned: std::sync::Arc<mac_home::Home>,
    ) -> DbResult<Self> {
        self.external_composition_parent = Some(ExternalCompositionParent {
            path: home.join("Developer/Phoenix"),
            identity: String::new(),
            home: Some(pinned),
            #[cfg(any(test, feature = "test-support"))]
            fixture: None,
            #[cfg(any(test, feature = "test-support"))]
            qualification_anchor: None,
        });
        Ok(self)
    }

    #[cfg(feature = "test-support")]
    pub fn with_qualification_composition_parent(
        mut self,
        path: &std::path::Path,
    ) -> DbResult<Self> {
        self.external_composition_parent = Some(ExternalCompositionParent::observe(path)?);
        Ok(self)
    }

    /// Private hosted qualification only. The caller assumes ordinary local APFS directories
    /// with no custom mounts or firmlinks beneath the anchor and stable topology.
    ///
    /// # Errors
    /// Returns an error when the anchor or parent cannot be opened or validated.
    #[cfg(all(target_os = "macos", feature = "test-support"))]
    pub fn with_mac_qualification_parent_assuming_hosted_topology(
        mut self,
        path: &std::path::Path,
        anchor: &std::path::Path,
    ) -> DbResult<Self> {
        let fd = open_directory_nofollow(anchor)?;
        mac_fixture_authority::local_apfs(&fd)?;
        let mut authority = ExternalCompositionParent::observe(path)?;
        authority.qualification_anchor = Some((anchor.to_owned(), fd_identity(&fd)?));
        self.external_composition_parent = Some(authority);
        Ok(self)
    }

    /// Prepare a mixed managed/shared workspace once; uncertain effects remain blocked.
    ///
    /// # Errors
    /// Returns an error if admission, filesystem verification, or settlement fails.
    #[cfg(unix)]
    #[allow(
        clippy::too_many_lines,
        reason = "bind admission to the verified composition"
    )]
    pub async fn prepare_project_workspace(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        destination: &std::path::Path,
    ) -> DbResult<()> {
        self.prepare_project_workspace_inner(request_id, claim, destination, || {})
            .await
    }

    #[cfg(feature = "test-support")]
    pub async fn test_prepare_project_workspace_after_compose(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        destination: &std::path::Path,
        after_compose: impl FnOnce(),
    ) -> DbResult<()> {
        self.prepare_project_workspace_inner(request_id, claim, destination, after_compose)
            .await
    }

    #[cfg(unix)]
    #[allow(clippy::too_many_lines)]
    async fn prepare_project_workspace_inner(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        destination: &std::path::Path,
        after_compose: impl FnOnce(),
    ) -> DbResult<()> {
        let destination_str = destination
            .to_str()
            .ok_or_else(|| DbError::Serialization("non UTF-8 destination".into()))?;
        let parent = destination
            .parent()
            .ok_or_else(|| DbError::Serialization("missing parent".into()))?;
        if destination.file_name().is_none()
            || destination.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir | std::path::Component::CurDir
                )
            })
        {
            return Err(DbError::Serialization("invalid destination".into()));
        }
        let facts: (String, String, String, String, String, String) = sqlx::query_as("SELECT r.resource_identity, e.checkout_identity, x.resolved_path, x.directory_identity, e.registration_identity, e.common_identity FROM product_creation_project_root_starts s JOIN product_creation_resource_reservations r ON r.id=s.reservation_id JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id JOIN product_creation_project_roots x ON x.request_id=s.request_id AND x.ordinal=1 WHERE s.request_id=?1 AND s.ordinal=0 AND r.status='present' AND x.directory_identity IS NOT NULL")
            .bind(request_id).fetch_one(&self.pool).await?;
        let source: String = sqlx::query_scalar("SELECT resolved_path FROM product_creation_project_roots WHERE request_id=?1 AND ordinal=0").bind(request_id).fetch_one(&self.pool).await?;
        let exact_checkout_oid: String = sqlx::query_scalar("SELECT exact_checkout_oid FROM product_creation_project_root_starts WHERE request_id=?1 AND ordinal=0").bind(request_id).fetch_one(&self.pool).await?;
        let captured_source: (String, String, String) = sqlx::query_as("SELECT checkout_identity, git_dir_identity, common_dir_identity FROM product_creation_project_roots WHERE request_id=?1 AND ordinal=0 AND kind='git_checkout'")
            .bind(request_id).fetch_one(&self.pool).await?;
        let source_identity = crate::project_root_observation::CheckoutIdentity {
            checkout: captured_source.0,
            git_dir: captured_source.1,
            common_dir: captured_source.2,
        };
        crate::project_root_observation::verify_checkout_identity(
            std::path::Path::new(&source),
            &source_identity,
        )
        .map_err(DbError::Serialization)?;
        let targets = [
            std::path::PathBuf::from(&facts.0),
            std::path::PathBuf::from(&facts.2),
        ];
        let parent_kind = if self
            .external_composition_parent
            .as_ref()
            .is_some_and(|a| a.path == parent)
        {
            ParentKind::External
        } else {
            ParentKind::Managed
        };
        let private_parent = open_authorized_parent(
            parent,
            &source,
            &source_identity.checkout,
            &targets,
            parent_kind,
            self.external_composition_parent.as_ref(),
        )?;
        let parent_identity = fd_identity(&private_parent)?;
        let checkout = crate::project_root_observation::checkout_identity(&targets[0])
            .map_err(DbError::Serialization)?;
        let fingerprint = phoenix_core::git::observe_linked_worktree_fingerprint(&targets[0])
            .ok_or_else(|| DbError::Serialization("missing registration".into()))?;
        if format!("{}:{}", checkout.git_dir, fingerprint) != facts.4
            || checkout.common_dir != facts.5
        {
            return Err(DbError::Serialization("checkout witness changed".into()));
        }
        verify_checkout_head(&targets[0], &exact_checkout_oid)?;
        let identities = [facts.1, facts.3];
        for n in 0..2 {
            if crate::project_root_observation::directory_identity(&targets[n])
                .map_err(DbError::Serialization)?
                != identities[n]
            {
                return Err(DbError::Serialization("captured target changed".into()));
            }
        }
        if !self
            .admit_project_workspace_preparation(
                request_id,
                claim,
                destination_str,
                &parent_identity,
                parent_kind,
            )
            .await?
        {
            return Err(DbError::Serialization(
                "preparation already admitted or claim lost".into(),
            ));
        }
        let admitted: (String, String, String, String, String, String, String, String) = sqlx::query_as("SELECT p.destination, r.resource_identity, e.checkout_identity, x.resolved_path, x.directory_identity, e.registration_identity, e.common_identity, g.resolved_path FROM project_workspace_preparations p JOIN product_creation_project_root_starts st ON st.request_id=p.request_id AND st.ordinal=0 AND st.reservation_id=p.reservation_id JOIN product_creation_resource_reservations r ON r.id=st.reservation_id AND r.request_id=p.request_id AND r.status='present' JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id JOIN product_creation_project_roots x ON x.request_id=p.request_id AND x.ordinal=1 AND x.kind='directory' JOIN product_creation_project_roots g ON g.request_id=p.request_id AND g.ordinal=0 AND g.kind='git_checkout' JOIN product_creation_jobs j ON j.request_id=p.request_id WHERE p.request_id=?1 AND p.generation=?2 AND p.worker_id=?3 AND p.claim_token=?4 AND p.directory_identity IS NULL AND j.status='claimed' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?5")
            .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
            .bind(self.product_creation_fence_now()).fetch_one(&self.pool).await?;
        if admitted.0 != destination_str
            || admitted.1 != facts.0
            || admitted.2 != identities[0]
            || admitted.3 != facts.2
            || admitted.4 != identities[1]
            || admitted.5 != facts.4
            || admitted.6 != facts.5
            || admitted.7 != source
        {
            return Err(DbError::Serialization(
                "workspace facts changed after admission".into(),
            ));
        }
        verify_checkout_head(&targets[0], &exact_checkout_oid)?;
        let verified = compose_workspace(
            std::path::Path::new(&admitted.0),
            &targets,
            identities,
            &parent_identity,
            admitted.5,
            admitted.6,
            admitted.7,
            source_identity,
            exact_checkout_oid,
            parent_kind,
            self.external_composition_parent.as_ref(),
        )?;
        after_compose();
        if !self
            .finish_project_workspace_preparation(request_id, claim, verified)
            .await?
        {
            return Err(DbError::Serialization("preparation claim lost".into()));
        }
        self.read_prepared_project_workspace(request_id, claim)
            .await?;
        Ok(())
    }

    /// Read and verify a complete preparation against the accepted capture and live claim.
    ///
    /// # Errors
    /// Returns an error if the claim, mapping, or physical witnesses no longer match.
    #[cfg(unix)]
    #[allow(
        clippy::too_many_lines,
        reason = "revalidate the complete ordered mapping"
    )]
    pub async fn read_prepared_project_workspace(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
    ) -> DbResult<String> {
        self.verify_project_workspace(request_id, Some(claim), 0)
            .await
    }

    /// Revalidate the physical mapping for a live delivery claim.
    ///
    /// # Errors
    /// Returns an error if the mapping, filesystem witnesses, or claim have changed.
    pub async fn verify_project_workspace_for_delivery(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
    ) -> DbResult<String> {
        self.verify_project_workspace(request_id, Some(claim), 1)
            .await
    }

    #[cfg(unix)]
    pub async fn published_project_browser_roots(
        &self,
        request: &str,
    ) -> DbResult<Vec<ProjectBrowserRoot>> {
        let policy: String = sqlx::query_scalar(
            "SELECT git_policy FROM product_creation_projects WHERE request_id=?1",
        )
        .bind(request)
        .fetch_one(&self.pool)
        .await?;
        match policy.as_str() {
            "direct" => self.supplied_browser_roots(request).await,
            "managed" => {
                self.verify_published_managed_project_workspace(request)
                    .await?;
                let plan = self.managed_project_plan(request).await?;
                let mut roots = Vec::new();
                for root in plan.roots() {
                    let ordinal = root.ordinal();
                    let (source, path, identity, shared) = match root {
                        ManagedProjectRoot::Checkout { source, .. } => {
                            let (path, identity): (String, String) = sqlx::query_as(
                                "SELECT r.resource_identity,e.checkout_identity
                                 FROM product_creation_project_root_starts s
                                 JOIN product_creation_resource_reservations r ON r.id=s.reservation_id AND r.request_id=s.request_id AND r.status='present'
                                 JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id
                                 WHERE s.request_id=?1 AND s.ordinal=?2",
                            ).bind(request).bind(ordinal).fetch_one(&self.pool).await?;
                            (source, std::path::PathBuf::from(path), identity, false)
                        }
                        ManagedProjectRoot::Shared {
                            source, identity, ..
                        } => (source, source.clone(), identity.clone(), true),
                    };
                    roots.push(ProjectBrowserRoot::new(
                        ordinal, source, path, identity, shared,
                    ));
                }
                Ok(roots)
            }
            _ => Err(DbError::Serialization(
                "unsupported Project workspace".into(),
            )),
        }
    }

    #[cfg(unix)]
    pub async fn verify_published_direct_project_workspace(
        &self,
        request_id: &str,
    ) -> DbResult<String> {
        let direct: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_projects WHERE request_id=?1 AND git_policy='direct')")
            .bind(request_id).fetch_one(&self.pool).await?;
        if !direct {
            return Err(DbError::Serialization(
                "not a direct Project request".into(),
            ));
        }
        self.verify_project_workspace(request_id, None, 2).await
    }

    #[cfg(unix)]
    pub async fn verify_published_managed_project_workspace(
        &self,
        request_id: &str,
    ) -> DbResult<String> {
        let managed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_projects WHERE request_id=?1 AND git_policy='managed')")
            .bind(request_id).fetch_one(&self.pool).await?;
        if !managed {
            return Err(DbError::Serialization(
                "not a managed Project request".into(),
            ));
        }
        self.verify_project_workspace(request_id, None, 2).await
    }

    #[cfg(feature = "test-support")]
    pub async fn verify_published_project_workspace_for_qualification(
        &self,
        request_id: &str,
    ) -> DbResult<String> {
        self.verify_project_workspace(request_id, None, 2).await
    }

    #[allow(clippy::too_many_lines)]
    async fn verify_project_workspace(
        &self,
        request_id: &str,
        claim: Option<&ProductCreationClaim>,
        mode: i64,
    ) -> DbResult<String> {
        use std::os::unix::fs::MetadataExt;
        if mode != 2 && claim.is_none() {
            return Err(DbError::Serialization("missing claim".into()));
        }
        let parent_first: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM project_parent_first_preparations WHERE request_id=?1)",
        )
        .bind(request_id)
        .fetch_one(&self.pool)
        .await?;
        if parent_first {
            return self
                .verify_parent_first_workspace(request_id, claim, mode)
                .await;
        }
        {
            let direct: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_projects WHERE request_id=?1 AND git_policy='direct')")
                .bind(request_id).fetch_one(&self.pool).await?;
            if direct {
                let supplied: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM project_supplied_preparations WHERE request_id=?1)").bind(request_id).fetch_one(&self.pool).await?;
                if supplied {
                    return self
                        .verify_supplied_for_lifecycle(request_id, claim, mode)
                        .await;
                }
                return self
                    .verify_unowned_for_lifecycle(request_id, claim, mode)
                    .await;
            }
        }
        let now = self.product_creation_fence_now();
        let facts: (String, String, String, String, String, String, String, String, String, String) = sqlx::query_as("SELECT p.destination, p.directory_identity, r.resource_identity, e.checkout_identity, x.resolved_path, x.directory_identity, e.registration_identity, e.common_identity, g.resolved_path, p.parent_identity FROM project_workspace_preparations p JOIN product_creation_jobs j ON j.request_id=p.request_id JOIN product_creation_project_root_starts s ON s.request_id=p.request_id AND s.ordinal=0 AND s.reservation_id=p.reservation_id JOIN product_creation_resource_reservations r ON r.id=s.reservation_id AND r.request_id=p.request_id AND r.status='present' JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id JOIN product_creation_project_roots g ON g.request_id=p.request_id AND g.ordinal=0 AND g.kind='git_checkout' JOIN product_creation_project_roots x ON x.request_id=p.request_id AND x.ordinal=1 AND x.kind='directory' WHERE (SELECT count(*) FROM product_creation_project_roots z WHERE z.request_id=p.request_id)=2 AND p.request_id=?1 AND p.directory_identity IS NOT NULL AND ((?6 IN (0,1) AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?5 AND ((?6=0 AND j.status='claimed' AND p.generation=?2 AND p.worker_id=?3 AND p.claim_token=?4) OR (?6=1 AND j.status='delivery_pending' AND EXISTS (SELECT 1 FROM valid_project_workspace_bindings b WHERE b.request_id=j.request_id)))) OR (?6=2 AND j.status='published' AND EXISTS (SELECT 1 FROM valid_project_workspace_bindings b JOIN conversations c ON c.work_scope_id=b.work_scope_id AND c.id=j.published_conversation_id AND c.archived=0 WHERE b.request_id=j.request_id)))")
            .bind(request_id).bind(claim.map(|c| c.generation)).bind(claim.map(|c| &c.worker_id)).bind(claim.map(|c| &c.token)).bind(now).bind(mode).fetch_one(&self.pool).await?;
        let destination = std::path::Path::new(&facts.0);
        let parent = destination
            .parent()
            .ok_or_else(|| DbError::Serialization("missing parent".into()))?;
        let stored_kind: String = sqlx::query_scalar(
            "SELECT parent_kind FROM project_workspace_preparations WHERE request_id=?1",
        )
        .bind(request_id)
        .fetch_one(&self.pool)
        .await?;
        let parent_kind = ParentKind::parse(&stored_kind)?;
        let captured_source: (String, String, String) = sqlx::query_as("SELECT checkout_identity, git_dir_identity, common_dir_identity FROM product_creation_project_roots WHERE request_id=?1 AND ordinal=0 AND kind='git_checkout'")
            .bind(request_id).fetch_one(&self.pool).await?;
        let source_identity = crate::project_root_observation::CheckoutIdentity {
            checkout: captured_source.0,
            git_dir: captured_source.1,
            common_dir: captured_source.2,
        };
        crate::project_root_observation::verify_checkout_identity(
            std::path::Path::new(&facts.8),
            &source_identity,
        )
        .map_err(DbError::Serialization)?;
        let parent_fd = open_authorized_parent(
            parent,
            &facts.8,
            &source_identity.checkout,
            &[
                std::path::PathBuf::from(&facts.2),
                std::path::PathBuf::from(&facts.4),
            ],
            parent_kind,
            self.external_composition_parent.as_ref(),
        )?;
        if fd_identity(&parent_fd)? != facts.9
            || fd_identity(&parent_fd)?
                != crate::project_root_observation::directory_identity(parent)
                    .map_err(DbError::Serialization)?
        {
            return Err(DbError::Serialization("workspace parent changed".into()));
        }
        if crate::project_root_observation::directory_identity(std::path::Path::new(&facts.0))
            .map_err(DbError::Serialization)?
            != facts.1
        {
            return Err(DbError::Serialization("composition changed".into()));
        }
        let rows: Vec<(i64, String, String, String)> = sqlx::query_as("SELECT ordinal, exposure, target_identity, link_identity FROM project_workspace_preparation_roots WHERE request_id=?1 ORDER BY ordinal").bind(request_id).fetch_all(&self.pool).await?;
        let checkout =
            crate::project_root_observation::checkout_identity(std::path::Path::new(&facts.2))
                .map_err(DbError::Serialization)?;
        let fingerprint =
            phoenix_core::git::observe_linked_worktree_fingerprint(std::path::Path::new(&facts.2))
                .ok_or_else(|| DbError::Serialization("missing registration".into()))?;
        if format!("{}:{}", checkout.git_dir, fingerprint) != facts.6
            || checkout.common_dir != facts.7
        {
            return Err(DbError::Serialization("checkout witness changed".into()));
        }
        let exact_checkout_oid: String = sqlx::query_scalar("SELECT exact_checkout_oid FROM product_creation_project_root_starts WHERE request_id=?1 AND ordinal=0").bind(request_id).fetch_one(&self.pool).await?;
        if mode != 2 {
            verify_checkout_head(std::path::Path::new(&facts.2), &exact_checkout_oid)?;
        }
        let targets = [&facts.2, &facts.4];
        let identities = [&facts.3, &facts.5];
        let names = ["0-managed", "1-shared"];
        if rows.len() != 2 {
            return Err(DbError::Serialization("incomplete workspace".into()));
        }
        for n in 0..2 {
            let (ordinal, exposure, target_id, link_id) = &rows[n];
            let path = std::path::Path::new(&facts.0).join(names[n]);
            let m = std::fs::symlink_metadata(&path)
                .map_err(|e| DbError::Serialization(e.to_string()))?;
            if *ordinal != i64::try_from(n).map_err(|e| DbError::Serialization(e.to_string()))?
                || exposure != names[n]
                || target_id != identities[n]
                || *link_id != format!("{}:{}", m.dev(), m.ino())
                || std::fs::read_link(path).map_err(|e| DbError::Serialization(e.to_string()))?
                    != std::path::Path::new(targets[n])
                || crate::project_root_observation::directory_identity(std::path::Path::new(
                    targets[n],
                ))
                .map_err(DbError::Serialization)?
                    != *identities[n]
            {
                return Err(DbError::Serialization("workspace mapping changed".into()));
            }
        }
        if mode != 2 {
            verify_checkout_head(std::path::Path::new(&facts.2), &exact_checkout_oid)?;
        }
        verify_workspace_paths(
            destination,
            &facts.9,
            &source_identity.checkout,
            &facts.8,
            parent_kind,
            self.external_composition_parent.as_ref(),
            &facts.1,
            &[
                std::path::PathBuf::from(&facts.2),
                std::path::PathBuf::from(&facts.4),
            ],
            &[facts.3.clone(), facts.5.clone()],
            &[rows[0].3.clone(), rows[1].3.clone()],
        )?;
        crate::project_root_observation::verify_checkout_identity(
            std::path::Path::new(&facts.8),
            &source_identity,
        )
        .map_err(DbError::Serialization)?;
        let checkout_after =
            crate::project_root_observation::checkout_identity(std::path::Path::new(&facts.2))
                .map_err(DbError::Serialization)?;
        let fingerprint_after =
            phoenix_core::git::observe_linked_worktree_fingerprint(std::path::Path::new(&facts.2))
                .ok_or_else(|| DbError::Serialization("missing registration".into()))?;
        if format!("{}:{}", checkout_after.git_dir, fingerprint_after) != facts.6
            || checkout_after.common_dir != facts.7
            || checkout_after.checkout != facts.3
        {
            return Err(DbError::Serialization("checkout witness changed".into()));
        }
        if mode == 2 {
            let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM valid_project_workspace_bindings b JOIN product_creation_jobs j ON j.request_id=b.request_id JOIN conversations c ON c.work_scope_id=b.work_scope_id AND c.id=j.published_conversation_id AND c.archived=0 WHERE j.request_id=?1 AND j.status='published' AND b.destination=?2)")
                .bind(request_id).bind(&facts.0).fetch_one(&self.pool).await?;
            if !valid {
                return Err(DbError::Serialization("published workspace changed".into()));
            }
        } else {
            let claim = claim.ok_or_else(|| DbError::Serialization("missing claim".into()))?;
            require_live_lease(async {
            Ok(sqlx::query_scalar("SELECT j.claim_lease_until_unix_micros FROM product_creation_jobs j JOIN project_workspace_preparations p ON p.request_id=j.request_id WHERE j.request_id=?1 AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND p.directory_identity=?5 AND p.destination=?6 AND EXISTS (SELECT 1 FROM product_creation_project_root_starts s WHERE s.request_id=j.request_id AND s.ordinal=0 AND s.exact_checkout_oid=?7) AND ((?8=0 AND j.status='claimed' AND p.generation=?2 AND p.worker_id=?3 AND p.claim_token=?4) OR (?8=1 AND j.status='delivery_pending' AND EXISTS (SELECT 1 FROM valid_project_workspace_bindings b WHERE b.request_id=j.request_id)))")
                .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
                .bind(&facts.1).bind(&facts.0).bind(&exact_checkout_oid).bind(mode).fetch_optional(&self.pool).await?)
        }, || self.product_creation_fence_now()).await?;
        }
        Ok(facts.0)
    }

    #[cfg(test)]
    pub(super) async fn test_admit_workspace_preparation(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        destination: &str,
    ) -> DbResult<bool> {
        self.admit_project_workspace_preparation(
            request_id,
            claim,
            destination,
            "test-parent",
            ParentKind::Managed,
        )
        .await
    }

    /// Admit one composition attempt. An existing row is never adopted or retried.
    async fn admit_project_workspace_preparation(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        destination: &str,
        parent_identity: &str,
        parent_kind: ParentKind,
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now = self.product_creation_fence_now();
        let result = sqlx::query("INSERT INTO project_workspace_preparations (request_id, reservation_id, destination, generation, worker_id, claim_token, parent_identity, parent_kind)
            SELECT j.request_id, s.reservation_id, ?5, ?2, ?3, ?4, ?7, ?8
            FROM product_creation_jobs j
            JOIN product_creation_projects p ON p.request_id = j.request_id AND p.git_policy = 'managed'
            JOIN product_creation_project_root_starts s ON s.request_id = j.request_id AND s.ordinal = 0
            JOIN product_creation_resource_reservations r ON r.id = s.reservation_id AND r.request_id = j.request_id AND r.status = 'present'
            JOIN product_creation_project_physical_evidence e ON e.reservation_id = r.id
            WHERE j.request_id = ?1 AND j.status = 'claimed' AND j.claim_generation = ?2 AND j.claim_worker_id = ?3 AND j.claim_token = ?4
              AND j.claim_lease_until_unix_micros > ?6 AND j.published_product_id IS NULL AND j.published_conversation_id IS NULL
              AND (SELECT count(*) FROM product_creation_project_roots x WHERE x.request_id = j.request_id) = 2
              AND EXISTS (SELECT 1 FROM product_creation_project_roots x WHERE x.request_id = j.request_id AND x.ordinal = 0 AND x.kind = 'git_checkout')
              AND EXISTS (SELECT 1 FROM product_creation_project_roots x WHERE x.request_id = j.request_id AND x.ordinal = 1 AND x.kind = 'directory')
              AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = j.request_id)
              AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = j.request_id OR u.destination = ?5)
            ON CONFLICT DO NOTHING")
            .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(destination).bind(now).bind(parent_identity).bind(parent_kind.as_str())
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Settle only the original live owner; incomplete attempts remain reserved.
    async fn finish_project_workspace_preparation(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        verified: VerifiedWorkspace,
    ) -> DbResult<bool> {
        let directory_identity = &verified.directory_identity;
        let roots = [
            (
                "0-managed",
                verified.identities[0].as_str(),
                verified.links[0].as_str(),
            ),
            (
                "1-shared",
                verified.identities[1].as_str(),
                verified.links[1].as_str(),
            ),
        ];
        verify_checkout_head(&verified.targets[0], &verified.exact_checkout_oid)?;
        verify_workspace_paths(
            std::path::Path::new(&verified.destination),
            &verified.parent_identity,
            &verified.source_identity.checkout,
            &verified.source,
            verified.parent_kind,
            self.external_composition_parent.as_ref(),
            &verified.directory_identity,
            &verified.targets,
            &verified.identities,
            &verified.links,
        )?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let matches: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM project_workspace_preparations p JOIN product_creation_project_root_starts s ON s.request_id=p.request_id AND s.ordinal=0 AND s.reservation_id=p.reservation_id JOIN product_creation_resource_reservations r ON r.id=s.reservation_id AND r.request_id=p.request_id AND r.status='present' JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id JOIN product_creation_project_roots x ON x.request_id=p.request_id AND x.ordinal=1 AND x.kind='directory' JOIN product_creation_project_roots g ON g.request_id=p.request_id AND g.ordinal=0 AND g.kind='git_checkout' WHERE p.request_id=?1 AND p.destination=?2 AND r.resource_identity=?3 AND e.checkout_identity=?4 AND x.resolved_path=?5 AND x.directory_identity=?6 AND e.registration_identity=?7 AND e.common_identity=?8 AND g.resolved_path=?9 AND g.checkout_identity=?10 AND g.git_dir_identity=?11 AND g.common_dir_identity=?12 AND p.parent_identity=?13 AND s.exact_checkout_oid=?14 AND p.parent_kind=?15 AND (SELECT count(*) FROM product_creation_project_roots z WHERE z.request_id=p.request_id)=2)")
            .bind(request_id).bind(&verified.destination).bind(verified.targets[0].to_str())
            .bind(roots[0].1).bind(verified.targets[1].to_str()).bind(roots[1].1)
            .bind(&verified.registration).bind(&verified.common).bind(&verified.source)
            .bind(&verified.source_identity.checkout).bind(&verified.source_identity.git_dir).bind(&verified.source_identity.common_dir).bind(&verified.parent_identity).bind(&verified.exact_checkout_oid).bind(verified.parent_kind.as_str()).fetch_one(&mut *tx).await?;
        if !matches {
            tx.rollback().await?;
            return Ok(false);
        }
        let now = self.product_creation_fence_now();
        let changed = sqlx::query("UPDATE project_workspace_preparations SET directory_identity = ?5
             WHERE request_id = ?1 AND generation = ?2 AND worker_id = ?3 AND claim_token = ?4 AND directory_identity IS NULL
             AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id = ?1 AND j.status = 'claimed'
                AND j.claim_generation = ?2 AND j.claim_worker_id = ?3 AND j.claim_token = ?4 AND j.claim_lease_until_unix_micros > ?6)")
            .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(directory_identity).bind(now)
            .execute(&mut *tx).await?.rows_affected();
        if changed != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        for (ordinal, (exposure, target_identity, link_identity)) in roots.into_iter().enumerate() {
            sqlx::query("INSERT INTO project_workspace_preparation_roots (request_id, ordinal, exposure, target_identity, link_identity) VALUES (?1, ?2, ?3, ?4, ?5)")
                .bind(request_id).bind(i64::try_from(ordinal).expect("two roots")).bind(exposure).bind(target_identity).bind(link_identity).execute(&mut *tx).await?;
        }
        let live: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM product_creation_jobs WHERE request_id=?1 AND status='claimed' AND claim_generation=?2 AND claim_worker_id=?3 AND claim_token=?4 AND claim_lease_until_unix_micros>?5)")
            .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
            .bind(self.product_creation_fence_now()).fetch_one(&mut *tx).await?;
        if !live {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn detached_head_requires_strict_symbolic_ref_exit_codes() {
        assert!(is_detached_at_pin(Some(1), true, b"abc\n", Some(1), "abc"));
        for status in [None, Some(0), Some(2), Some(128)] {
            assert!(!is_detached_at_pin(status, true, b"abc\n", Some(1), "abc"));
            assert!(!is_detached_at_pin(Some(1), true, b"abc\n", status, "abc"));
        }
        assert!(!is_detached_at_pin(
            Some(1),
            false,
            b"abc\n",
            Some(1),
            "abc"
        ));
        assert!(!is_detached_at_pin(
            Some(1),
            true,
            b"other\n",
            Some(1),
            "abc"
        ));
    }

    #[tokio::test]
    async fn read_lease_is_checked_after_delayed_query() {
        use std::sync::atomic::{AtomicI64, Ordering};
        let clock = AtomicI64::new(10);
        let query = async {
            clock.store(20, Ordering::SeqCst);
            Ok(Some(20))
        };
        let result = require_live_lease(query, || clock.load(Ordering::SeqCst)).await;
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("preparation claim lost"));
        assert!(
            require_live_lease(async { Ok(Some(21)) }, || clock.load(Ordering::SeqCst))
                .await
                .is_ok()
        );
        assert!(
            require_live_lease(async { Ok(None) }, || clock.load(Ordering::SeqCst))
                .await
                .is_err()
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn external_parent_admission_and_revalidation_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        let authority = ExternalCompositionParent::observe(&parent).unwrap();
        let sentinel = parent.join("sentinel");
        std::fs::write(&sentinel, b"untouched").unwrap();
        let error = authority
            .open_with_relationship(&[], |_, _| Ok(None))
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("physical separation unavailable"));
        let error = open_authorized_parent_with_relationship(
            &parent,
            parent.to_str().unwrap(),
            "unused",
            &[],
            ParentKind::External,
            Some(&authority),
            |_, _| Ok(None),
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("physical separation unavailable"));
        assert_eq!(std::fs::read(sentinel).unwrap(), b"untouched");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn external_parent_rejects_mount_alias_for_each_root() {
        use std::fmt::Write;
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let parent = root.join("parent");
        let source = root.join("source");
        let first = root.join("first");
        let second = root.join("second");
        for path in [&parent, &source, &first, &second] {
            std::fs::create_dir(path).unwrap();
        }
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        let authority = ExternalCompositionParent::observe(&parent).unwrap();
        let roots = [&source, &first, &second];
        let mountinfo = |alias: Option<usize>| {
            let mut data = format!(
                "1 0 8:1 / / rw - ext4 x rw\n2 1 8:2 / {} rw - ext4 x rw\n",
                parent.display()
            );
            for (i, path) in roots.iter().enumerate() {
                let (device, mount_root) = if alias == Some(i) {
                    (2, "/sub")
                } else {
                    (i + 3, "/")
                };
                writeln!(
                    data,
                    "{} 1 8:{device} {mount_root} {} rw - ext4 x rw",
                    i + 3,
                    path.display()
                )
                .unwrap();
            }
            data
        };
        let check = |data: &str| {
            open_authorized_parent_with_relationship(
                &parent,
                source.to_str().unwrap(),
                "unused",
                &[first.clone(), second.clone()],
                ParentKind::External,
                Some(&authority),
                |a, b| {
                    crate::project_root_observation::physical_relationship_with_mountinfo(
                        a,
                        b,
                        data.as_bytes(),
                    )
                },
            )
        };
        assert!(check(&mountinfo(None)).is_ok());
        for i in 0..3 {
            assert!(
                check(&mountinfo(Some(i))).is_err(),
                "overlap with root {i} must be refused"
            );
        }
        assert!(check("invalid mount record\n").is_err());
        for rejected in roots {
            let seen = std::cell::RefCell::new(Vec::new());
            let result = open_authorized_parent_with_relationship(
                &parent,
                source.to_str().unwrap(),
                "unused",
                &[first.clone(), second.clone()],
                ParentKind::External,
                Some(&authority),
                |actual_parent, actual_root| {
                    assert_eq!(actual_parent, parent);
                    seen.borrow_mut().push(actual_root.to_path_buf());
                    if actual_root == rejected {
                        Ok(Some("synthetic overlap"))
                    } else {
                        Ok(None)
                    }
                },
            );
            assert!(result.is_err(), "each supplied root must be checked");
            assert!(seen.borrow().iter().any(|path| path == rejected));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn external_parent_rejects_overlap_and_replacement() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let parent = root.join("parent");
        let target = root.join("target");
        std::fs::create_dir(&parent).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir(&target).unwrap();
        let authority = ExternalCompositionParent::observe(&parent).unwrap();
        assert!(authority.open(std::slice::from_ref(&target)).is_ok());
        assert!(authority.open(std::slice::from_ref(&root)).is_err());
        assert!(authority.open(std::slice::from_ref(&parent)).is_err());
        assert!(authority.open(&[parent.join("nested")]).is_err());
        let saved = root.join("saved-parent");
        std::fs::rename(&parent, &saved).unwrap();
        std::fs::create_dir(&parent).unwrap();
        std::fs::write(parent.join("sentinel"), b"untouched").unwrap();
        assert!(authority.open(&[target]).is_err());
        assert!(std::fs::read(parent.join("sentinel")).unwrap() == b"untouched");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn external_composition_is_created_and_revalidated_outside_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let source = root.join("source");
        let shared = root.join("shared");
        let checkout = root.join("managed");
        let parent = root.join("compositions");
        for dir in [&source, &shared, &parent] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        let run = |args: &[&str]| {
            let output = phoenix_core::git::test_command(&[])
                .args(args)
                .current_dir(&source)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        run(&["init", "-q"]);
        run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "initial",
        ]);
        let oid = run(&["rev-parse", "HEAD"]);
        run(&[
            "worktree",
            "add",
            "--detach",
            checkout.to_str().unwrap(),
            &oid,
        ]);
        let source_identity = crate::project_root_observation::checkout_identity(&source).unwrap();
        let checkout_identity =
            crate::project_root_observation::checkout_identity(&checkout).unwrap();
        let fingerprint =
            phoenix_core::git::observe_linked_worktree_fingerprint(&checkout).unwrap();
        let authority = ExternalCompositionParent::observe(&parent).unwrap();
        let destination = parent.join("workspace");
        let targets = [checkout, shared.clone()];
        let identities = [
            checkout_identity.checkout.clone(),
            crate::project_root_observation::directory_identity(&shared).unwrap(),
        ];
        let verified = compose_workspace(
            &destination,
            &targets,
            identities,
            &authority.identity,
            format!("{}:{}", checkout_identity.git_dir, fingerprint),
            checkout_identity.common_dir,
            source.to_str().unwrap().to_owned(),
            source_identity,
            oid,
            ParentKind::External,
            Some(&authority),
        )
        .ok()
        .unwrap();
        verify_workspace_paths(
            &destination,
            &verified.parent_identity,
            &verified.source_identity.checkout,
            &verified.source,
            verified.parent_kind,
            Some(&authority),
            &verified.directory_identity,
            &verified.targets,
            &verified.identities,
            &verified.links,
        )
        .unwrap();
        let missing_authority = verify_workspace_paths(
            &destination,
            &verified.parent_identity,
            &verified.source_identity.checkout,
            &verified.source,
            verified.parent_kind,
            None,
            &verified.directory_identity,
            &verified.targets,
            &verified.identities,
            &verified.links,
        );
        assert!(missing_authority.is_err());
        assert!(!source.join(".phoenix").exists());
        assert!(!shared.join(".phoenix").exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn external_occupied_destination_is_not_adopted() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let parent = root.join("parent");
        let source = root.join("source");
        let target = root.join("target");
        std::fs::create_dir(&parent).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&target).unwrap();
        let authority = ExternalCompositionParent::observe(&parent).unwrap();
        let destination = parent.join("workspace");
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(destination.join("sentinel"), b"intact").unwrap();
        let error = compose_workspace(
            &destination,
            &[source.clone(), target],
            [String::new(), String::new()],
            &authority.identity,
            String::new(),
            String::new(),
            source.to_str().unwrap().to_owned(),
            crate::project_root_observation::CheckoutIdentity {
                checkout: crate::project_root_observation::directory_identity(&source).unwrap(),
                git_dir: String::new(),
                common_dir: String::new(),
            },
            String::new(),
            ParentKind::External,
            Some(&authority),
        )
        .err()
        .unwrap();
        assert!(error
            .to_string()
            .contains("exclusive workspace mkdir failed"));
        assert_eq!(
            std::fs::read(destination.join("sentinel")).unwrap(),
            b"intact"
        );
    }

    #[test]
    fn substituted_parent_does_not_touch_outside_sentinel() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let private = root.join(".phoenix");
        std::fs::create_dir(&private).unwrap();
        let parent = private.join("compositions");
        let outside = root.join("outside");
        std::fs::create_dir(&parent).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(outside.join("sentinel"), b"intact").unwrap();
        let expected = crate::project_root_observation::directory_identity(&parent).unwrap();
        let source_identity = crate::project_root_observation::directory_identity(&root).unwrap();
        assert_eq!(
            fd_identity(&open_private_parent(&parent, &source_identity).unwrap()).unwrap(),
            expected
        );
        std::fs::rename(&parent, private.join("old-parent")).unwrap();
        symlink(&outside, &parent).unwrap();
        let targets = [outside.clone(), outside.clone()];
        assert!(compose_workspace(
            &parent.join("workspace"),
            &targets,
            ["a".into(), "b".into()],
            &expected,
            String::new(),
            String::new(),
            root.to_str().unwrap().to_owned(),
            crate::project_root_observation::CheckoutIdentity {
                checkout: crate::project_root_observation::directory_identity(&root).unwrap(),
                git_dir: String::new(),
                common_dir: String::new()
            },
            String::new(),
            ParentKind::Managed,
            None,
        )
        .is_err());
        assert_eq!(std::fs::read(outside.join("sentinel")).unwrap(), b"intact");
        assert!(!outside.join("workspace").exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn extended_acl_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(tmp.path()).unwrap();
        assert!(require_private_directory(&path).is_ok());
        let status = std::process::Command::new("chmod")
            .args(["+a", "everyone allow add_file"])
            .arg(tmp.path())
            .status()
            .unwrap();
        assert!(status.success());
        assert!(require_private_directory(&path)
            .unwrap_err()
            .to_string()
            .contains("extended ACL"));
    }

    #[test]
    fn occupied_destination_is_never_adopted() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let private = root.join(".phoenix");
        std::fs::create_dir(&private).unwrap();
        let parent = private.join("compositions");
        std::fs::create_dir(&parent).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        let destination = parent.join("workspace");
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(destination.join("sentinel"), b"intact").unwrap();
        let expected = crate::project_root_observation::directory_identity(&parent).unwrap();
        let targets = [parent.clone(), parent.clone()];
        let err = compose_workspace(
            &destination,
            &targets,
            ["a".into(), "b".into()],
            &expected,
            String::new(),
            String::new(),
            root.to_str().unwrap().to_owned(),
            crate::project_root_observation::CheckoutIdentity {
                checkout: crate::project_root_observation::directory_identity(&root).unwrap(),
                git_dir: String::new(),
                common_dir: String::new(),
            },
            String::new(),
            ParentKind::Managed,
            None,
        )
        .err()
        .unwrap();
        assert!(err.to_string().contains("exclusive workspace mkdir failed"));
        assert_eq!(
            std::fs::read(destination.join("sentinel")).unwrap(),
            b"intact"
        );
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod direct_qualification;

mod unowned;

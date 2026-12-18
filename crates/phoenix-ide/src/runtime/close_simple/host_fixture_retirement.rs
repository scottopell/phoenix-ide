//! One fresh effect in a private offline fixture. Not a crash-recovery protocol.
//! The caller owns the `TempDir`, fences admission and all cooperative mutations
//! there (including repository mutations via the plan), and supplies its owned
//! process inventory. The fixture has no bind mounts or independently writable
//! aliases. POSIX check + unlink is not hostile same-UID containment.

use super::{
    FreshManagedRetirementWitness, HostWriterProbe, OwnedProcesses, ValidatedManagedPlan,
    WriterProbe,
};
use crate::runtime::{close_simple, exclusive_rename};
use nix::{
    errno::Errno,
    fcntl::{openat, AtFlags, OFlag},
    sys::stat::{fstat, fstatat, FileStat, Mode, SFlag},
    unistd::{unlinkat, UnlinkatFlags},
};
use phoenix_db::{project_root_capture::DirectoryIdentity, ManagedRootRetirementReceipt};
use std::{
    ffi::{CStr, CString, OsStr, OsString},
    fs::File,
    io::{self, Read},
    os::{
        fd::{AsRawFd, IntoRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

fn require(ok: bool, message: &'static str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

pub(super) fn directory(parent: &File, leaf: &OsStr) -> io::Result<File> {
    Ok(openat(
        parent,
        leaf,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::empty(),
    )?
    .into())
}

pub(super) fn identity(dir: &File) -> io::Result<DirectoryIdentity> {
    let meta = dir.metadata()?;
    require(meta.is_dir(), "not a directory")?;
    let birth = meta
        .created()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(DirectoryIdentity {
        device: meta.dev().to_string(),
        file: meta.ino().to_string(),
        birth: format!("{}:{:09}", birth.as_secs(), birth.subsec_nanos()),
    })
}

fn same(a: FileStat, b: FileStat) -> io::Result<()> {
    require(
        (a.st_dev, a.st_ino, a.st_mode & libc::S_IFMT)
            == (b.st_dev, b.st_ino, b.st_mode & libc::S_IFMT),
        "named entry changed",
    )
}

fn named(parent: &File, leaf: &OsStr) -> nix::Result<FileStat> {
    fstatat(parent, leaf, AtFlags::AT_SYMLINK_NOFOLLOW)
}

fn absent(parent: &File, leaf: &OsStr) -> io::Result<()> {
    match named(parent, leaf) {
        Err(Errno::ENOENT) => Ok(()),
        Err(e) => Err(e.into()),
        Ok(_) => Err(io::Error::other("name occupied")),
    }
}

// Start only from the canonical disposable root. Walk every descendant component
// without following links, including those in the common Git directory path.
struct Fixture {
    path: PathBuf,
    dir: File,
}
impl Fixture {
    fn bind(temp: &Path) -> io::Result<Self> {
        let path = temp.canonicalize()?;
        let dir = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&path)?;
        Ok(Self { path, dir })
    }
    fn open(&self, path: &Path) -> io::Result<File> {
        // Path-based Git inspections must still refer to this fixture, not to
        // a replacement at the TempDir name.
        let current = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&self.path)?;
        same(fstat(&self.dir)?, fstat(current)?)?;
        let tail = path.strip_prefix(&self.path).map_err(io::Error::other)?;
        let mut fd = self.dir.try_clone()?;
        let device = fstat(&fd)?.st_dev;
        for part in tail.components() {
            let Component::Normal(name) = part else {
                return Err(io::Error::other("not a fixture descendant"));
            };
            fd = directory(&fd, name)?;
            require(fstat(&fd)?.st_dev == device, "fixture crosses devices")?;
        }
        Ok(fd)
    }
}

struct Slot<'a> {
    path: &'a Path,
    parent: File,
    leaf: &'a OsStr,
}
impl<'a> Slot<'a> {
    fn bind(fixture: &Fixture, path: &'a Path) -> io::Result<Self> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("missing parent"))?;
        let leaf = path
            .file_name()
            .ok_or_else(|| io::Error::other("missing leaf"))?;
        Ok(Self {
            path: parent,
            parent: fixture.open(parent)?,
            leaf,
        })
    }
    fn check_parent(&self, fixture: &Fixture) -> io::Result<()> {
        same(fstat(&self.parent)?, fstat(fixture.open(self.path)?)?)
    }
    fn open(&self, leaf: &OsStr, expected: &DirectoryIdentity) -> io::Result<File> {
        let dir = directory(&self.parent, leaf)?;
        require(identity(&dir)? == *expected, "directory witness mismatch")?;
        require(
            fstat(&dir)?.st_dev == fstat(&self.parent)?.st_dev,
            "root crosses devices",
        )?;
        same(fstat(&dir)?, named(&self.parent, leaf)?)?;
        Ok(dir)
    }
}

fn exact_file(dir: &File, name: &str, expected: &[u8]) -> io::Result<File> {
    let before = named(dir, OsStr::new(name))?;
    require(
        before.st_mode & libc::S_IFMT == libc::S_IFREG && before.st_dev == fstat(dir)?.st_dev,
        "not an ordinary witness file on this device",
    )?;
    let mut file = File::from(openat(
        dir,
        name,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
        Mode::empty(),
    )?);
    same(before, fstat(&file)?)?;
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(expected.len() as u64 + 1)
        .read_to_end(&mut bytes)?;
    require(bytes == expected, "registration contents changed")?;
    Ok(file)
}

fn check_admin(dir: &File, w: &FreshManagedRetirementWitness) -> io::Result<()> {
    exact_file(dir, "gitdir", format!("{}\n", w.backlink).as_bytes())?;
    exact_file(
        dir,
        "phoenix-product-creation-owner",
        w.root.token.as_bytes(),
    )?;
    exact_file(dir, "HEAD", format!("{}\n", w.root.oid).as_bytes())?;
    exact_file(dir, "commondir", b"../..\n")?;
    Ok(())
}

struct Stream(*mut libc::DIR);
impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: unique successful fdopendir, not previously closed.
        unsafe {
            libc::closedir(self.0);
        }
    }
}
fn children(dir: &File) -> io::Result<Vec<OsString>> {
    // Fresh open, not dup: don't share a stream position with the bound dir.
    let fd = directory(dir, OsStr::new("."))?;
    // SAFETY: on success fdopendir takes ownership; closedir is its only close.
    let ptr = unsafe { libc::fdopendir(fd.as_raw_fd()) };
    if ptr.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _ = fd.into_raw_fd();
    let stream = Stream(ptr);
    let mut names = Vec::new();
    loop {
        Errno::clear();
        // SAFETY: live stream, never concurrently accessed.
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() {
            return if Errno::last_raw() == 0 {
                Ok(names)
            } else {
                Err(io::Error::last_os_error())
            };
        }
        // SAFETY: the dirent name is NUL terminated; copy before next readdir.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if !matches!(name, b"." | b"..") {
            names.push(OsStr::from_bytes(name).to_owned());
        }
    }
}

fn remove_tree(parent: &File, leaf: &OsStr, dir: &File, depth: usize) -> io::Result<()> {
    require(depth <= 48, "fixture tree too deep")?;
    let root = fstat(dir)?;
    same(root, named(parent, leaf)?)?;
    for child in children(dir)? {
        let child = child.as_os_str();
        let entry = named(dir, child)?;
        require(entry.st_dev == root.st_dev, "nested device")?;
        match SFlag::from_bits_truncate(entry.st_mode & libc::S_IFMT) {
            SFlag::S_IFDIR => {
                let fd = directory(dir, child)?;
                same(entry, fstat(&fd)?)?;
                remove_tree(dir, child, &fd, depth + 1)?;
            }
            SFlag::S_IFREG | SFlag::S_IFLNK => {
                same(entry, named(dir, child)?)?;
                unlinkat(dir, child, UnlinkatFlags::NoRemoveDir)?;
            }
            _ => return Err(io::Error::other("unsupported fixture tree entry")),
        }
    }
    same(root, named(parent, leaf)?)?;
    unlinkat(parent, leaf, UnlinkatFlags::RemoveDir)?;
    Ok(())
}

fn listing(
    repository: &Path,
    original: &Path,
    guard: &Path,
    expected: usize,
    moved: bool,
) -> io::Result<()> {
    let list =
        crate::git_ops::run_git_for_test(repository, &["worktree", "list", "--porcelain", "-z"])
            .map_err(io::Error::other)?;
    // This narrow fixture permits no missing/stale or aliased worktree
    // registrations, even for a sibling. Never count a lossy path match.
    require(!list.contains('\u{fffd}'), "non-UTF8 registration listing")?;
    for record in list.split("\0\0").filter(|record| !record.is_empty()) {
        let mut fields = record.split('\0');
        let path = fields
            .next()
            .and_then(|field| field.strip_prefix("worktree "))
            .ok_or_else(|| io::Error::other("invalid worktree registration record"))?;
        let prunable = fields.any(|field| field == "prunable" || field.starts_with("prunable "));
        require(
            !prunable || (moved && Path::new(path) == original),
            "unexpected prunable worktree registration",
        )?;
    }
    let mut roots = std::collections::BTreeSet::new();
    for path in list.split('\0').filter_map(|s| s.strip_prefix("worktree ")) {
        let path = Path::new(path);
        if moved && path == original {
            require(!original.exists(), "original checkout reappeared")?;
            require(
                guard.canonicalize()?.as_os_str() == guard.as_os_str(),
                "ambiguous moved checkout path",
            )?;
        } else {
            require(
                path != guard && path.canonicalize()?.as_os_str() == path.as_os_str(),
                "ambiguous registration path",
            )?;
        }
        require(roots.insert(path), "duplicate worktree registration")?;
    }
    require(
        roots.contains(repository) && usize::from(roots.contains(original)) == expected,
        "unexpected Git registration inventory",
    )
}

#[derive(Debug)]
pub(super) struct RetirementFailure {
    pub error: io::Error,
    /// True only after the first checkout mutation has been attempted.
    pub effect_possible: bool,
}

/// The returned inventory tuple is minted *after* both removals, while the
/// same plan still owns the mutation guard. Does not authorize DB finalization.
#[allow(clippy::too_many_lines)]
pub(super) fn retire_fresh(
    plan: &ValidatedManagedPlan,
    temp: &Path,
    processes: &dyn OwnedProcesses,
) -> Result<ManagedRootRetirementReceipt, RetirementFailure> {
    let mut effect_possible = false;
    let result = retire_fresh_inner(plan, temp, processes, &mut effect_possible, false);
    result.map_err(|error| RetirementFailure {
        error,
        effect_possible,
    })
}

pub(super) fn interrupt_after_checked_rename(
    plan: &ValidatedManagedPlan,
    temp: &Path,
    processes: &dyn OwnedProcesses,
) -> Result<ManagedRootRetirementReceipt, RetirementFailure> {
    let mut effect_possible = false;
    retire_fresh_inner(plan, temp, processes, &mut effect_possible, true).map_err(|error| {
        RetirementFailure {
            error,
            effect_possible,
        }
    })
}

#[allow(clippy::too_many_lines)]
fn retire_fresh_inner(
    plan: &ValidatedManagedPlan,
    temp: &Path,
    processes: &dyn OwnedProcesses,
    effect_possible: &mut bool,
    interrupt: bool,
) -> io::Result<ManagedRootRetirementReceipt> {
    let fixture = Fixture::bind(temp)?;
    let [w]: [_; 1] = plan
        .fresh_retirement_witnesses()
        .map_err(|e| io::Error::other(format!("{e:?}")))?
        .try_into()
        .map_err(|_| io::Error::other("fixture requires exactly one fresh root"))?;
    let original = Path::new(&w.root.destination);
    let repo = Path::new(&w.root.repository);
    let repository = fixture.open(repo)?;
    let common = close_simple::inspect::common_dir(repo).map_err(io::Error::other)?;
    let admin_parent = common.join("worktrees");
    require(
        w.admin.parent() == Some(&admin_parent)
            && !w.admin.starts_with(original)
            && !original.starts_with(&common)
            && !repo.starts_with(original),
        "unexpected admin/checkout layout",
    )?;
    let checkout = Slot::bind(&fixture, original)?;
    let admin = Slot::bind(&fixture, &w.admin)?;
    let guard = w
        .guard
        .file_name()
        .ok_or_else(|| io::Error::other("invalid guard"))?;
    require(
        w.guard.parent() == Some(checkout.path),
        "guard not a sibling",
    )?;
    let target = close_simple::WorktreeTarget {
        scope: w.scope.to_string(),
        original: original.into(),
        retirement: w.guard.clone(),
        admin_dir: Some(w.admin.clone()),
    };
    require(
        close_simple::inspect_targets(std::slice::from_ref(&target)).is_empty(),
        "checkout inspection blocked",
    )?;
    processes.stop_all().map_err(io::Error::other)?;
    require(
        processes.running().is_empty() && HostWriterProbe.positive_writers(original).is_empty(),
        "fixture is not quiescent",
    )?;
    let fresh = plan
        .fresh_retirement_witnesses()
        .map_err(|e| io::Error::other(format!("{e:?}")))?;
    require(
        fresh.as_slice() == std::slice::from_ref(&w),
        "host witness changed",
    )?;
    listing(repo, original, &w.guard, 1, false)?;
    checkout.check_parent(&fixture)?;
    admin.check_parent(&fixture)?;
    let root = checkout.open(checkout.leaf, &w.root.identity)?;
    let registration = admin.open(admin.leaf, &w.admin_identity)?;
    let gitdir_line = format!("gitdir: {}\n", w.admin.display());
    let gitfile = exact_file(&root, ".git", gitdir_line.as_bytes())?;
    check_admin(&registration, &w)?;
    absent(&checkout.parent, guard)?;
    let from = CString::new(checkout.leaf.as_bytes())?;
    let to = CString::new(guard.as_bytes())?;
    let parent_fd = checkout.parent.as_raw_fd();
    same(fstat(&root)?, named(&checkout.parent, checkout.leaf)?)?;
    // SAFETY: retained parent, single live sibling names. No clobber fallback.
    *effect_possible = true;
    if unsafe {
        exclusive_rename::renameat_exclusive(parent_fd, from.as_ptr(), parent_fd, to.as_ptr())
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    same(fstat(&root)?, named(&checkout.parent, guard)?)?;
    absent(&checkout.parent, checkout.leaf)?;
    if interrupt {
        return Err(io::Error::other(
            "injected interruption after checked rename",
        ));
    }
    drop(root);
    finish_moved(
        &fixture,
        &checkout,
        &admin,
        &repository,
        &w,
        &target,
        &gitfile,
        &registration,
        processes,
        effect_possible,
    )
}

/// Continue only a completely reobserved moved pair in the private fixture.
pub(super) fn continue_moved(
    plan: &ValidatedManagedPlan,
    temp: &Path,
    processes: &dyn OwnedProcesses,
) -> Result<ManagedRootRetirementReceipt, RetirementFailure> {
    let mut effect_possible = false;
    continue_moved_inner(plan, temp, processes, &mut effect_possible).map_err(|error| {
        RetirementFailure {
            error,
            effect_possible,
        }
    })
}

fn continue_moved_inner(
    plan: &ValidatedManagedPlan,
    temp: &Path,
    processes: &dyn OwnedProcesses,
    effect_possible: &mut bool,
) -> io::Result<ManagedRootRetirementReceipt> {
    let fixture = Fixture::bind(temp)?;
    processes.stop_all().map_err(io::Error::other)?;
    require(processes.running().is_empty(), "owned processes resumed")?;
    plan.validate_moved_state()
        .map_err(|e| io::Error::other(format!("{e:?}")))?;
    let [(target, _, _)]: [_; 1] = plan
        .locked_targets()
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| io::Error::other("fixture requires exactly one moved root"))?;
    let original = Path::new(&target.witness.destination);
    let repo = Path::new(&target.witness.repository);
    let repository = fixture.open(repo)?;
    let worktree = super::worktree_target(target.scope.as_str(), original)
        .map_err(|e| io::Error::other(format!("{e:?}")))?;
    let admin_path = worktree
        .admin_dir
        .clone()
        .ok_or_else(|| io::Error::other("missing admin"))?;
    let registration_witness = target
        .witness
        .registration
        .as_ref()
        .ok_or_else(|| io::Error::other("missing registration witness"))?;
    let w = FreshManagedRetirementWitness {
        scope: target.scope.clone(),
        ordinal: target.ordinal,
        root: target.witness.clone(),
        guard: worktree.retirement.clone(),
        admin: admin_path,
        admin_identity: registration_witness.identity().clone(),
        backlink: original
            .join(".git")
            .to_str()
            .ok_or_else(|| io::Error::other("non-UTF8 backlink"))?
            .to_owned(),
    };
    let common = close_simple::inspect::common_dir(repo).map_err(io::Error::other)?;
    require(
        w.admin.parent() == Some(common.join("worktrees").as_path())
            && !w.admin.starts_with(original)
            && !original.starts_with(&common)
            && !repo.starts_with(original),
        "unexpected admin/checkout layout",
    )?;
    let checkout = Slot::bind(&fixture, original)?;
    let admin = Slot::bind(&fixture, &w.admin)?;
    let guard = w
        .guard
        .file_name()
        .ok_or_else(|| io::Error::other("invalid guard"))?;
    require(
        w.guard.parent() == Some(checkout.path),
        "guard not a sibling",
    )?;
    checkout.check_parent(&fixture)?;
    admin.check_parent(&fixture)?;
    absent(&checkout.parent, checkout.leaf)?;
    let moved = checkout.open(guard, &w.root.identity)?;
    let registration = admin.open(admin.leaf, &w.admin_identity)?;
    let gitfile = exact_file(
        &moved,
        ".git",
        format!("gitdir: {}\n", w.admin.display()).as_bytes(),
    )?;
    check_admin(&registration, &w)?;
    drop(moved);
    finish_moved(
        &fixture,
        &checkout,
        &admin,
        &repository,
        &w,
        &worktree,
        &gitfile,
        &registration,
        processes,
        effect_possible,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_moved(
    fixture: &Fixture,
    checkout: &Slot<'_>,
    admin: &Slot<'_>,
    repository: &File,
    w: &FreshManagedRetirementWitness,
    target: &close_simple::WorktreeTarget,
    gitfile: &File,
    registration: &File,
    processes: &dyn OwnedProcesses,
    effect_possible: &mut bool,
) -> io::Result<ManagedRootRetirementReceipt> {
    let original = Path::new(&w.root.destination);
    let repo = Path::new(&w.root.repository);
    let guard = w
        .guard
        .file_name()
        .ok_or_else(|| io::Error::other("invalid guard"))?;
    let gitdir_line = format!("gitdir: {}\n", w.admin.display());
    // Ordinary writer detection counts even read-only directory FDs. Don't
    // exempt our PID or suppress a positive result: keep the parent, read-only
    // gitfile and registration pinned; rebind the moved dir after the probe.
    require(
        close_simple::recheck_moved(&[target], &HostWriterProbe).is_empty(),
        "moved checkout inspection blocked",
    )?;
    require(processes.running().is_empty(), "owned processes resumed")?;
    checkout.check_parent(fixture)?;
    let moved = checkout.open(guard, &w.root.identity)?;
    same(
        fstat(gitfile)?,
        fstat(exact_file(&moved, ".git", gitdir_line.as_bytes())?)?,
    )?;
    admin.check_parent(fixture)?;
    same(fstat(registration)?, named(&admin.parent, admin.leaf)?)?;
    check_admin(registration, w)?;
    absent(&checkout.parent, checkout.leaf)?;
    same(fstat(repository)?, fstat(fixture.open(repo)?)?)?;
    listing(repo, original, &w.guard, 1, true)?;
    *effect_possible = true;
    remove_tree(&checkout.parent, guard, &moved, 0)?;
    let checkout_gone = || -> io::Result<()> {
        checkout.check_parent(fixture)?;
        absent(&checkout.parent, checkout.leaf)?;
        absent(&checkout.parent, guard)
    };
    checkout_gone()?;
    admin.check_parent(fixture)?;
    same(fstat(registration)?, named(&admin.parent, admin.leaf)?)?;
    check_admin(registration, w)?;
    remove_tree(&admin.parent, admin.leaf, registration, 0)?;
    admin.check_parent(fixture)?;
    absent(&admin.parent, admin.leaf)?;
    checkout_gone()?;
    same(fstat(repository)?, fstat(fixture.open(repo)?)?)?;
    listing(repo, original, &w.guard, 0, false)?;
    Ok(ManagedRootRetirementReceipt {
        scope: w.scope.clone(),
        ordinal: w.ordinal,
        witness: w.root.clone(),
    })
}

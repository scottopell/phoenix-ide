use super::{enabled, AppState, OwnerAuthenticated};
use axum::{
    extract::{ConnectInfo, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    Json,
};
use phoenix_db::ProjectBrowserRoot;
use serde::{Deserialize, Serialize};
use std::{
    ffi::{CStr, CString},
    fs::{File, Metadata},
    io::{self, Read},
    net::SocketAddr,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::Path as FsPath,
};

const LIMIT: u64 = 128 * 1024;
const MAX_ENTRIES: usize = 500;
const MAX_SCANNED_ENTRIES: usize = 2_048;
const MAX_ROOTS: usize = 3;
const DENIED: StatusCode = StatusCode::NOT_FOUND;

#[derive(Deserialize)]
pub(super) struct Selection {
    root: Option<i64>,
    path: Option<String>,
    #[serde(default)]
    text: bool,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Contents {
    Roots { roots: Vec<RootLabel> },
    Directory { entries: Vec<Entry> },
    Text { text: String },
}

#[derive(Serialize)]
pub(super) struct RootLabel {
    ordinal: i64,
    label: String,
}

#[derive(Serialize)]
pub(super) struct Entry {
    name: String,
    directory: bool,
}

async fn authority(state: &AppState, id: &str) -> Result<String, StatusCode> {
    enabled()?;
    if state.runtime.local_authority_is_closed() {
        return Err(DENIED);
    }
    let request = state
        .runtime
        .managed_member_request(id)
        .await
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?;
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM conversations c
         JOIN product_conversations pc ON pc.id=c.product_conversation_id
         JOIN product_creation_jobs j ON j.published_product_id=pc.id AND j.published_conversation_id=c.id
         JOIN work_scopes scope ON scope.id=c.work_scope_id
             AND scope.project_mapping_request_id=j.request_id AND scope.lifecycle='active'
         JOIN product_creation_projects p ON p.request_id=j.request_id
         JOIN named_projects n ON n.id=p.project_id
         WHERE c.id=?1 AND j.request_id=?2 AND j.status='published' AND c.runtime_role='user'
         AND c.parent_conversation_id IS NULL AND c.continued_in_conv_id IS NULL AND NOT c.archived
         AND pc.kind='ordinary' AND pc.ordinary_lifecycle='open' AND NOT n.archived)",
    ).bind(id).bind(&request).fetch_one(state.db.pool()).await.map_err(|_| DENIED)?;
    if !live || state.runtime.local_authority_is_closed() {
        return Err(DENIED);
    }
    Ok(request)
}

async fn member_roots(
    state: &AppState,
    request: &str,
) -> Result<Vec<ProjectBrowserRoot>, StatusCode> {
    let roots = state
        .db
        .published_project_browser_roots(request)
        .await
        .map_err(|_| DENIED)?;
    if roots.is_empty() || roots.len() > MAX_ROOTS {
        return Err(DENIED);
    }
    let env = &state.runtime_env;
    let db_file = env.db_path();
    let mut protected = vec![
        env.phoenix_home(),
        env.data_dir().to_owned(),
        db_file.clone(),
        env.attachments_dir(),
        env.codex_home().to_owned(),
        env.tmp_root().to_owned(),
        env.prod_log_path(),
        env.chromium_cache_dir(),
    ];
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = db_file.as_os_str().to_owned();
        sidecar.push(suffix);
        protected.push(sidecar.into());
    }
    protected.push(env.user_config_path().map_err(|_| DENIED)?);
    protected.extend(
        crate::logging::browser_protected_log_paths(crate::logging::process_log_config())
            .map_err(|_| DENIED)?,
    );
    let custody: Option<String> = sqlx::query_scalar(
        "SELECT custody_destination FROM project_supplied_preparations WHERE request_id=?1",
    )
    .bind(request)
    .fetch_optional(state.db.pool())
    .await
    .map_err(|_| DENIED)?
    .flatten();
    protected.extend(custody.map(std::path::PathBuf::from));
    let checked = tokio::task::spawn_blocking(move || {
        for checkout in roots.iter().filter(|root| root.git_checkout) {
            let metadata =
                phoenix_db::project_root_observation::checkout_metadata_paths(&checkout.path)
                    .map_err(|_| DENIED)?;
            if metadata.iter().any(|path| {
                roots
                    .iter()
                    .any(|root| metadata_overlaps_root(&root.path, path))
            }) {
                return Err(DENIED);
            }
        }
        for path in protected {
            reject_protected_overlap(&roots, &path)?;
        }
        Ok(roots)
    })
    .await
    .map_err(|_| DENIED)??;
    Ok(checked)
}

pub(super) async fn browse(
    _owner: OwnerAuthenticated,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(selection): Query<Selection>,
) -> Result<([(header::HeaderName, &'static str); 2], Json<Contents>), StatusCode> {
    if headers.keys().any(|name| {
        let name = name.as_str();
        name == "forwarded" || name == "x-real-ip" || name.starts_with("x-forwarded-")
    }) || !crate::api::local_reveal::client_is_local(peer.ip(), &headers)
    {
        return Err(DENIED);
    }
    let request = authority(&state, &id).await?;
    let roots = member_roots(&state, &request).await?;
    let response = |contents| {
        (
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            Json(contents),
        )
    };
    let Some(ordinal) = selection.root else {
        if selection.path.is_some() || selection.text {
            return Err(StatusCode::BAD_REQUEST);
        }
        let roots = tokio::task::spawn_blocking(move || {
            for root in &roots {
                pin(root).map_err(|_| DENIED)?;
            }
            Ok::<_, StatusCode>(roots)
        })
        .await
        .map_err(|_| DENIED)??;
        if member_roots(&state, &request).await? != roots
            || authority(&state, &id).await? != request
        {
            return Err(DENIED);
        }
        return Ok(response(Contents::Roots {
            roots: roots
                .into_iter()
                .map(|root| RootLabel {
                    ordinal: root.ordinal,
                    label: root.label,
                })
                .collect(),
        }));
    };
    let root = roots
        .into_iter()
        .find(|root| root.ordinal == ordinal)
        .ok_or(DENIED)?;
    let relative = selection.path.unwrap_or_default();
    let (root, result) = tokio::task::spawn_blocking(move || {
        let result = contents(&root, &relative, selection.text, |_| {});
        (root, result)
    })
    .await
    .map_err(|_| DENIED)?;
    if authority(&state, &id).await? != request {
        return Err(DENIED);
    }
    let current = member_roots(&state, &request).await?;
    if !current.contains(&root) || authority(&state, &id).await? != request {
        return Err(DENIED);
    }
    result.map(response)
}

fn reject_protected_overlap(roots: &[ProjectBrowserRoot], path: &FsPath) -> Result<(), StatusCode> {
    let canonical = match std::fs::canonicalize(path) {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == io::ErrorKind::NotFound => path.to_owned(),
        Err(_) => return Err(DENIED),
    };
    if roots.iter().any(|root| {
        [path, canonical.as_path()]
            .iter()
            .any(|p| p.starts_with(&root.path) || root.path.starts_with(p))
    }) {
        return Err(DENIED);
    }
    Ok(())
}

fn metadata_overlaps_root(root: &FsPath, metadata: &FsPath) -> bool {
    if root.starts_with(metadata) {
        return true;
    }
    metadata.strip_prefix(root).is_ok_and(|relative| {
        // Hidden components are already excluded from both listing and lookup.
        relative
            .components()
            .all(|part| !part.as_os_str().as_encoded_bytes().starts_with(b"."))
    })
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && !name.chars().any(char::is_control)
}

fn valid_relative(path: &str) -> bool {
    path.len() <= 2048 && path.split('/').all(valid_name)
}

fn denied() -> io::Error {
    io::Error::from(io::ErrorKind::PermissionDenied)
}

fn opened(fd: libc::c_int) -> io::Result<File> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful open returns a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(target_os = "linux")]
fn constrained(root: &File, path: &CStr, directory: bool, within_root: bool) -> io::Result<File> {
    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }
    let how = OpenHow {
        flags: u64::try_from(
            libc::O_PATH | libc::O_CLOEXEC | if directory { libc::O_DIRECTORY } else { 0 },
        )
        .map_err(|_| denied())?,
        mode: 0,
        resolve: 0x08 | 0x04 | u64::from(within_root), // BENEATH | NO_SYMLINKS | NO_XDEV
    };
    // SAFETY: the C string and Linux open_how struct live through the syscall.
    let result = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            path.as_ptr(),
            &raw const how,
            size_of::<OpenHow>(),
        )
    };
    opened(libc::c_int::try_from(result).map_err(|_| denied())?)
}

#[cfg(target_os = "macos")]
fn constrained(root: &File, path: &CStr, directory: bool, _within_root: bool) -> io::Result<File> {
    // Darwin O_RESOLVE_BENEATH | O_NOFOLLOW_ANY. Old kernels must fail the pin probe.
    const O_RESOLVE_BENEATH: libc::c_int = 0x1000;
    let flags = libc::O_NOFOLLOW_ANY
        | O_RESOLVE_BENEATH
        | libc::O_RDONLY
        | libc::O_NONBLOCK
        | libc::O_CLOEXEC
        | libc::O_NOCTTY
        | if directory { libc::O_DIRECTORY } else { 0 };
    // SAFETY: the C string and borrowed descriptor live through openat.
    opened(unsafe { libc::openat(root.as_raw_fd(), path.as_ptr(), flags) })
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn pin(root: &ProjectBrowserRoot) -> io::Result<File> {
    let slash = File::open("/")?;
    let path = root
        .path
        .strip_prefix(FsPath::new("/"))
        .map_err(|_| denied())?;
    if path.as_os_str().is_empty() {
        return Err(denied());
    }
    let path = CString::new(path.as_os_str().as_bytes())?;
    let fd = constrained(&slash, &path, true, false)?;
    let m = fd.metadata()?;
    if !m.is_dir() || format!("{}:{}", m.dev(), m.ino()) != root.identity {
        return Err(denied());
    }
    #[cfg(target_os = "macos")]
    {
        // Successful lookup of dot is necessary but not sufficient; prove that the
        // kernel also rejects a parent escape instead of ignoring the constraint.
        const ENOTCAPABLE: libc::c_int = 107;
        let dot = constrained(&fd, c".", true, true)?;
        if !same(&m, &dot.metadata()?)
            || !matches!(constrained(&fd, c"..", true, true), Err(e) if e.raw_os_error() == Some(ENOTCAPABLE))
        {
            return Err(denied());
        }
    }
    Ok(fd)
}

#[cfg(target_os = "linux")]
fn readable(fd: &File) -> io::Result<File> {
    let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
    let read = File::open(path)?;
    if !same(&fd.metadata()?, &read.metadata()?) {
        return Err(denied());
    }
    Ok(read)
}

#[cfg(target_os = "macos")]
fn readable(fd: &File) -> io::Result<File> {
    fd.try_clone()
}

enum ReadPoint {
    BeforeLookup,
    BeforeRecheck,
    #[cfg(target_os = "macos")]
    AfterTextStat,
}

fn contents(
    root: &ProjectBrowserRoot,
    relative: &str,
    text: bool,
    mut observe: impl FnMut(ReadPoint),
) -> Result<Contents, StatusCode> {
    if (!relative.is_empty() && !valid_relative(relative)) || (text && relative.is_empty()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let fd = pin(root).map_err(|_| DENIED)?;
    let path =
        CString::new(if relative.is_empty() { "." } else { relative }).map_err(|_| DENIED)?;
    let parent = fd.metadata().map_err(|_| DENIED)?;
    observe(ReadPoint::BeforeLookup);
    #[cfg(target_os = "macos")]
    let expected = if text {
        Some(inspect_darwin_file(&fd, &path, &parent)?)
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    if text {
        observe(ReadPoint::AfterTextStat);
    }
    let object = constrained(&fd, &path, !text, true).map_err(|_| DENIED)?;
    let meta = object.metadata().map_err(|_| DENIED)?;
    #[cfg(target_os = "macos")]
    if expected.is_some_and(|inode| inode != meta.ino() || !safe_file(&meta)) {
        return Err(DENIED);
    }
    if parent.dev() != meta.dev() {
        return Err(DENIED);
    }
    let result = if text {
        if !safe_file(&meta) || meta.len() > LIMIT {
            return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let read = readable(&object).map_err(|_| DENIED)?;
        let mut bytes = Vec::new();
        read.take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| DENIED)?;
        if bytes.len() as u64 > LIMIT || !safe_file(&object.metadata().map_err(|_| DENIED)?) {
            return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let text = String::from_utf8(bytes).map_err(|_| StatusCode::UNSUPPORTED_MEDIA_TYPE)?;
        if text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        Contents::Text { text }
    } else {
        Contents::Directory {
            entries: entries(&object, &meta)?,
        }
    };
    observe(ReadPoint::BeforeRecheck);
    #[cfg(target_os = "macos")]
    if text {
        // A confined stat rechecks the current name without a second readable open.
        if inspect_darwin_file(&fd, &path, &parent)? != meta.ino()
            || !safe_file(&object.metadata().map_err(|_| DENIED)?)
        {
            return Err(DENIED);
        }
        pin(root).map_err(|_| DENIED)?;
        return Ok(result);
    }
    let again = constrained(&fd, &path, !text, true).map_err(|_| DENIED)?;
    let again = again.metadata().map_err(|_| DENIED)?;
    if !same(&meta, &again) || text && !safe_file(&again) {
        return Err(DENIED);
    }
    pin(root).map_err(|_| DENIED)?;
    Ok(result)
}

#[cfg(target_os = "macos")]
fn inspect_darwin_file(fd: &File, path: &CStr, parent: &Metadata) -> Result<u64, StatusCode> {
    const AT_RESOLVE_BENEATH: libc::c_int = 0x2000;
    const AT_SYMLINK_NOFOLLOW_ANY: libc::c_int = 0x0800;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstatat initializes the result on success. Darwin AT_RESOLVE_BENEATH |
    // AT_SYMLINK_NOFOLLOW_ANY; the subsequent open independently confines lookup.
    if unsafe {
        libc::fstatat(
            fd.as_raw_fd(),
            path.as_ptr(),
            stat.as_mut_ptr(),
            AT_RESOLVE_BENEATH | AT_SYMLINK_NOFOLLOW_ANY,
        )
    } != 0
    {
        return Err(DENIED);
    }
    let stat = unsafe { stat.assume_init() };
    if u64::try_from(stat.st_dev).ok() != Some(parent.dev()) {
        return Err(DENIED);
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFREG || stat.st_nlink != 1 {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    Ok(stat.st_ino)
}

fn safe_file(meta: &Metadata) -> bool {
    meta.is_file() && meta.nlink() == 1
}

struct Directory(*mut libc::DIR);
impl Drop for Directory {
    fn drop(&mut self) {
        // SAFETY: this guard exclusively owns the directory stream.
        unsafe { libc::closedir(self.0) };
    }
}

fn entries(fd: &File, meta: &Metadata) -> Result<Vec<Entry>, StatusCode> {
    use std::os::fd::IntoRawFd;
    let read = readable(fd).map_err(|_| DENIED)?;
    let raw = read.into_raw_fd();
    // SAFETY: fdopendir takes ownership only on success.
    let dir = unsafe { libc::fdopendir(raw) };
    if dir.is_null() {
        drop(opened(raw));
        return Err(DENIED);
    }
    let dir = Directory(dir);
    let mut result = Vec::new();
    for scanned in 0..=MAX_SCANNED_ENTRIES {
        #[cfg(target_os = "linux")]
        let errno = unsafe { libc::__errno_location() };
        #[cfg(target_os = "macos")]
        let errno = unsafe { libc::__error() };
        // SAFETY: errno belongs to this thread; the entry lives until the next readdir.
        let entry = unsafe {
            *errno = 0;
            libc::readdir(dir.0)
        };
        if entry.is_null() {
            if unsafe { *errno } != 0 {
                return Err(DENIED);
            }
            result.sort_by(|a: &Entry, b: &Entry| {
                b.directory
                    .cmp(&a.directory)
                    .then_with(|| a.name.cmp(&b.name))
            });
            return Ok(result);
        }
        if scanned == MAX_SCANNED_ENTRIES {
            break;
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let Ok(label) = name.to_str() else {
            continue;
        };
        if !valid_name(label) {
            continue;
        }
        // Inspect only metadata without invoking the entry's file operations.
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe {
            libc::fstatat(
                fd.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            continue;
        }
        let stat = unsafe { stat.assume_init() };
        #[cfg(target_os = "linux")]
        let device = Some(stat.st_dev);
        #[cfg(target_os = "macos")]
        let device = u64::try_from(stat.st_dev).ok();
        if device != Some(meta.dev()) {
            continue;
        }
        let kind = stat.st_mode & libc::S_IFMT;
        if kind == libc::S_IFDIR || kind == libc::S_IFREG && stat.st_nlink == 1 {
            if result.len() == MAX_ENTRIES {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            result.push(Entry {
                name: label.to_owned(),
                directory: kind == libc::S_IFDIR,
            });
        }
    }
    Err(StatusCode::PAYLOAD_TOO_LARGE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn fixture() -> (tempfile::TempDir, ProjectBrowserRoot, std::path::PathBuf) {
        let disk = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(disk.path()).unwrap();
        let path = base.join("checkout");
        let outside = base.join("outside");
        fs::create_dir_all(path.join("nested")).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(path.join("nested/readme"), "allowed text").unwrap();
        fs::write(outside.join("readme"), "private sentinel").unwrap();
        let stat = fs::metadata(&path).unwrap();
        let identity = format!("{}:{}", stat.dev(), stat.ino());
        (
            disk,
            ProjectBrowserRoot {
                ordinal: 0,
                label: "Fixture".into(),
                path,
                identity,
                git_checkout: false,
            },
            outside,
        )
    }

    #[test]
    fn project_browser_refuses_roots_overlapping_either_effective_log() {
        let (_temp, root, outside) = fixture();
        for fatal_inside in [false, true] {
            let inside_log = root.path.join("logs/missing.log");
            let outside_log = outside.join("logs/missing.log");
            let (file, fatal_file) = if fatal_inside {
                (outside_log, inside_log)
            } else {
                (inside_log, outside_log)
            };
            let config = crate::logging::LogConfig {
                stdout: false,
                file: Some(file),
                fatal_file: Some(fatal_file),
            };
            let paths = crate::logging::browser_protected_log_paths(&config).unwrap();
            assert_eq!(paths.len(), 2);
            for (index, path) in paths.iter().enumerate() {
                assert_eq!(
                    reject_protected_overlap(std::slice::from_ref(&root), path),
                    if index == usize::from(fatal_inside) {
                        Err(DENIED)
                    } else {
                        Ok(())
                    }
                );
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn project_browser_denies_nonregular_swap_after_stat_and_before_recheck() {
        for swap_after_stat in [true, false] {
            let (_temp, root, outside) = fixture();
            let path = root.path.join("swap.txt");
            std::fs::write(&path, "never return this").unwrap();
            let result = contents(&root, "swap.txt", true, |point| {
                if (swap_after_stat && matches!(point, ReadPoint::AfterTextStat))
                    || (!swap_after_stat && matches!(point, ReadPoint::BeforeRecheck))
                {
                    std::fs::rename(&path, outside.join("original.txt")).unwrap();
                    let fifo = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
                    // SAFETY: fixture path is a live C string and its parent is disposable.
                    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
                }
            });
            assert!(result.is_err());
        }
    }

    #[test]
    fn project_browser_excludes_nonhidden_administrative_directories() {
        let root = FsPath::new("/work/checkout");
        for path in ["/work", "/work/checkout", "/work/checkout/admin/git"] {
            assert!(metadata_overlaps_root(root, FsPath::new(path)));
        }
        for path in [
            "/external/git",
            "/work/checkout/.git",
            "/work/checkout/nested/.git",
        ] {
            assert!(!metadata_overlaps_root(root, FsPath::new(path)));
        }
    }

    #[test]
    fn project_browser_confined_text_and_entries() {
        let (_disk, root, outside) = fixture();
        symlink(&outside, root.path.join("escape")).unwrap();
        symlink("nested", root.path.join("alias")).unwrap();
        fs::hard_link(outside.join("readme"), root.path.join("hardlink")).unwrap();
        fs::write(root.path.join(".git"), "private metadata").unwrap();
        fs::write(root.path.join("binary"), [0, 255]).unwrap();
        let fifo = CString::new(root.path.join("pipe").as_os_str().as_bytes()).unwrap();
        // SAFETY: the test passes a live C string under its disposable directory.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        fs::write(
            root.path.join("large"),
            vec![b'a'; usize::try_from(LIMIT + 1).unwrap()],
        )
        .unwrap();
        assert!(
            matches!(contents(&root, "nested/readme", true, |_| {}), Ok(Contents::Text { text }) if text == "allowed text")
        );
        assert!(
            matches!(contents(&root, "", false, |_| {}), Ok(Contents::Directory { entries }) if entries.iter().map(|e| e.name.as_str()).eq(["nested", "binary", "large"]))
        );
        for path in ["escape/readme", "alias/readme"] {
            assert!(matches!(contents(&root, path, true, |_| {}), Err(DENIED)));
        }
        for path in ["hardlink", "binary", "large", "pipe"] {
            assert!(matches!(
                contents(&root, path, true, |_| {}),
                Err(StatusCode::UNSUPPORTED_MEDIA_TYPE)
            ));
        }
        for path in [
            ".git",
            "../outside/readme",
            "/etc/passwd",
            "nested//readme",
            "nested/./readme",
        ] {
            assert!(matches!(
                contents(&root, path, true, |_| {}),
                Err(StatusCode::BAD_REQUEST)
            ));
        }
    }

    #[test]
    fn project_browser_counts_visible_entries_and_bounds_filtered_scan() {
        let (_disk, root, _) = fixture();
        let folder = root.path.join("limit");
        fs::create_dir(&folder).unwrap();
        for i in 0..MAX_ENTRIES {
            fs::write(folder.join(format!("file-{i}")), "").unwrap();
        }
        symlink("file-0", folder.join("filtered")).unwrap();
        assert!(matches!(
            contents(&root, "limit", false, |_| {}),
            Ok(Contents::Directory { entries }) if entries.len() == MAX_ENTRIES
        ));
        fs::write(folder.join("overflow"), "").unwrap();
        assert!(matches!(
            contents(&root, "limit", false, |_| {}),
            Err(StatusCode::PAYLOAD_TOO_LARGE)
        ));

        let filtered = root.path.join("scan-limit");
        fs::create_dir(&filtered).unwrap();
        for i in 0..MAX_SCANNED_ENTRIES - 2 {
            symlink("missing", filtered.join(format!("filtered-{i}"))).unwrap();
        }
        assert!(matches!(
            contents(&root, "scan-limit", false, |_| {}),
            Ok(Contents::Directory { entries }) if entries.is_empty()
        ));
        symlink("missing", filtered.join("overflow")).unwrap();
        assert!(matches!(
            contents(&root, "scan-limit", false, |_| {}),
            Err(StatusCode::PAYLOAD_TOO_LARGE)
        ));
    }

    #[test]
    fn project_browser_withholds_directory_after_relocation() {
        let (_disk, root, outside) = fixture();
        assert!(matches!(
            contents(&root, "nested", false, |point| {
                if matches!(point, ReadPoint::BeforeRecheck) {
                    fs::rename(root.path.join("nested"), outside.join("displaced")).unwrap();
                    fs::create_dir(root.path.join("nested")).unwrap();
                }
            }),
            Err(DENIED)
        ));
    }

    #[test]
    fn project_browser_rejects_substitution_before_lookup_and_before_return() {
        let (_disk, root, outside) = fixture();
        assert!(matches!(
            contents(&root, "nested/readme", true, |point| {
                if matches!(point, ReadPoint::BeforeLookup) {
                    fs::rename(root.path.join("nested"), root.path.join("moved")).unwrap();
                    symlink(&outside, root.path.join("nested")).unwrap();
                }
            }),
            Err(DENIED)
        ));
        let (_disk, root, outside) = fixture();
        assert!(matches!(
            contents(&root, "nested/readme", true, |point| {
                if matches!(point, ReadPoint::BeforeRecheck) {
                    fs::rename(&root.path, outside.join("displaced")).unwrap();
                    fs::create_dir(&root.path).unwrap();
                }
            }),
            Err(DENIED)
        ));
    }
}

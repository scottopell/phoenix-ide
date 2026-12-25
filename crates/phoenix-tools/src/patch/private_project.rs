use super::{bounded_diff, PatchInput, PatchPlanner, ToolOutput};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::Mutex;

fn open_at(dir: &File, name: &CString, flags: i32, mode: u32) -> io::Result<File> {
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC,
            mode,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

#[cfg(target_os = "linux")]
fn has_extended_metadata(file: &File) -> io::Result<bool> {
    let n = unsafe { libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n != 0)
    }
}
#[cfg(target_os = "macos")]
fn has_extended_metadata(file: &File) -> io::Result<bool> {
    let n = unsafe { libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0, 0) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n != 0)
    }
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn has_extended_metadata(_file: &File) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "private patch unsupported",
    ))
}

struct Temp<'a> {
    dir: &'a File,
    name: CString,
    committed: bool,
}
impl Drop for Temp<'_> {
    fn drop(&mut self) {
        if !self.committed {
            unsafe {
                libc::unlinkat(self.dir.as_raw_fd(), self.name.as_ptr(), 0);
            }
        }
    }
}

pub(super) fn run(
    root: &Path,
    identity: &str,
    permitted_path: &str,
    input: &PatchInput,
    planner: &Mutex<PatchPlanner>,
) -> ToolOutput {
    match apply(root, identity, permitted_path, input, planner) {
        Ok(diff) => {
            let diff_block = format!("<diff>\n{}</diff>", bounded_diff(&diff));
            let text = phoenix_core::domain::db_schema::PreviewedText::from_parts(
                "<patches_applied>all</patches_applied>\n",
                &diff_block,
                "",
                phoenix_core::domain::db_schema::ClearablePreviewKind::UnifiedDiff,
            )
            .expect("the diff block is never empty");
            ToolOutput::success_with_preview(text)
                .with_display(serde_json::json!({"path": input.path, "diff": diff}))
        }
        Err(error) => ToolOutput::error(format!("Private Project patch rejected: {error}")),
    }
}

use super::Operation;

#[allow(clippy::too_many_lines)]
fn apply(
    root: &Path,
    identity: &str,
    permitted_path: &str,
    input: &PatchInput,
    planner: &Mutex<PatchPlanner>,
) -> Result<String, String> {
    if input
        .patches
        .iter()
        .any(|patch| patch.operation == Operation::Overwrite)
    {
        return Err("whole-file replacement is unavailable for private Project patches".into());
    }
    if input
        .patches
        .iter()
        .any(|p| p.to_clipboard.is_some() || p.from_clipboard.is_some())
    {
        return Err("clipboard operations are unavailable for private Project patches".into());
    }
    let parts: Vec<_> = input.path.split('/').collect();
    if input.path != permitted_path
        || parts.len() < 2
        || parts
            .iter()
            .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return Err("only existing managed files with safe relative paths are allowed".into());
    }
    let mut dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(root)
        .map_err(|e| e.to_string())?;
    let meta = dir.metadata().map_err(|e| e.to_string())?;
    if format!("{}:{}", meta.dev(), meta.ino()) != identity {
        return Err("managed checkout identity changed".into());
    }
    for component in &parts[1..parts.len() - 1] {
        let name = CString::new(component.as_bytes()).map_err(|e| e.to_string())?;
        dir = open_at(
            &dir,
            &name,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            0,
        )
        .map_err(|e| e.to_string())?;
    }
    let name = CString::new(parts[parts.len() - 1].as_bytes()).map_err(|e| e.to_string())?;
    let mut source = open_at(
        &dir,
        &name,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        0,
    )
    .map_err(|e| e.to_string())?;
    let before = source.metadata().map_err(|e| e.to_string())?;
    if !before.is_file()
        || before.nlink() != 1
        || before.len() > 2 * 1024 * 1024
        || before.uid() != unsafe { libc::geteuid() }
        || before.gid() != unsafe { libc::getegid() }
        || has_extended_metadata(&source).map_err(|e| e.to_string())?
    {
        return Err("file type, ownership, size, links or metadata are unsupported".into());
    }
    let mut content = String::new();
    std::io::Read::by_ref(&mut source)
        .take(2 * 1024 * 1024 + 1)
        .read_to_string(&mut content)
        .map_err(|e| e.to_string())?;
    if content.len() > 2 * 1024 * 1024 {
        return Err("file is too large".into());
    }
    let mut planner = planner.lock().map_err(|e| e.to_string())?;
    let snapshot = planner.clipboard_snapshot();
    let plan = planner
        .plan(Path::new(&input.path), Some(&content), &input.patches)
        .map_err(|e| e.to_string())?;
    let result = (|| -> Result<(), String> {
        let temp_name = CString::new(format!(".phoenix-private-{}", uuid::Uuid::new_v4()))
            .map_err(|e| e.to_string())?;
        let mut file = open_at(
            &dir,
            &temp_name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
            0o600,
        )
        .map_err(|e| e.to_string())?;
        let mut temp = Temp {
            dir: &dir,
            name: temp_name,
            committed: false,
        };
        file.write_all(plan.resulting_content.as_bytes())
            .map_err(|e| e.to_string())?;
        file.set_permissions(std::fs::Permissions::from_mode(before.mode() & 0o777))
            .map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        let current = open_at(
            &dir,
            &name,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            0,
        )
        .map_err(|e| e.to_string())?
        .metadata()
        .map_err(|e| e.to_string())?;
        if (
            before.dev(),
            before.ino(),
            before.len(),
            before.mtime(),
            before.mtime_nsec(),
        ) != (
            current.dev(),
            current.ino(),
            current.len(),
            current.mtime(),
            current.mtime_nsec(),
        ) {
            return Err("file changed while patch was planned".into());
        }
        if unsafe {
            libc::renameat(
                dir.as_raw_fd(),
                temp.name.as_ptr(),
                dir.as_raw_fd(),
                name.as_ptr(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error().to_string());
        }
        temp.committed = true;
        if let Err(e) = dir.sync_all() {
            tracing::warn!(error = %e, "private patch directory synchronization failed after commit");
        }
        Ok(())
    })();
    if let Err(error) = result {
        planner.restore_clipboards(snapshot);
        return Err(error);
    }
    Ok(plan.diff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, MetadataExt};

    fn apply(
        root: &Path,
        identity: &str,
        input: &PatchInput,
        planner: &Mutex<PatchPlanner>,
    ) -> Result<String, String> {
        super::apply(root, identity, "0-managed/keep", input, planner)
    }

    fn input(path: &str) -> PatchInput {
        serde_json::from_value(serde_json::json!({
            "path": path,
            "patches": [{"operation":"replace", "oldText":"before", "newText":"after"}]
        }))
        .unwrap()
    }

    #[test]
    fn second_checkout_authority_rejects_same_named_first_checkout() {
        let fixture = tempfile::tempdir().unwrap();
        let first = fixture.path().join("0-managed");
        let second = fixture.path().join("1-managed");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::fs::write(first.join("keep"), "before").unwrap();
        std::fs::write(second.join("keep"), "before").unwrap();
        let meta = std::fs::metadata(&second).unwrap();
        let identity = format!("{}:{}", meta.dev(), meta.ino());
        let planner = Mutex::new(PatchPlanner::new());
        assert!(super::apply(
            &second,
            &identity,
            "1-managed/keep",
            &input("0-managed/keep"),
            &planner
        )
        .is_err());
        assert_eq!(
            std::fs::read_to_string(first.join("keep")).unwrap(),
            "before"
        );
        assert_eq!(
            std::fs::read_to_string(second.join("keep")).unwrap(),
            "before"
        );
        super::apply(
            &second,
            &identity,
            "1-managed/keep",
            &input("1-managed/keep"),
            &planner,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(first.join("keep")).unwrap(),
            "before"
        );
        assert_eq!(
            std::fs::read_to_string(second.join("keep")).unwrap(),
            "after"
        );
    }

    #[test]
    fn private_patch_rejects_links_at_allowed_target() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("managed");
        std::fs::create_dir(&root).unwrap();
        let outside = fixture.path().join("outside");
        std::fs::write(&outside, "before").unwrap();
        let target = root.join("keep");
        let meta = std::fs::metadata(&root).unwrap();
        let identity = format!("{}:{}", meta.dev(), meta.ino());
        let planner = Mutex::new(PatchPlanner::new());

        symlink(&outside, &target).unwrap();
        assert!(apply(&root, &identity, &input("0-managed/keep"), &planner).is_err());
        assert!(std::fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "before");

        std::fs::remove_file(&target).unwrap();
        std::fs::hard_link(&outside, &target).unwrap();
        assert!(apply(&root, &identity, &input("0-managed/keep"), &planner).is_err());
        assert_eq!(
            std::fs::metadata(&target).unwrap().ino(),
            std::fs::metadata(&outside).unwrap().ino()
        );
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "before");
    }

    #[test]
    fn private_patch_refuses_escape_and_changes_only_existing_managed_file() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("managed");
        std::fs::create_dir(&root).unwrap();
        let managed = root.join("keep");
        let outside = fixture.path().join("outside");
        std::fs::write(&managed, "before").unwrap();
        std::fs::write(&outside, "before").unwrap();
        std::fs::write(root.join(".git"), "gitdir: protected").unwrap();
        symlink(&outside, root.join("link")).unwrap();
        symlink(fixture.path(), root.join("dirlink")).unwrap();
        std::fs::hard_link(&outside, root.join("hardlink")).unwrap();
        let meta = std::fs::metadata(&root).unwrap();
        let identity = format!("{}:{}", meta.dev(), meta.ino());
        let planner = Mutex::new(PatchPlanner::new());
        let absolute = outside.to_str().unwrap().to_string();
        for path in [
            absolute.as_str(),
            "../outside",
            "0-managed/../outside",
            "1-shared/outside",
            "0-managed/.git/config",
            "0-managed/.GIT",
            "0-managed/link",
            "0-managed/dirlink/outside",
            "0-managed/hardlink",
            "0-managed/missing",
            "0-managed/./file",
        ] {
            assert!(
                apply(&root, &identity, &input(path), &planner).is_err(),
                "{path}"
            );
            assert_eq!(std::fs::read_to_string(&managed).unwrap(), "before");
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "before");
            assert_eq!(
                std::fs::read_to_string(root.join(".git")).unwrap(),
                "gitdir: protected"
            );
        }
        for path in ["0-managed/subdir/file", "0-managed/subdir/../file"] {
            assert!(
                apply(&root, &identity, &input(path), &planner).is_err(),
                "{path}"
            );
        }
        let replacement: PatchInput = serde_json::from_value(serde_json::json!({
            "path": "0-managed/keep",
            "patches": [{"operation":"overwrite", "newText":"replacement"}]
        }))
        .unwrap();
        assert!(apply(&root, &identity, &replacement, &planner).is_err());
        assert_eq!(std::fs::read_to_string(&managed).unwrap(), "before");
        assert!(apply(&root, "wrong-identity", &input("0-managed/keep"), &planner).is_err());
        apply(&root, &identity, &input("0-managed/keep"), &planner).unwrap();
        assert_eq!(std::fs::read_to_string(&managed).unwrap(), "after");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "before");
    }
}

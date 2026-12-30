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

pub(super) fn local_apfs(fd: &OwnedFd) -> DbResult<()> {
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
            identity: self.identities[3].clone(),
            home: None,
            fixture: Some(Arc::clone(self)),
            qualification_anchor: None,
        }
    }
}

#[cfg(all(target_os = "macos", feature = "test-support"))]
#[derive(Clone, Debug)]
pub struct MacProjectFixture(Arc<Custody>);

#[cfg(all(target_os = "macos", feature = "test-support"))]
impl MacProjectFixture {
    pub fn create() -> DbResult<Self> {
        Ok(Self(Custody::create()?))
    }
    pub fn checkout(&self) -> &Path {
        &self.0.paths[0]
    }
    pub fn shared(&self) -> &Path {
        &self.0.paths[1]
    }
    pub fn parent(&self) -> &Path {
        &self.0.paths[2]
    }
    pub fn common(&self) -> &Path {
        &self.0.common
    }
    pub fn attach(&self, db: &mut crate::Database) {
        db.external_composition_parent = Some(self.0.authority());
    }
}

#[cfg(test)]
fn qualification_existing_roots_reject_invalid_authority() {
    use std::os::unix::fs::symlink;
    let temporary = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(temporary.path()).unwrap();
    let anchor = base.join("anchor");
    std::fs::create_dir(&anchor).unwrap();
    let checkout = anchor.join("checkout");
    let shared = anchor.join("shared");
    let parent = anchor.join("parent");
    for path in [&checkout, &shared, &parent] {
        std::fs::create_dir(path).unwrap();
    }
    let anchor_fd = open_directory_nofollow(&anchor).unwrap();
    let anchor_identity = fd_identity(&anchor_fd).unwrap();
    drop(anchor_fd);
    let mut authority = ExternalCompositionParent::observe(&parent).unwrap();
    authority.qualification_anchor = Some((anchor.clone(), anchor_identity));
    let check = |targets: &[PathBuf]| {
        authority.open_with_relationship(
            targets,
            crate::project_root_observation::physical_relationship,
        )
    };
    let targets = [checkout.clone(), shared.clone(), checkout.clone()];
    assert!(check(&targets).is_ok());
    assert!(check(&[checkout.clone(), checkout.clone(), checkout.clone()]).is_err());
    assert!(check(&[checkout.clone(), shared.clone()]).is_err());
    assert!(check(&[checkout.clone(), base.clone(), checkout.clone()]).is_err());
    let nested = checkout.join("nested");
    std::fs::create_dir(&nested).unwrap();
    assert!(check(&[checkout.clone(), nested, checkout.clone()]).is_err());
    let alias = anchor.join("alias");
    symlink(&shared, &alias).unwrap();
    assert!(check(&[checkout.clone(), alias, checkout.clone()]).is_err());
    let moved = base.join("old-anchor");
    std::fs::rename(&anchor, &moved).unwrap();
    std::fs::create_dir(&anchor).unwrap();
    assert!(check(&targets).is_err());
}

#[test]
fn controlled_apfs_external_parent_revalidates_and_rejects_substitution() {
    use super::{open_authorized_parent_with_relationship, ParentKind};
    qualification_existing_roots_reject_invalid_authority();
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

#[test]
fn controlled_apfs_direct_composition_revalidates_under_custody() {
    use super::direct_qualification::{git, DirectRoots, DirectWorkspace};
    let custody = Custody::create().unwrap();
    let checkout = &custody.paths[0];
    let shared = &custody.paths[1];
    let parent = &custody.paths[2];
    git(checkout, &["init", "-q"]);
    std::fs::write(checkout.join("existing"), b"keep").unwrap();
    git(checkout, &["add", "existing"]);
    git(
        checkout,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "-m",
            "initial",
        ],
    );
    let status = git(
        checkout,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    );
    let inventory = git(checkout, &["worktree", "list", "--porcelain"]);
    let ownership = crate::project_root_observation::checkout_identity(checkout).unwrap();
    let destination = parent.join("workspace");
    let authority = custody.authority();
    let roots = DirectRoots::capture(checkout, shared).unwrap();
    let workspace =
        DirectWorkspace::compose(&destination, roots, &authority, &custody.identities[3]).unwrap();
    workspace.verify(&custody.authority()).unwrap();
    assert_eq!(
        std::fs::read(destination.join("0-direct/existing")).unwrap(),
        b"keep"
    );
    std::fs::write(destination.join("1-shared/through-composition"), b"shared").unwrap();
    assert_eq!(
        std::fs::read(shared.join("through-composition")).unwrap(),
        b"shared"
    );
    assert_eq!(
        git(
            checkout,
            &["status", "--porcelain=v1", "--untracked-files=all"]
        ),
        status
    );
    assert_eq!(
        git(checkout, &["worktree", "list", "--porcelain"]),
        inventory
    );
    assert_eq!(
        crate::project_root_observation::checkout_identity(checkout).unwrap(),
        ownership
    );
    assert!(!checkout.join(".phoenix").exists());
    assert!(!shared.join(".phoenix").exists());
    let overlap = custody.authority().open_with_relationship(
        &[checkout.clone(), parent.clone(), checkout.clone()],
        crate::project_root_observation::physical_relationship,
    );
    assert!(
        matches!(overlap, Err(DbError::Serialization(message)) if message.contains("roots or parent changed or overlap"))
    );
    let saved_link = destination.join("0-direct-saved");
    std::fs::rename(destination.join("0-direct"), &saved_link).unwrap();
    std::os::unix::fs::symlink(shared, destination.join("0-direct")).unwrap();
    assert!(workspace.verify(&custody.authority()).is_err());
    std::fs::remove_file(destination.join("0-direct")).unwrap();
    std::fs::rename(saved_link, destination.join("0-direct")).unwrap();
    workspace.verify(&custody.authority()).unwrap();
    let saved_workspace = parent.join("workspace-saved");
    std::fs::rename(&destination, &saved_workspace).unwrap();
    std::fs::create_dir(&destination).unwrap();
    assert!(workspace.verify(&custody.authority()).is_err());
    std::fs::remove_dir(&destination).unwrap();
    std::fs::rename(saved_workspace, &destination).unwrap();
    workspace.verify(&custody.authority()).unwrap();
    let occupied = parent.join("occupied");
    std::fs::create_dir(&occupied).unwrap();
    std::fs::write(occupied.join("sentinel"), b"intact").unwrap();
    assert!(DirectWorkspace::compose(
        &occupied,
        DirectRoots::capture(checkout, shared).unwrap(),
        &custody.authority(),
        &custody.identities[3]
    )
    .is_err());
    assert_eq!(std::fs::read(occupied.join("sentinel")).unwrap(), b"intact");
    for path in [checkout, shared, parent] {
        let saved = path.with_extension("composition-saved");
        std::fs::rename(path, &saved).unwrap();
        std::fs::create_dir(path).unwrap();
        assert!(workspace.verify(&custody.authority()).is_err());
        std::fs::remove_dir(path).unwrap();
        std::fs::rename(saved, path).unwrap();
        workspace.verify(&custody.authority()).unwrap();
    }
    assert_eq!(std::fs::read(checkout.join("existing")).unwrap(), b"keep");
    assert_eq!(
        std::fs::read(shared.join("through-composition")).unwrap(),
        b"shared"
    );
}

#[tokio::test]
async fn controlled_apfs_unowned_preparation_survives_database_reopen() {
    use super::direct_qualification::git;
    use crate::product_creation::{
        ProductCreationIntent, ProductCreationOrigin, ProductCreationWorkspace,
    };
    use phoenix_core::llm_language::LlmLanguage;
    let custody = Custody::create().unwrap();
    let checkout = &custody.paths[0];
    let shared = &custody.paths[1];
    let parent = &custody.paths[2];
    git(checkout, &["init", "-q"]);
    std::fs::write(checkout.join("existing"), b"keep").unwrap();
    git(checkout, &["add", "existing"]);
    git(
        checkout,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "-m",
            "initial",
        ],
    );
    let status = git(
        checkout,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    );
    let inventory = git(checkout, &["worktree", "list", "--porcelain"]);
    let identity = crate::project_root_observation::checkout_identity(checkout).unwrap();
    std::fs::write(shared.join("existing"), b"shared-before").unwrap();
    let db_path = custody.common.join("test.db");
    let mut db = crate::Database::open_migrated_for_test(db_path.to_str().unwrap())
        .await
        .unwrap();
    db.external_composition_parent = Some(custody.authority());
    sqlx::query("INSERT INTO named_projects (id,name,created_at_us) VALUES ('p','Project',0)")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO named_project_roots (project_id,ordinal,kind,location) VALUES ('p',0,'git_checkout',?1),('p',1,'directory',?2)")
        .bind(checkout.to_str().unwrap()).bind(shared.to_str().unwrap()).execute(db.pool()).await.unwrap();
    let project = db.get_project_blueprint("p").await.unwrap().unwrap();
    let capture = crate::project_root_observation::validate_project_capture(&project).unwrap();
    let intent = ProductCreationIntent {
        access_plan: None,
        origin: ProductCreationOrigin::UserApi,
        cwd: checkout.to_string_lossy().into_owned(),
        objective: "inspect".into(),
        model: Some("gpt-5".into()),
        effort: None,
        images: vec![],
        llm_language: LlmLanguage::Caveman,
        workspace: ProductCreationWorkspace::UseThisCheckout,
    };
    assert!(db
        .accept_project_member("ordinary", "p", &intent, Some(&capture))
        .await
        .is_err());
    db.accept_unowned_project_for_qualification("direct", "p", &intent, Some(&capture))
        .await
        .unwrap();
    let claim = db
        .claim_project_product_creation(
            "direct",
            "worker",
            "token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap()
        .claim;
    let destination = parent.join("workspace");
    db.prepare_unowned_project_for_qualification("direct", &claim, destination.to_str().unwrap())
        .await
        .unwrap();
    assert!(db
        .get_product_creation_resource_reservations("direct")
        .await
        .unwrap()
        .is_empty());
    let root_starts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM product_creation_project_root_starts WHERE request_id='direct'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(root_starts, 0);
    db.pool().close().await;
    drop(db);
    let mut reopened = crate::Database::open_migrated_for_test(db_path.to_str().unwrap())
        .await
        .unwrap();
    assert!(reopened
        .verify_unowned_project_for_qualification("direct")
        .await
        .is_err());
    reopened.external_composition_parent = Some(custody.authority());
    let verified_destination = reopened
        .verify_unowned_project_for_qualification("direct")
        .await
        .unwrap();
    assert_eq!(verified_destination, destination.to_str().unwrap());
    let verified_destination = std::path::Path::new(&verified_destination);
    assert_eq!(
        std::fs::read(verified_destination.join("0-direct/existing")).unwrap(),
        b"keep"
    );
    assert_eq!(
        std::fs::read(verified_destination.join("1-shared/existing")).unwrap(),
        b"shared-before"
    );
    std::fs::write(
        verified_destination.join("1-shared/after-reopen"),
        b"shared-after-reopen",
    )
    .unwrap();
    assert_eq!(
        std::fs::read(shared.join("after-reopen")).unwrap(),
        b"shared-after-reopen"
    );
    assert_eq!(
        reopened
            .verify_project_workspace("direct", Some(&claim), 0)
            .await
            .unwrap(),
        destination.to_str().unwrap()
    );
    let mut stale = claim.clone();
    stale.token = "not-the-claim".into();
    assert!(reopened
        .verify_project_workspace("direct", Some(&stale), 0)
        .await
        .is_err());
    for (select, update) in [
        ("SELECT parent_identity FROM project_unowned_preparations WHERE request_id='direct'", "UPDATE project_unowned_preparations SET parent_identity=?1 WHERE request_id='direct'"),
        ("SELECT directory_identity FROM project_unowned_preparations WHERE request_id='direct'", "UPDATE project_unowned_preparations SET directory_identity=?1 WHERE request_id='direct'"),
        ("SELECT checkout_link_identity FROM project_unowned_preparations WHERE request_id='direct'", "UPDATE project_unowned_preparations SET checkout_link_identity=?1 WHERE request_id='direct'"),
        ("SELECT shared_link_identity FROM project_unowned_preparations WHERE request_id='direct'", "UPDATE project_unowned_preparations SET shared_link_identity=?1 WHERE request_id='direct'"),
        ("SELECT checkout_identity FROM product_creation_project_roots WHERE request_id='direct' AND ordinal=0", "UPDATE product_creation_project_roots SET checkout_identity=?1 WHERE request_id='direct' AND ordinal=0"),
        ("SELECT directory_identity FROM product_creation_project_roots WHERE request_id='direct' AND ordinal=1", "UPDATE product_creation_project_roots SET directory_identity=?1 WHERE request_id='direct' AND ordinal=1"),
    ] {
        let original: String = sqlx::query_scalar(select).fetch_one(reopened.pool()).await.unwrap();
        assert!(sqlx::query(update).bind("invalid-persisted-identity").execute(reopened.pool()).await.is_err());
        let after: String = sqlx::query_scalar(select).fetch_one(reopened.pool()).await.unwrap();
        assert_eq!(after, original);
        assert!(reopened.verify_unowned_project_for_qualification("direct").await.is_ok());
    }
    let saved_workspace = parent.join("workspace-reopen-saved");
    std::fs::rename(&destination, &saved_workspace).unwrap();
    std::fs::create_dir(&destination).unwrap();
    assert!(reopened
        .verify_unowned_project_for_qualification("direct")
        .await
        .is_err());
    std::fs::remove_dir(&destination).unwrap();
    std::fs::rename(saved_workspace, &destination).unwrap();
    assert!(reopened
        .verify_unowned_project_for_qualification("direct")
        .await
        .is_ok());
    let saved_link = destination.join("0-direct-reopen-saved");
    std::fs::rename(destination.join("0-direct"), &saved_link).unwrap();
    std::os::unix::fs::symlink(shared, destination.join("0-direct")).unwrap();
    assert!(reopened
        .verify_unowned_project_for_qualification("direct")
        .await
        .is_err());
    std::fs::remove_file(destination.join("0-direct")).unwrap();
    std::fs::rename(saved_link, destination.join("0-direct")).unwrap();
    assert!(reopened
        .verify_unowned_project_for_qualification("direct")
        .await
        .is_ok());
    for path in [checkout, shared, parent] {
        let saved = path.with_extension("reopen-saved");
        std::fs::rename(path, &saved).unwrap();
        std::fs::create_dir(path).unwrap();
        reopened.external_composition_parent = Some(custody.authority());
        assert!(reopened
            .verify_unowned_project_for_qualification("direct")
            .await
            .is_err());
        std::fs::remove_dir(path).unwrap();
        std::fs::rename(saved, path).unwrap();
        reopened.external_composition_parent = Some(custody.authority());
        assert_eq!(
            reopened
                .verify_unowned_project_for_qualification("direct")
                .await
                .unwrap(),
            destination.to_str().unwrap()
        );
    }
    assert_eq!(
        git(
            checkout,
            &["status", "--porcelain=v1", "--untracked-files=all"]
        ),
        status
    );
    assert_eq!(
        git(checkout, &["worktree", "list", "--porcelain"]),
        inventory
    );
    assert_eq!(
        crate::project_root_observation::checkout_identity(checkout).unwrap(),
        identity
    );
    assert!(!checkout.join(".phoenix").exists());
    assert!(!shared.join(".phoenix").exists());
    assert!(reopened
        .get_product_creation_resource_reservations("direct")
        .await
        .unwrap()
        .is_empty());
}

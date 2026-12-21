use super::*;
use crate::project_root_observation::{self, CheckoutIdentity};
use crate::{ProjectBlueprint, ProjectBlueprintRoot, ProjectRootKind};
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const NAMES: [&str; 2] = ["0-direct", "1-shared"];

pub(super) struct DirectRoots {
    targets: [PathBuf; 2],
    checkout: CheckoutIdentity,
    identities: [String; 2],
}

impl DirectRoots {
    pub(super) fn capture(checkout: &Path, shared: &Path) -> DbResult<Self> {
        let blueprint = ProjectBlueprint {
            id: "fixture".into(),
            name: "fixture".into(),
            roots: vec![
                ProjectBlueprintRoot {
                    kind: ProjectRootKind::GitCheckout,
                    location: checkout.to_string_lossy().into_owned(),
                },
                ProjectBlueprintRoot {
                    kind: ProjectRootKind::Directory,
                    location: shared.to_string_lossy().into_owned(),
                },
            ],
        };
        let roots = project_root_observation::validate_blueprint(&blueprint)
            .map_err(|e| DbError::Serialization(format!("invalid roots: {e:?}")))?;
        let targets = [
            roots[0].resolved_path.clone(),
            roots[1].resolved_path.clone(),
        ];
        let checkout = project_root_observation::checkout_identity(&targets[0])
            .map_err(DbError::Serialization)?;
        let identities = [
            checkout.checkout.clone(),
            project_root_observation::directory_identity(&targets[1])
                .map_err(DbError::Serialization)?,
        ];
        Ok(Self {
            targets,
            checkout,
            identities,
        })
    }

    fn verify(&self) -> DbResult<()> {
        let fresh = Self::capture(&self.targets[0], &self.targets[1])?;
        if fresh.checkout != self.checkout
            || fresh.identities != self.identities
            || fresh.targets != self.targets
        {
            return Err(DbError::Serialization("direct roots changed".into()));
        }
        Ok(())
    }
}

pub(super) struct DirectWorkspace {
    destination: PathBuf,
    parent_identity: String,
    directory_identity: String,
    links: [String; 2],
    roots: DirectRoots,
}

impl DirectWorkspace {
    pub(super) fn compose(
        destination: &Path,
        roots: DirectRoots,
        authority: &ExternalCompositionParent,
        parent_identity: &str,
    ) -> DbResult<Self> {
        roots.verify()?;
        let (directory_identity, links) = compose_workspace_links(
            destination,
            &roots.targets,
            &roots.identities,
            parent_identity,
            roots.targets[0]
                .to_str()
                .ok_or_else(|| DbError::Serialization("non UTF-8 checkout".into()))?,
            &roots.checkout.checkout,
            ParentKind::External,
            Some(authority),
            NAMES,
        )?;
        let result = Self {
            destination: destination.to_owned(),
            parent_identity: parent_identity.to_owned(),
            directory_identity,
            links,
            roots,
        };
        result.verify(authority)?;
        Ok(result)
    }

    pub(super) fn verify(&self, authority: &ExternalCompositionParent) -> DbResult<()> {
        self.roots.verify()?;
        verify_workspace_paths_named(
            &self.destination,
            &self.parent_identity,
            &self.roots.checkout.checkout,
            self.roots.targets[0]
                .to_str()
                .ok_or_else(|| DbError::Serialization("non UTF-8 checkout".into()))?,
            ParentKind::External,
            Some(authority),
            &self.directory_identity,
            &self.roots.targets,
            &self.roots.identities,
            &self.links,
            NAMES,
        )
    }
}

pub(super) fn git(path: &Path, args: &[&str]) -> Vec<u8> {
    let output = phoenix_core::git::test_command(&[])
        .args(args)
        .current_dir(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[cfg(target_os = "linux")]
#[test]
fn direct_checkout_shared_directory_composition_reopens_and_rejects_substitution() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let checkout = root.join("checkout");
    let shared = root.join("shared");
    let parent = root.join("parent");
    for path in [&checkout, &shared, &parent] {
        std::fs::create_dir(path).unwrap();
    }
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
    git(&checkout, &["init", "-q"]);
    git(
        &checkout,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "initial",
        ],
    );
    std::fs::write(checkout.join("existing"), b"keep").unwrap();
    let status = git(
        &checkout,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    );
    let inventory = git(&checkout, &["worktree", "list", "--porcelain"]);
    let authority = ExternalCompositionParent::observe(&parent).unwrap();
    let roots = DirectRoots::capture(&checkout, &shared).unwrap();
    let destination = parent.join("workspace");
    let workspace =
        DirectWorkspace::compose(&destination, roots, &authority, &authority.identity).unwrap();
    let fresh_authority = ExternalCompositionParent::observe(&parent).unwrap();
    workspace.verify(&fresh_authority).unwrap();
    assert_eq!(
        std::fs::read(workspace.destination.join("0-direct/existing")).unwrap(),
        b"keep"
    );
    std::fs::write(destination.join("1-shared/through-composition"), b"shared").unwrap();
    assert_eq!(
        std::fs::read(shared.join("through-composition")).unwrap(),
        b"shared"
    );
    assert_eq!(
        git(
            &checkout,
            &["status", "--porcelain=v1", "--untracked-files=all"]
        ),
        status
    );
    assert_eq!(
        git(&checkout, &["worktree", "list", "--porcelain"]),
        inventory
    );
    assert!(!checkout.join(".phoenix").exists());
    assert!(!shared.join(".phoenix").exists());
    assert!(DirectRoots::capture(&shared, &checkout).is_err());
    let occupied = parent.join("occupied");
    std::fs::create_dir(&occupied).unwrap();
    std::fs::write(occupied.join("sentinel"), b"intact").unwrap();
    assert!(DirectWorkspace::compose(
        &occupied,
        DirectRoots::capture(&checkout, &shared).unwrap(),
        &fresh_authority,
        &fresh_authority.identity,
    )
    .is_err());
    assert_eq!(std::fs::read(occupied.join("sentinel")).unwrap(), b"intact");
    std::fs::rename(&shared, root.join("original-shared")).unwrap();
    std::fs::create_dir(&shared).unwrap();
    assert!(workspace
        .verify(&ExternalCompositionParent::observe(&parent).unwrap())
        .is_err());
    assert_eq!(
        std::fs::read(root.join("original-shared/through-composition")).unwrap(),
        b"shared"
    );
    std::fs::rename(&shared, root.join("replacement-shared")).unwrap();
    std::fs::rename(root.join("original-shared"), &shared).unwrap();
    workspace
        .verify(&ExternalCompositionParent::observe(&parent).unwrap())
        .unwrap();
    std::fs::rename(&checkout, root.join("original-checkout")).unwrap();
    std::fs::create_dir(&checkout).unwrap();
    git(&checkout, &["init", "-q"]);
    assert!(workspace
        .verify(&ExternalCompositionParent::observe(&parent).unwrap())
        .is_err());
    assert_eq!(
        std::fs::read(root.join("original-checkout/existing")).unwrap(),
        b"keep"
    );
}

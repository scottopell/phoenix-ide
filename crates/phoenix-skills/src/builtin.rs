//! Built-in skills compiled into the phoenix binary as an embedded directory
//! tree. At server startup, the tree is materialized to
//! `<HOME>/.phoenix-ide/builtin-skills/` so each built-in becomes a real
//! filesystem skill — same path semantics as user-installed skills, including
//! companion files (`references/*.md`, `scripts/`, etc.).
//!
//! ## Layout
//!
//! Each subdirectory under `src/builtin/` is one skill. The directory
//! must contain `SKILL.md` with the standard frontmatter; any other files
//! (references, scripts, examples) are extracted alongside and visible to
//! the LLM via the existing skill-base-directory mechanism.
//!
//! ```text
//! src/builtin/
//!   allium/
//!     SKILL.md
//!     references/
//!       language-reference.md
//!   spears/
//!     SKILL.md
//!     references/
//!     adrs/
//! ```
//!
//! ## Override
//!
//! A user-installed filesystem skill of the same name shadows the built-in.
//! The walk-up over `.claude/skills/` and `.agents/skills/` runs before the
//! built-in extract dir is scanned, and the existing name dedup keeps the
//! first-seen entry.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

#[derive(rust_embed::RustEmbed)]
#[folder = "src/builtin/"]
struct BuiltinAssets;

/// Subdirectory under the phoenix data dir where built-ins are extracted.
/// Single source of truth lives in `phoenix-core` so the deployment-info disk
/// row and the extraction target can never drift.
pub const EXTRACT_SUBDIR: &str = phoenix_core::runtime_env::BUILTIN_SKILLS_SUBDIR;

/// Default extraction target (`<home>/.phoenix-ide/builtin-skills/`), resolved
/// through [`PhoenixRuntimeEnvironment`]. `Option` is retained for callers that
/// treat a missing built-in directory as "no built-ins"; the environment always
/// resolves a home (falling back to the temp dir), so this is always `Some`.
#[must_use]
pub fn default_extract_dir() -> Option<PathBuf> {
    Some(phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect().builtin_skills_dir())
}

/// Names of built-in skills (top-level directories that contain `SKILL.md`).
/// Sorted, deterministic.
#[must_use]
pub fn skill_names() -> Vec<String> {
    let mut names: BTreeSet<String> = BTreeSet::new();
    for path in BuiltinAssets::iter() {
        let Some(first) = path.split('/').next() else {
            continue;
        };
        if BuiltinAssets::get(&format!("{first}/SKILL.md")).is_some() {
            names.insert(first.to_string());
        }
    }
    names.into_iter().collect()
}

/// Read a built-in asset from the binary's immutable embedded bytes.
#[must_use]
pub fn embedded_asset(path: &str) -> Option<String> {
    let asset = BuiltinAssets::get(path)?;
    std::str::from_utf8(asset.data.as_ref())
        .ok()
        .map(str::to_owned)
}

/// Read one built-in skill definition from immutable embedded bytes.
#[must_use]
pub fn embedded_skill(name: &str) -> Option<String> {
    if !skill_names().iter().any(|candidate| candidate == name) {
        return None;
    }
    embedded_asset(&format!("{name}/SKILL.md"))
}

/// Read every embedded text asset for one built-in skill, sorted by path.
#[must_use]
pub fn embedded_skill_assets(name: &str) -> Option<Vec<(String, String)>> {
    if !skill_names().iter().any(|candidate| candidate == name) {
        return None;
    }
    let prefix = format!("{name}/");
    let mut assets = BuiltinAssets::iter()
        .filter_map(|path| {
            let path = path.into_owned();
            path.strip_prefix(&prefix)?;
            embedded_asset(&path).map(|content| (path, content))
        })
        .collect::<Vec<_>>();
    assets.sort_by(|a, b| a.0.cmp(&b.0));
    Some(assets)
}

/// Extract every embedded built-in file to `target_dir/<skill>/<...>`.
/// Overwrites embedded files and removes every non-embedded file found under a
/// currently bundled skill directory. The target directory is Phoenix-owned;
/// user customizations and overrides must live in filesystem skill directories
/// such as `.claude/skills/` or `.agents/skills/`, not beside extracted
/// built-ins.
///
/// # Errors
///
/// Returns the first I/O error encountered while creating directories or
/// writing files.
///
/// # Panics
///
/// Panics if `BuiltinAssets::get` returns `None` for a path that
/// `BuiltinAssets::iter` just yielded — this would only occur with a
/// corrupt binary (the embed macro guarantees the iterator and lookup
/// share the same compile-time set).
pub fn extract_to(target_dir: &Path) -> std::io::Result<()> {
    ensure_real_directory_root(target_dir)?;
    prune_removed_builtin_files(target_dir)?;
    for path in BuiltinAssets::iter() {
        let asset = BuiltinAssets::get(&path).expect("iterated asset must exist");
        let dest = target_dir.join(path.as_ref());
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        ensure_regular_file_destination(&dest)?;
        let needs_write = match std::fs::read(&dest) {
            Ok(existing) => existing != asset.data.as_ref(),
            Err(_) => true,
        };
        if needs_write {
            std::fs::write(&dest, asset.data.as_ref())?;
        }
    }
    Ok(())
}

fn ensure_real_directory_root(root: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(root) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                std::fs::remove_file(root)?;
                std::fs::create_dir_all(root)?;
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir_all(root)?;
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

fn ensure_regular_file_destination(dest: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(dest) {
        Ok(metadata) => {
            let file_type = metadata.file_type();
            if file_type.is_symlink() {
                std::fs::remove_file(dest)?;
            } else if metadata.is_dir() {
                std::fs::remove_dir_all(dest)?;
            } else if !metadata.is_file() {
                std::fs::remove_file(dest)?;
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(())
}

fn prune_removed_builtin_files(target_dir: &Path) -> io::Result<()> {
    let mut expected = BTreeSet::new();
    for path in BuiltinAssets::iter() {
        expected.insert(PathBuf::from(path.as_ref()));
    }

    for skill in skill_names() {
        let skill_dir = target_dir.join(&skill);
        let metadata = match std::fs::symlink_metadata(&skill_dir) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if metadata.file_type().is_symlink() {
            std::fs::remove_file(&skill_dir)?;
            continue;
        }
        if !metadata.is_dir() {
            std::fs::remove_file(&skill_dir)?;
            continue;
        }
        prune_dir(&skill_dir, Path::new(&skill), &expected)?;
    }
    Ok(())
}

fn prune_dir(dir: &Path, rel_dir: &Path, expected: &BTreeSet<PathBuf>) -> io::Result<bool> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let rel = rel_dir.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            if prune_dir(&path, &rel, expected)? {
                std::fs::remove_dir(&path)?;
            }
        } else if !expected.contains(&rel) {
            std::fs::remove_file(&path)?;
        }
    }

    let is_empty = std::fs::read_dir(dir)?.next().is_none();
    Ok(is_empty && !expected_dir_has_descendants(rel_dir, expected))
}

fn expected_dir_has_descendants(rel_dir: &Path, expected: &BTreeSet<PathBuf>) -> bool {
    expected.iter().any(|path| {
        path.parent()
            .is_some_and(|parent| parent == rel_dir || parent.starts_with(rel_dir))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn skill_names_includes_all_embedded_skills() {
        let names = skill_names();
        assert_eq!(
            names,
            vec![
                "allium".to_string(),
                "phoenix-api".to_string(),
                "spears".to_string()
            ]
        );
    }

    #[test]
    fn embedded_skill_reads_immutable_asset() {
        let content = embedded_skill("phoenix-api").unwrap();
        assert!(content.contains("audience: global-coordinator"));
        assert!(embedded_skill("missing").is_none());
        let reference = embedded_asset("phoenix-api/references/api-reference.md").unwrap();
        assert!(reference.contains("Supported Phoenix HTTP API reference"));
        assert!(reference.contains("/api/product-conversations"));
    }

    #[test]
    fn skill_names_excludes_nested_skill_md() {
        // Allium has references/ but no nested SKILL.md, so allium:foo
        // should not appear at this layer (it would only appear if we
        // grew sub-skills; currently we don't ship any).
        let names = skill_names();
        for name in &names {
            assert!(
                !name.contains('/'),
                "skill name should not contain '/': {name}"
            );
        }
    }

    #[test]
    fn extract_writes_skill_md_and_companions() {
        let tmp = TempDir::new().unwrap();
        extract_to(tmp.path()).expect("extraction should succeed");
        assert!(tmp.path().join("allium/SKILL.md").is_file());
        assert!(tmp
            .path()
            .join("allium/references/language-reference.md")
            .is_file());
        assert!(tmp.path().join("spears/SKILL.md").is_file());
        assert!(tmp.path().join("spears/references/discovery.md").is_file());
        assert!(tmp.path().join("spears/adrs/_TEMPLATE.md").is_file());
        assert!(tmp.path().join("phoenix-api/SKILL.md").is_file());
        assert!(tmp
            .path()
            .join("phoenix-api/references/api-reference.md")
            .is_file());
    }

    #[test]
    fn phoenix_api_content_preserves_authorization_and_verification_boundaries() {
        let tmp = TempDir::new().unwrap();
        extract_to(tmp.path()).unwrap();
        let skill = std::fs::read_to_string(tmp.path().join("phoenix-api/SKILL.md")).unwrap();
        let reference =
            std::fs::read_to_string(tmp.path().join("phoenix-api/references/api-reference.md"))
                .unwrap();

        assert!(skill.contains("audience: global-coordinator"));
        assert!(skill.contains("user has authorized"));
        assert!(skill.contains("never serialize credentials"));
        assert!(skill.contains("acceptance, not proof"));
        assert!(reference.contains("GET /api/auth/status"));
        assert!(reference.contains("writable_transcript_row_id"));
        assert!(reference.contains("/{original_predecessor_id}/continue"));
        assert!(reference.contains("conversation.state.type == \"context_exhausted\""));
        assert!(!reference.contains("verified as `ContextExhausted`"));
        assert!(reference.contains("send_conversation_message"));
        assert!(reference
            .contains("Do not use omitted/default `expand_references` mode for literal steering"));
        assert!(reference.contains("GET /api/version"));
        assert!(reference.contains("full `git_sha`"));
        assert!(reference.contains("immutable commit independently verified"));
        assert!(reference.contains("stop before POST"));
        assert!(reference.contains("no redirects"));
        assert!(reference.contains("Smoke HTTP success alone does not prove policy support"));
        assert!(reference.contains("materialized text bytes"));
        assert!(reference.contains("same original destination/transcript"));
        assert!(skill.contains("literal steering smoke test"));
        assert!(skill.contains("each retry"));
        assert!(reference.contains("/{writable_transcript_row_id}/cancel"));
        assert!(reference.contains("same original predecessor, message identity, and intent"));
        assert!(
            reference.contains("illustrative inventory qualified by inspected deployment/source")
        );
        assert!(!reference.contains("Current APIs do not provide"));
        assert!(reference
            .contains("Verified supported alternatives and bounded state reads remain available"));
        assert!(!reference.contains("NEVER call Phoenix HTTP API through Bash"));
    }

    #[test]
    fn phoenix_api_recipes_are_non_exhaustive_and_source_grounded() {
        let skill = embedded_skill("phoenix-api").unwrap();
        let reference = embedded_asset("phoenix-api/references/api-reference.md").unwrap();
        for content in [&skill, &reference] {
            assert!(content.contains("non-exhaustive, not an endpoint allowlist"));
            assert!(content.contains("inspected current deployment/source contracts"));
            assert!(content.contains("user's authority"));
            assert!(!content.contains("Inspect source only when"));
        }
        assert!(reference.contains("local source alone does not prove deployed behavior"));
        assert!(
            reference.contains("a private handler or database path is not a supported public API")
        );
    }

    #[test]
    fn phoenix_api_skill_allows_delegated_decisions_and_verified_alternatives() {
        let skill = embedded_skill("phoenix-api").unwrap();
        for permission in [
            "exact user-provided answers or decisions made within explicit delegated decision scope",
            "Verified supported alternatives and bounded state reads remain available",
            "illustrative inventory qualified by inspected deployment/source",
        ] {
            assert!(skill.contains(permission), "missing permission: {permission}");
        }
        assert!(skill.contains("inspect or unblock work is not decision authority"));
        assert!(skill.contains("Never fabricate approvals or extend delegation"));
        assert!(skill.contains("Never invent guarantees or receipts"));
        assert!(skill.contains("or create background monitors"));
    }

    #[test]
    fn phoenix_api_question_recipe_requires_decision_authority_and_single_attempt() {
        let reference = embedded_asset("phoenix-api/references/api-reference.md").unwrap();
        for boundary in [
            "exact user-provided answers or decisions made within explicit delegated decision scope",
            "Never fabricate approvals or extend delegation",
            "choose the test runner for this task",
            "not approving deployment",
            "does not authorize choosing its answers",
            "GET /api/conversations/{id}",
            "conversation.state.type == \"awaiting_user_response\"",
            "conversation.state.request_id",
            "not `tool_use_id`",
            "every exact full question text",
            "exact selected option `label` or user-authorized custom text",
            "one comma-space string",
            "backend does not enforce answer completeness",
            "Immediately before submission, re-read the same original transcript",
            "POST once",
            "POST /api/conversations/{id}/respond",
            "freshness guard, not an idempotency key",
            "do not automatically POST again",
            "not success",
            "never transplant answers to a new request identity or successor transcript",
            "Submitted annotation `preview` is not used",
            "changed state alone does not prove these answers were accepted",
        ] {
            assert!(reference.contains(boundary), "missing boundary: {boundary}");
        }
    }

    #[test]
    fn phoenix_api_separates_execution_from_destination_authority() {
        let skill = embedded_skill("phoenix-api").unwrap();
        let reference = embedded_asset("phoenix-api/references/api-reference.md").unwrap();

        assert!(skill.contains("active local WorkScope authorizes local execution only"));
        assert!(skill.contains(
            "selected destination's identity, authentication, current target, and lifecycle state"
        ));
        assert!(skill.contains("user-identified credential source"));
        assert!(skill.contains("bound to that destination"));
        assert!(skill.contains("authenticated encryption for nonlocal transport"));
        assert!(skill.contains("When authentication requires a credential"));
        assert!(skill.contains("retained original predecessor and exact intent"));
        assert!(skill.contains(
            "Copyable curl recipes, local-only tools, and local cwd target only the local destination"
        ));
        assert!(skill.contains(
            "nonlocal API calls must execute in the destination context with any required credential supplied without serialization"
        ));
        assert!(skill.contains("destination cwd provenance only when the operation consumes cwd"));
        assert!(skill.contains(
            "existing lifecycle, target-resolution, and retry rules regardless of transport"
        ));
        assert!(reference.contains("WorkScope authorizes local execution only"));
        assert!(reference.contains(
            "selected destination's identity, authentication, current `ProductConversation` or transcript, and lifecycle state"
        ));
        assert!(reference.contains("user-identified credential source"));
        assert!(
            reference.contains("destination cwd provenance only when the operation consumes cwd")
        );
        assert!(reference.contains("Transport grants no destination authority"));
        assert!(reference.contains("user-authorized, authenticated encrypted transport"));
        assert!(reference.contains("credential source bound to the selected destination"));
        assert!(reference.contains("The copyable curl recipes are local-only"));
        assert!(reference.contains(
            "origin and ambient `PHOENIX_PASSWORD` belong to the Phoenix server owning the active WorkScope"
        ));
        assert!(reference.contains("execute in the destination context"));
        assert!(reference.contains("without serializing it into the Bash command"));
        assert!(reference.contains("If auth is disabled, send no credential"));
        assert!(reference.contains("any required destination credential"));
        assert!(reference.contains("This creation recipe is local-only"));
        assert!(reference.contains("never send the local executor's `$PWD` as a remote cwd"));
        assert!(reference.contains("base64-of-the-local-workscope-origin"));
        assert!(
            reference.contains("The local-only tool resolves only on the local Phoenix instance")
        );
        assert!(reference.contains("never substitute it for remote steering"));
        assert!(reference
            .contains("current Coordinator's installed tool exposes an optional `instance`"));
        assert!(
            reference.contains("Do not assume that variant is available to ordinary conversations")
        );
        assert!(reference.contains(
            "Remote Continue executes that existing API in the selected destination's context and is independent of federated message steering"
        ));
        assert!(reference.contains("Retain that transcript as the original predecessor"));
        assert!(reference.contains(
            "same original predecessor, message identity, and intent; never retarget a newly current successor"
        ));
        assert!(reference.contains("^https?://"));
        assert!(reference.contains(
            "operation-specific lifecycle, target-resolution, retry, and outcome rules unchanged"
        ));
    }

    #[test]
    fn phoenix_api_discovery_keeps_identity_attribution_and_admission_distinct() {
        let reference = embedded_asset("phoenix-api/references/api-reference.md").unwrap();
        for guidance in [
            "exact user-authorized destination origin",
            "production host when requested",
            "`conversation.id`",
            "not a top-level `id`",
            "trigger-continuation` requests summary generation; it is a **write**",
            "admission of the request, not summary completion or successor creation",
            "re-resolve the ordinary aggregate or `GET /api/global/coordinator` head",
            "`message_type` and `content` type before extraction",
            "not a Coordinator-attributed decision",
            "do not use HTTP to bypass them",
        ] {
            assert!(reference.contains(guidance), "missing guidance: {guidance}");
        }
    }

    #[test]
    fn extract_is_idempotent() {
        let tmp = TempDir::new().unwrap();
        extract_to(tmp.path()).unwrap();
        let target = tmp.path().join("spears/SKILL.md");
        let mut permissions = std::fs::metadata(&target).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&target, permissions).unwrap();

        extract_to(tmp.path()).expect("unchanged read-only file should not be rewritten");
    }

    #[test]
    fn extract_overwrites_modified_file() {
        let tmp = TempDir::new().unwrap();
        extract_to(tmp.path()).unwrap();
        let target = tmp.path().join("spears/SKILL.md");
        std::fs::write(&target, "tampered content").unwrap();
        extract_to(tmp.path()).unwrap();
        let restored = std::fs::read_to_string(&target).unwrap();
        assert_ne!(
            restored, "tampered content",
            "extraction should restore tampered file"
        );
        assert!(restored.contains("spEARS"));
    }

    #[test]
    fn extract_prunes_removed_builtin_files() {
        let tmp = TempDir::new().unwrap();
        let stale = tmp.path().join("spears/references/discover.md");
        std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
        std::fs::write(&stale, "old v1 guidance").unwrap();

        extract_to(tmp.path()).unwrap();

        assert!(
            !stale.exists(),
            "removed built-in companion should be pruned"
        );
        assert!(tmp.path().join("spears/references/discovery.md").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn extract_prunes_stale_symlink_companion() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let stale = tmp.path().join("spears/references/discover.md");
        std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
        symlink(tmp.path().join("outside.md"), &stale).unwrap();

        extract_to(tmp.path()).unwrap();

        assert!(
            std::fs::symlink_metadata(&stale).is_err(),
            "stale symlink companion should be pruned"
        );
        assert!(tmp.path().join("spears/references/discovery.md").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn extract_replaces_embedded_file_symlink_destination() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside.md");
        let dest = tmp.path().join("spears/SKILL.md");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&outside, "do not overwrite").unwrap();
        symlink(&outside, &dest).unwrap();

        extract_to(tmp.path()).unwrap();

        let metadata = std::fs::symlink_metadata(&dest).unwrap();
        assert!(
            metadata.is_file(),
            "embedded asset destination should be a regular file"
        );
        assert_eq!(
            std::fs::read_to_string(&outside).unwrap(),
            "do not overwrite"
        );
        assert!(std::fs::read_to_string(&dest)
            .unwrap()
            .contains("name: spears"));
    }

    #[cfg(unix)]
    #[test]
    fn extract_replaces_top_level_skill_symlink_without_following() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside-skill");
        let outside_file = outside.join("keep.md");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(&outside_file, "do not delete").unwrap();
        symlink(&outside, tmp.path().join("spears")).unwrap();

        extract_to(tmp.path()).unwrap();

        assert_eq!(
            std::fs::read_to_string(&outside_file).unwrap(),
            "do not delete"
        );
        let skill_metadata = std::fs::symlink_metadata(tmp.path().join("spears")).unwrap();
        assert!(
            skill_metadata.is_dir(),
            "top-level skill path should be a real directory"
        );
        assert!(tmp.path().join("spears/SKILL.md").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn extract_replaces_symlinked_extract_root_without_following() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside-root");
        let outside_file = outside.join("spears/unrelated.md");
        let extract_root = tmp.path().join("extract-root");
        std::fs::create_dir_all(outside_file.parent().unwrap()).unwrap();
        std::fs::write(&outside_file, "do not delete").unwrap();
        symlink(&outside, &extract_root).unwrap();

        extract_to(&extract_root).unwrap();

        assert_eq!(
            std::fs::read_to_string(&outside_file).unwrap(),
            "do not delete"
        );
        let root_metadata = std::fs::symlink_metadata(&extract_root).unwrap();
        assert!(
            root_metadata.is_dir(),
            "extract root should be a real directory"
        );
        assert!(extract_root.join("spears/SKILL.md").is_file());
    }
}

//! Skill discovery, metadata, and invocation (REQ-SK-001 through REQ-SK-005).
//!
//! This crate owns the skill machinery shared across the user `/skill` path and
//! the LLM `skill` tool: walking the working-directory tree for filesystem
//! skills (`.claude/skills/`, `.agents/skills/`), extracting and discovering
//! built-in skills bundled with the binary, and turning a named skill into a
//! ready-to-inject [`SkillInvocation`] (frontmatter stripped, base directory
//! prepended, arguments substituted).
//!
//! Both the user `/skill` path and the LLM `skill` tool call [`invoke_skill`]
//! to produce identical output.

pub mod builtin;
pub mod external;

use std::collections::HashSet;
use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

// `SkillInvocation` is a domain-vocabulary type embedded in conversation
// events; it lives in phoenix-core. Re-export at the historical path.
pub use phoenix_core::domain::skill_invocation::SkillInvocation;

/// The runtime surface allowed to discover and invoke a skill.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SkillAudience {
    /// Ordinary top-level conversations and user slash commands.
    #[default]
    Conversation,
    /// The process-wide Global Coordinator.
    GlobalCoordinator,
}

/// Metadata authenticated directly from a Coordinator built-in's embedded bytes.
#[derive(Debug, Clone)]
pub struct CoordinatorSkillMetadata {
    pub name: String,
    pub description: String,
}

/// A non-empty authenticated catalog available to the Global Coordinator.
#[derive(Debug, Clone)]
pub struct AuthenticatedCoordinatorSkillCatalog(Vec<CoordinatorSkillMetadata>);

impl AuthenticatedCoordinatorSkillCatalog {
    #[must_use]
    pub fn discover(builtin_dir: Option<&Path>) -> Option<Self> {
        let skills =
            discover_builtin_skills_for_audience(builtin_dir, SkillAudience::GlobalCoordinator);
        (!skills.is_empty()).then_some(Self(skills))
    }

    #[must_use]
    pub fn skills(&self) -> &[CoordinatorSkillMetadata] {
        &self.0
    }
}

impl SkillAudience {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "conversation" => Some(Self::Conversation),
            "global-coordinator" => Some(Self::GlobalCoordinator),
            _ => None,
        }
    }
}

/// Where a skill came from. Filesystem skills come from user-installed
/// directories (`.claude/skills/`, `.agents/skills/`); built-in skills are
/// bundled with the phoenix binary and extracted to a real directory at
/// startup so they share filesystem semantics (companion files,
/// `Base directory` line, etc.).
#[derive(Debug, Clone)]
pub enum SkillSource {
    Filesystem {
        /// Absolute path to the SKILL.md file
        path: PathBuf,
        /// Discovery directory, e.g. ".claude/skills" or ".agents/skills"
        source_dir: String,
    },
    /// Skill is bundled with the phoenix binary. The path points at the
    /// extracted SKILL.md under `<HOME>/.phoenix-ide/builtin-skills/<name>/`.
    Builtin {
        /// Absolute path to the extracted SKILL.md file
        path: PathBuf,
    },
}

/// Metadata for a skill discovered (filesystem or built-in).
#[derive(Debug, Clone)]
pub struct SkillMetadata {
    pub name: String,
    pub description: String,
    /// Optional argument hint shown in autocomplete (from `argument-hint:` frontmatter field)
    pub argument_hint: Option<String>,
    pub audience: SkillAudience,
    pub source: SkillSource,
}

impl SkillMetadata {
    /// On-disk directory containing this skill's `SKILL.md`. Both filesystem
    /// and built-in skills have a real path here — built-ins are extracted
    /// at startup so the LLM can read companion files (`references/*.md`,
    /// scripts, etc.) using the same `cat` / `read` workflow as user skills.
    #[must_use]
    pub fn skill_dir(&self) -> String {
        let path = match &self.source {
            SkillSource::Filesystem { path, .. } | SkillSource::Builtin { path } => path,
        };
        path.parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    /// Catalog display fragment shown after the description in the system
    /// prompt skill catalog. Filesystem entries render as ``(`/abs/path/SKILL.md`)``
    /// (matching the format documented in `specs/skills/skills.allium`); built-ins
    /// render as `(built-in)` so the LLM can distinguish phoenix-bundled skills
    /// from user-installed ones at a glance.
    #[must_use]
    pub fn display_location(&self) -> String {
        match &self.source {
            SkillSource::Filesystem { path, .. } => format!("(`{}`)", path.display()),
            SkillSource::Builtin { .. } => "(built-in)".to_string(),
        }
    }

    /// Path to the SKILL.md file for either source.
    #[must_use]
    pub fn skill_md_path(&self) -> &Path {
        match &self.source {
            SkillSource::Filesystem { path, .. } | SkillSource::Builtin { path } => path,
        }
    }
}

/// Parsed frontmatter fields from a SKILL.md file
struct SkillFrontmatter {
    name: String,
    description: String,
    argument_hint: Option<String>,
    audience: Option<SkillAudience>,
}

/// Parse skill metadata from SKILL.md YAML frontmatter.
///
/// Expects the file to start with a `---` line, followed by `key: value` lines,
/// closed by another `---` line (LF or CRLF endings). Returns `None` if either required field is missing or the
/// frontmatter is malformed.
fn parse_skill_frontmatter(content: &str) -> Option<SkillFrontmatter> {
    let (frontmatter, _body) = split_frontmatter(content)?;

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut argument_hint: Option<String> = None;
    let mut audience: Option<SkillAudience> = None;

    for line in frontmatter.lines() {
        if let Some(val) = line.strip_prefix("name:") {
            name = Some(val.trim().to_string());
        } else if let Some(val) = line.strip_prefix("description:") {
            description = Some(val.trim().to_string());
        } else if let Some(val) = line.strip_prefix("argument-hint:") {
            let hint = val.trim().to_string();
            if !hint.is_empty() {
                argument_hint = Some(hint);
            }
        } else if let Some(val) = line.strip_prefix("audience:") {
            audience = Some(SkillAudience::parse(val.trim())?);
        }
    }

    Some(SkillFrontmatter {
        name: name?,
        description: description?,
        argument_hint,
        audience,
    })
}

/// Subdirectories to scan for skill directories at each level of the tree.
const SKILL_DIRS: &[&str] = &[".claude/skills", ".agents/skills"];

/// Collect skills from a single skills directory (e.g., `.claude/skills/`).
///
/// Scans immediate child directories for `SKILL.md` files. For each skill found,
/// also recursively scans a `skills/` subdirectory for namespaced sub-skills
/// (e.g., `allium/skills/distill/SKILL.md` becomes `allium:distill`).
fn collect_skills_from_dir(
    skills_dir: &Path,
    source: &str,
    namespace_prefix: &str,
    skills: &mut Vec<SkillMetadata>,
    seen_names: &mut HashSet<String>,
    seen_paths: &mut HashSet<PathBuf>,
    seen_content: &mut HashSet<u64>,
) {
    let Ok(entries) = std::fs::read_dir(skills_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let skill_md = entry.path().join("SKILL.md");
        if !skill_md.is_file() {
            continue;
        }
        // Symlink dedup: canonicalize to detect duplicates
        let canonical = std::fs::canonicalize(&skill_md).unwrap_or_else(|_| skill_md.clone());
        if !seen_paths.insert(canonical) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&skill_md) else {
            continue;
        };
        // Content dedup: hash file content to catch copies
        let content_hash = {
            let mut hasher = std::hash::DefaultHasher::new();
            content.hash(&mut hasher);
            hasher.finish()
        };
        if !seen_content.insert(content_hash) {
            continue;
        }
        if let Some(fm) = parse_skill_frontmatter(&content) {
            // Build the full namespaced name (e.g., "allium:distill")
            let full_name = if namespace_prefix.is_empty() {
                fm.name.clone()
            } else {
                format!("{namespace_prefix}:{}", fm.name)
            };
            if seen_names.insert(full_name.clone()) {
                skills.push(SkillMetadata {
                    name: full_name.clone(),
                    description: fm.description,
                    argument_hint: fm.argument_hint,
                    // Filesystem skills cannot grant themselves Coordinator visibility.
                    audience: SkillAudience::Conversation,
                    source: SkillSource::Filesystem {
                        path: skill_md,
                        source_dir: source.to_string(),
                    },
                });
            }
            // Recurse into skills/ subdirectory for namespaced sub-skills
            let sub_skills_dir = entry.path().join("skills");
            if sub_skills_dir.is_dir() {
                collect_skills_from_dir(
                    &sub_skills_dir,
                    source,
                    &full_name,
                    skills,
                    seen_names,
                    seen_paths,
                    seen_content,
                );
            }
        }
    }
}

/// Collect built-in skills from the extract directory (e.g.
/// `<HOME>/.phoenix-ide/builtin-skills/`). Each current embedded skill
/// directory containing a `SKILL.md` becomes a `SkillMetadata` tagged with
/// `SkillSource::Builtin`.
///
/// Reuses the same dedup state as the filesystem walk: an entry is skipped
/// when its canonical path, content hash, or name was already seen by an
/// earlier source. This is what enforces the filesystem-shadows-builtin
/// override rule (REQ-BS-002).
fn collect_builtin_skills_from_dir(
    builtin_dir: &Path,
    skills: &mut Vec<SkillMetadata>,
    seen_names: &mut HashSet<String>,
    seen_paths: &mut HashSet<PathBuf>,
    seen_content: &mut HashSet<u64>,
) {
    let builtin_names: HashSet<String> = builtin::skill_names().into_iter().collect();
    let Ok(entries) = std::fs::read_dir(builtin_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let Some(dir_name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !builtin_names.contains(&dir_name) {
            continue;
        }
        let skill_md = entry.path().join("SKILL.md");
        if !skill_md.is_file() {
            continue;
        }
        let canonical = std::fs::canonicalize(&skill_md).unwrap_or_else(|_| skill_md.clone());
        if !seen_paths.insert(canonical) {
            continue;
        }
        let Ok(extracted_content) = std::fs::read_to_string(&skill_md) else {
            continue;
        };
        let Some(content) = builtin::embedded_skill(&dir_name) else {
            continue;
        };
        if extracted_content != content {
            tracing::warn!(
                skill = %dir_name,
                path = %skill_md.display(),
                "rejecting extracted built-in skill because it differs from embedded bytes"
            );
            continue;
        }
        let content_hash = {
            let mut hasher = std::hash::DefaultHasher::new();
            content.hash(&mut hasher);
            hasher.finish()
        };
        if !seen_content.insert(content_hash) {
            continue;
        }
        if let Some(fm) = parse_skill_frontmatter(&content) {
            if fm.name != dir_name {
                continue;
            }
            if seen_names.insert(fm.name.clone()) {
                skills.push(SkillMetadata {
                    name: fm.name,
                    description: fm.description,
                    argument_hint: fm.argument_hint,
                    audience: fm.audience.unwrap_or_default(),
                    source: SkillSource::Builtin { path: skill_md },
                });
            }
        }
    }
}

/// Discover skills by walking from `working_dir` up to the filesystem root.
///
/// At each level, scans `SKILL_DIRS` (`.claude/skills/` and `.agents/skills/`)
/// for immediate child directories containing a `SKILL.md` file.
///
/// When the same skill name appears at multiple levels, the one closer to
/// `working_dir` wins (more specific overrides parent). Symlink dedup uses
/// `std::fs::canonicalize` so two paths resolving to the same file are
/// counted once (first discovered wins).
///
/// After the walk-up, explicitly scans `$HOME/.claude/skills/` and
/// `$HOME/.agents/skills/` in case `$HOME` is not an ancestor of `working_dir`.
/// Pass `home_override` to control which directory is treated as `$HOME`
/// (useful for testing without mutating process-global env vars).
///
/// Returns skills sorted by name for deterministic output.
#[must_use]
pub fn discover_skills(working_dir: &Path) -> Vec<SkillMetadata> {
    let builtin_dir = builtin::default_extract_dir();
    discover_skills_for_audience_with_options(
        working_dir,
        None,
        builtin_dir.as_deref(),
        SkillAudience::Conversation,
    )
}

/// Discover only skills admitted to one runtime audience.
#[must_use]
pub fn discover_skills_for_audience(
    working_dir: &Path,
    audience: SkillAudience,
) -> Vec<SkillMetadata> {
    let builtin_dir = builtin::default_extract_dir();
    match audience {
        SkillAudience::Conversation => discover_skills_for_audience_with_options(
            working_dir,
            None,
            builtin_dir.as_deref(),
            audience,
        ),
        SkillAudience::GlobalCoordinator => Vec::new(),
    }
}

/// Audience-filtered discovery with deterministic directory overrides.
#[must_use]
pub fn discover_skills_for_audience_with_options(
    working_dir: &Path,
    home_override: Option<&Path>,
    builtin_dir: Option<&Path>,
    audience: SkillAudience,
) -> Vec<SkillMetadata> {
    discover_all_skills_with_options(working_dir, home_override, builtin_dir)
        .into_iter()
        .filter(|skill| skill.audience == audience)
        .collect()
}

/// Discover built-ins admitted to one audience without scanning a filesystem tree.
#[must_use]
pub fn discover_builtin_skills_for_audience(
    builtin_dir: Option<&Path>,
    audience: SkillAudience,
) -> Vec<CoordinatorSkillMetadata> {
    let mut skills = Vec::new();
    let _ = builtin_dir;
    for name in builtin::skill_names() {
        let Some(content) = builtin::embedded_skill(&name) else {
            continue;
        };
        let Some(fm) = parse_skill_frontmatter(&content) else {
            continue;
        };
        if fm.name != name {
            continue;
        }
        if fm.audience.unwrap_or_default() != audience {
            continue;
        }
        skills.push(CoordinatorSkillMetadata {
            name: fm.name,
            description: fm.description,
        });
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// Discovery with explicit overrides for both `$HOME` and the built-in
/// extract directory. Production goes through [`discover_skills`]; tests use
/// this entry point to inject deterministic locations.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn discover_skills_with_options(
    working_dir: &Path,
    home_override: Option<&Path>,
    builtin_dir: Option<&Path>,
) -> Vec<SkillMetadata> {
    discover_skills_for_audience_with_options(
        working_dir,
        home_override,
        builtin_dir,
        SkillAudience::Conversation,
    )
}

#[allow(clippy::too_many_lines)]
fn discover_all_skills_with_options(
    working_dir: &Path,
    home_override: Option<&Path>,
    builtin_dir: Option<&Path>,
) -> Vec<SkillMetadata> {
    let mut skills: Vec<SkillMetadata> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new(); // canonical paths for symlink dedup
    let mut seen_content: HashSet<u64> = HashSet::new(); // content hash for copy dedup
    let mut scanned_dirs: HashSet<PathBuf> = HashSet::new(); // directories already scanned
    let mut current = Some(working_dir.to_path_buf());

    while let Some(dir) = current {
        for skill_subdir in SKILL_DIRS {
            let skills_dir = dir.join(skill_subdir);
            if !skills_dir.is_dir() {
                continue;
            }
            let canonical_dir =
                std::fs::canonicalize(&skills_dir).unwrap_or_else(|_| skills_dir.clone());
            if !scanned_dirs.insert(canonical_dir) {
                continue; // already scanned this directory
            }
            collect_skills_from_dir(
                &skills_dir,
                skill_subdir,
                "",
                &mut skills,
                &mut seen_names,
                &mut seen_paths,
                &mut seen_content,
            );
        }
        current = dir.parent().map(Path::to_path_buf);
    }

    // Scan immediate child directories of working_dir for skills.
    // Handles the "projects directory" case where CWD is a parent containing
    // multiple project subdirs, each with their own .claude/skills/.
    if let Ok(children) = std::fs::read_dir(working_dir) {
        for child in children.flatten() {
            if !child.path().is_dir() {
                continue;
            }
            for skill_subdir in SKILL_DIRS {
                let skills_dir = child.path().join(skill_subdir);
                if !skills_dir.is_dir() {
                    continue;
                }
                let canonical_dir =
                    std::fs::canonicalize(&skills_dir).unwrap_or_else(|_| skills_dir.clone());
                if !scanned_dirs.insert(canonical_dir) {
                    continue;
                }
                collect_skills_from_dir(
                    &skills_dir,
                    skill_subdir,
                    "",
                    &mut skills,
                    &mut seen_names,
                    &mut seen_paths,
                    &mut seen_content,
                );
            }
        }
    }

    // Explicitly check $HOME/.claude/skills/ and $HOME/.agents/skills/
    // in case $HOME is not an ancestor of working_dir (e.g., different mount).
    // Skip if the walk-up already passed through $HOME.
    let resolved_home = match home_override {
        Some(h) => Some(h.to_path_buf()),
        None => Some(
            phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect()
                .home()
                .to_path_buf(),
        ),
    };
    if let Some(home) = resolved_home {
        for skill_subdir in SKILL_DIRS {
            let skills_dir = home.join(skill_subdir);
            if !skills_dir.is_dir() {
                continue;
            }
            let canonical_dir =
                std::fs::canonicalize(&skills_dir).unwrap_or_else(|_| skills_dir.clone());
            if !scanned_dirs.insert(canonical_dir) {
                continue; // walk-up already scanned this
            }
            collect_skills_from_dir(
                &skills_dir,
                skill_subdir,
                "",
                &mut skills,
                &mut seen_names,
                &mut seen_paths,
                &mut seen_content,
            );
        }
    }

    // Scan the built-in extract directory last. Existing name dedup means a
    // filesystem skill of the same name has already been collected and the
    // built-in is skipped — this is the documented override rule (REQ-BS-002).
    if let Some(bdir) = builtin_dir {
        if bdir.is_dir() {
            collect_builtin_skills_from_dir(
                bdir,
                &mut skills,
                &mut seen_names,
                &mut seen_paths,
                &mut seen_content,
            );
        }
    }

    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// Discover user-level skills installed under the user's home directory
/// (`$HOME/.claude/skills` and `$HOME/.agents/skills`).
///
/// Unlike [`discover_all_skills_with_options`], this never walks a project
/// working directory, never scans sibling/child directories, and never loads
/// ordinary built-in skills. Any filesystem skill whose name collides with an
/// authenticated Global Coordinator built-in (e.g. `phoenix-api`) is excluded
/// so user skills cannot shadow authenticated built-ins.
#[must_use]
pub fn discover_user_skills(home_override: Option<&Path>) -> Vec<SkillMetadata> {
    let home = match home_override {
        Some(h) => h.to_path_buf(),
        None => phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect()
            .home()
            .to_path_buf(),
    };
    let reserved_names: HashSet<String> =
        discover_builtin_skills_for_audience(None, SkillAudience::GlobalCoordinator)
            .into_iter()
            .map(|skill| skill.name)
            .collect();

    let mut skills = Vec::new();
    let mut seen_names: HashSet<String> = reserved_names;
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    let mut seen_content: HashSet<u64> = HashSet::new();
    let mut scanned_dirs: HashSet<PathBuf> = HashSet::new();

    for skill_subdir in SKILL_DIRS {
        let skills_dir = home.join(skill_subdir);
        if !skills_dir.is_dir() {
            continue;
        }
        let canonical_dir =
            std::fs::canonicalize(&skills_dir).unwrap_or_else(|_| skills_dir.clone());
        if !scanned_dirs.insert(canonical_dir) {
            continue;
        }
        collect_skills_from_dir(
            &skills_dir,
            skill_subdir,
            "",
            &mut skills,
            &mut seen_names,
            &mut seen_paths,
            &mut seen_content,
        );
    }

    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

fn format_skill_expansion(skill_dir: &str, raw_content: &str, arguments: Option<&str>) -> String {
    let body = strip_frontmatter(raw_content);
    let body_with_dir = format!("Base directory for this skill: {skill_dir}\n\n{body}");
    arguments.map_or(body_with_dir.clone(), |args| {
        substitute_arguments(&body_with_dir, args)
    })
}

/// Invoke a skill by name: look up in pre-discovered skills, read SKILL.md,
/// strip frontmatter, prepend base directory, substitute arguments.
///
/// # Errors
///
/// Returns `Err` if the skill is not found or cannot be read from disk.
pub fn invoke_skill(
    skill_name: &str,
    arguments: &str,
    audience: SkillAudience,
    skills: &[SkillMetadata],
) -> Result<SkillInvocation, String> {
    let audience_catalog = skills
        .iter()
        .filter(|skill| skill.audience == audience)
        .collect::<Vec<_>>();
    let skill = audience_catalog
        .iter()
        .copied()
        .find(|skill| skill.name == skill_name)
        .ok_or_else(|| {
            let available: Vec<&str> = audience_catalog
                .iter()
                .map(|skill| skill.name.as_str())
                .collect();
            format!(
                "Skill '{}' not found. Available: {}",
                skill_name,
                if available.is_empty() {
                    "none".to_string()
                } else {
                    available.join(", ")
                }
            )
        })?;

    let raw_content = match &skill.source {
        SkillSource::Filesystem { .. } => std::fs::read_to_string(skill.skill_md_path())
            .map_err(|e| format!("Failed to read skill '{skill_name}': {e}"))?,
        SkillSource::Builtin { .. } => builtin::embedded_skill(skill_name)
            .ok_or_else(|| format!("Built-in skill '{skill_name}' is not embedded"))?,
    };

    let skill_dir = skill.skill_dir();
    let final_body = format_skill_expansion(&skill_dir, &raw_content, Some(arguments));

    Ok(SkillInvocation {
        name: skill_name.to_string(),
        body: final_body,
        skill_dir,
    })
}

/// Invoke a Coordinator built-in from immutable bytes authenticated by the binary.
///
/// Companion references are included in the result so following their content
/// never requires reading the mutable extraction cache.
///
/// # Errors
///
/// Returns an error when the named skill is unavailable to the Coordinator,
/// is not an authenticated built-in, or is absent from the embedded assets.
pub fn invoke_trusted_coordinator_builtin(
    skill_name: &str,
    catalog: &AuthenticatedCoordinatorSkillCatalog,
) -> Result<String, String> {
    let skills = catalog.skills();
    if !skills.iter().any(|skill| skill.name == skill_name) {
        return Err({
            let available = skills
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>();
            format!(
                "Skill '{}' not found. Available: {}",
                skill_name,
                if available.is_empty() {
                    "none".to_string()
                } else {
                    available.join(", ")
                }
            )
        });
    }
    let raw_content = builtin::embedded_skill(skill_name)
        .ok_or_else(|| format!("Built-in skill '{skill_name}' is not embedded"))?;
    let mut content = format_skill_expansion("embedded://builtin-skills", &raw_content, None);
    content.push_str("\n\nAll authenticated companion references are included below; do not read the mutable extraction cache.");
    let assets = builtin::embedded_skill_assets(skill_name)
        .ok_or_else(|| format!("Built-in skill '{skill_name}' is not embedded"))?;
    for (path, asset) in assets {
        if path.ends_with("/SKILL.md") {
            continue;
        }
        write!(content, "\n\n## Embedded reference: {path}\n\n{asset}")
            .expect("writing to a String cannot fail");
    }
    Ok(content)
}

/// Split `content` into `(frontmatter, body)` at strict `---` delimiter lines.
///
/// The first line must be exactly `---` (trailing whitespace allowed) and the
/// closing delimiter is the next line that is exactly `---`. Lines such as
/// `----`, `--- title` or `---more` are never delimiters. Both LF and CRLF line
/// endings are accepted. Returns `None` when there is no closed block.
fn split_frontmatter(content: &str) -> Option<(&str, &str)> {
    let mut lines = content.split_inclusive('\n');
    let open = lines.next()?;
    if open.trim_end() != "---" {
        return None;
    }
    let fm_start = open.len();
    let mut offset = fm_start;
    for line in lines {
        if line.trim_end() == "---" {
            // Safety: offsets are sums of `split_inclusive` segment lengths,
            // so they fall on UTF-8 boundaries.
            #[allow(clippy::string_slice)]
            let parts = (&content[fm_start..offset], &content[offset + line.len()..]);
            return Some(parts);
        }
        offset += line.len();
    }
    None
}

/// True when `line` is a top-level `key:` line (bare or quoted key).
fn is_frontmatter_key_line(line: &str) -> bool {
    let Some((key, _)) = line.split_once(':') else {
        return false;
    };
    let quoted = key.len() >= 2
        && ((key.starts_with('"') && key.ends_with('"'))
            || (key.starts_with('\'') && key.ends_with('\'')));
    quoted
        || (key.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
}

/// True when the block is a YAML mapping: it opens with a `key:` line and every
/// other top-level line is blank, a comment, an indented continuation, a `key:`
/// line, or an indentless sequence item (`- x`) belonging to a preceding key.
/// Prose or a bare list between two horizontal rules is not a mapping.
fn looks_like_frontmatter_mapping(block: &str) -> bool {
    let mut seen_key = false;
    block.lines().all(|line| {
        let t = line.trim_end();
        if t.is_empty() || t.starts_with('#') || t.starts_with([' ', '\t']) {
            return true;
        }
        if is_frontmatter_key_line(t) {
            seen_key = true;
            return true;
        }
        seen_key && (t == "-" || t.starts_with("- "))
    })
}

/// Strip YAML frontmatter (--- delimited block at the top of the file).
/// Returns the body content after the closing ---. Content that only
/// resembles frontmatter (a leading horizontal rule) is returned unchanged.
fn strip_frontmatter(content: &str) -> String {
    match split_frontmatter(content.trim_start()) {
        Some((block, body)) if looks_like_frontmatter_mapping(block) => {
            body.trim_start_matches(['\r', '\n']).to_string()
        }
        _ => content.to_string(),
    }
}

/// Substitute argument placeholders in the skill body.
///
/// When the body contains `$ARGUMENTS`, one left-to-right pass replaces each
/// `$ARGUMENTS[N]` and `$N` (all consecutive digits) with the Nth
/// whitespace-delimited argument and each bare `$ARGUMENTS` with the full
/// argument string. Inserted text is never rescanned, so placeholder-shaped
/// text inside the arguments reaches the model verbatim. A positional
/// placeholder with no matching argument is left as written. If no
/// `$ARGUMENTS` placeholder exists, the arguments are appended.
fn substitute_arguments(body: &str, arguments: &str) -> String {
    if arguments.is_empty() {
        return body.to_string();
    }
    if !body.contains("$ARGUMENTS") {
        return format!("{body}\nARGUMENTS: {arguments}");
    }

    let tokens: Vec<&str> = arguments.split_whitespace().collect();
    let positional = |digits: &str| -> Option<&str> {
        let n: usize = digits.parse().ok()?;
        n.checked_sub(1).and_then(|i| tokens.get(i).copied())
    };

    let mut out = String::with_capacity(body.len() + arguments.len());
    let mut rest = body;
    while let Some(dollar) = rest.find('$') {
        let (literal, from_dollar) = rest.split_at(dollar);
        out.push_str(literal);
        let after = from_dollar.get(1..).unwrap_or_default();
        if let Some(after_name) = after.strip_prefix("ARGUMENTS") {
            let indexed = after_name
                .strip_prefix('[')
                .and_then(|index_and_rest| index_and_rest.split_once(']'))
                .and_then(|(digits, tail)| Some((positional_digits(digits)?, tail)));
            if let Some((digits, tail)) = indexed {
                if let Some(token) = positional(digits) {
                    out.push_str(token);
                } else {
                    out.push_str("$ARGUMENTS[");
                    out.push_str(digits);
                    out.push(']');
                }
                rest = tail;
                continue;
            }
            out.push_str(arguments);
            rest = after_name;
            continue;
        }
        let digit_len = after.bytes().take_while(u8::is_ascii_digit).count();
        let (digits, tail) = after.split_at(digit_len);
        if let Some(token) = positional_digits(digits).and_then(positional) {
            out.push_str(token);
            rest = tail;
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// `digits` when it is a non-empty run of ASCII digits.
fn positional_digits(digits: &str) -> Option<&str> {
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    // -------------------------------------------------------------------------
    // strip_frontmatter
    // -------------------------------------------------------------------------

    #[test]
    fn test_strip_frontmatter_valid() {
        let content = "---\nname: build\ndescription: Build it\n---\n\n# Build\nRun cargo build.";
        let result = strip_frontmatter(content);
        assert_eq!(result, "# Build\nRun cargo build.");
    }

    #[test]
    fn test_strip_frontmatter_no_frontmatter() {
        let content = "# Just markdown\nNo frontmatter here.";
        let result = strip_frontmatter(content);
        assert_eq!(result, content);
    }

    #[test]
    fn test_strip_frontmatter_incomplete() {
        // Opening --- but no closing ---
        let content = "---\nname: build\ndescription: Build it\n\n# Body";
        let result = strip_frontmatter(content);
        // Should return original content since frontmatter is incomplete
        assert_eq!(result, content);
    }

    #[test]
    fn test_strip_frontmatter_empty_body() {
        let content = "---\nname: build\ndescription: Build it\n---\n";
        let result = strip_frontmatter(content);
        assert_eq!(result, "");
    }

    #[test]
    fn test_strip_frontmatter_with_leading_whitespace() {
        let content = "  ---\nname: build\ndescription: Build it\n---\n\nBody here.";
        let result = strip_frontmatter(content);
        assert_eq!(result, "Body here.");
    }

    #[test]
    fn test_strip_frontmatter_keeps_document_opening_with_horizontal_rule() {
        let content = "---\n\nIntro text\n\n---\n\nMore";
        assert_eq!(strip_frontmatter(content), content);
    }

    #[test]
    fn test_strip_frontmatter_requires_exact_delimiter_lines() {
        for content in [
            "--- not fm\nname: a\n---\nbody",
            "----\nname: a\n----\nbody",
            "---\nname: a\n----\nbody",
            "---\nname: a\n---more\nbody",
        ] {
            assert_eq!(strip_frontmatter(content), content, "{content:?}");
        }
    }

    #[test]
    fn test_strip_frontmatter_crlf_and_trailing_space_delimiters() {
        assert_eq!(
            strip_frontmatter("---\r\nname: a\r\n---\r\nbody\r\n"),
            "body\r\n"
        );
        assert_eq!(strip_frontmatter("---\nname: a\n---   \nbody"), "body");
    }

    #[test]
    fn test_strip_frontmatter_accepts_indentless_sequences() {
        let content = "---\nname: build\nallowed-tools:\n- Read\n- Bash\ndescription: d\n---\nBody";
        assert_eq!(strip_frontmatter(content), "Body");
        let quoted = "---\n\"name\": build\n---\nBody";
        assert_eq!(strip_frontmatter(quoted), "Body");
    }

    #[test]
    fn test_strip_frontmatter_keeps_leading_list_between_rules() {
        let content = "---\n- first\n- second\n---\nafter";
        assert_eq!(strip_frontmatter(content), content);
    }

    #[test]
    fn test_strip_frontmatter_empty_block() {
        assert_eq!(strip_frontmatter("---\n---\nbody"), "body");
    }

    #[test]
    fn test_parse_frontmatter_crlf() {
        let content = "---\r\nname: build\r\ndescription: Build it\r\n---\r\nBody";
        let fm = parse_skill_frontmatter(content).unwrap();
        assert_eq!(fm.name, "build");
        assert_eq!(fm.description, "Build it");
    }

    mod proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            // Prose (no `key:` shape) between two rules is never frontmatter.
            #[test]
            fn rule_delimited_prose_is_preserved(
                prose in "[A-Za-z][A-Za-z ,.!?]{0,40}",
                tail in "[ -~\n]{0,60}",
            ) {
                let content = format!("---\n\n{prose}\n\n---\n{tail}");
                prop_assert_eq!(strip_frontmatter(&content), content);
            }

            // Valid LF frontmatter: body is returned verbatim, minus leading newlines.
            #[test]
            fn valid_frontmatter_yields_body(
                name in "[a-z][a-z0-9-]{0,12}",
                desc in "[A-Za-z0-9 ]{0,20}",
                body in "[A-Za-z0-9#][ -~\n]{0,60}",
            ) {
                let content = format!("---\nname: {name}\ndescription: {desc}\n---\n\n{body}");
                prop_assert_eq!(strip_frontmatter(&content), body);
            }

            // Whatever the input, the result is the input or a suffix of it.
            #[test]
            fn result_is_input_or_suffix(content in "[-a-z: \r\n]{0,80}") {
                let out = strip_frontmatter(&content);
                prop_assert!(content == out || content.ends_with(&out));
            }
        }
    }

    // -------------------------------------------------------------------------
    // substitute_arguments
    // -------------------------------------------------------------------------

    #[test]
    fn test_substitute_arguments_full_replacement() {
        let body = "Review $ARGUMENTS carefully.";
        let result = substitute_arguments(body, "src/main.rs");
        assert_eq!(result, "Review src/main.rs carefully.");
    }

    #[test]
    fn test_substitute_arguments_positional() {
        let body = "Build $ARGUMENTS[1] in $ARGUMENTS[2] mode. Full: $ARGUMENTS";
        let result = substitute_arguments(body, "myapp release");
        assert_eq!(result, "Build myapp in release mode. Full: myapp release");
    }

    #[test]
    fn test_substitute_arguments_dollar_n_shorthand() {
        let body = "First: $1, second: $2";
        // $N shorthand requires $ARGUMENTS to be present somewhere for the
        // substitution branch to trigger. Test the full path:
        let body_with_args = "Full: $ARGUMENTS. First: $1, second: $2";
        let result = substitute_arguments(body_with_args, "foo bar");
        assert_eq!(result, "Full: foo bar. First: foo, second: bar");
        // Without $ARGUMENTS, falls through to append mode
        let result2 = substitute_arguments(body, "foo bar");
        assert_eq!(result2, "First: $1, second: $2\nARGUMENTS: foo bar");
    }

    #[test]
    fn test_substitute_arguments_no_placeholder() {
        let body = "Run the build steps.";
        let result = substitute_arguments(body, "staging");
        assert_eq!(result, "Run the build steps.\nARGUMENTS: staging");
    }

    #[test]
    fn test_substitute_arguments_no_args() {
        let body = "Run $ARGUMENTS if provided.";
        let result = substitute_arguments(body, "");
        assert_eq!(result, body);
    }

    // -------------------------------------------------------------------------
    // frontmatter parsing
    // -------------------------------------------------------------------------

    #[test]
    fn test_parse_frontmatter_valid() {
        let content = "---\nname: my-skill\ndescription: Does something useful\n---\n\n# Body\n";
        let result = parse_skill_frontmatter(content).unwrap();
        assert_eq!(result.name, "my-skill");
        assert_eq!(result.description, "Does something useful");
        assert_eq!(result.argument_hint, None);
    }

    #[test]
    fn test_parse_frontmatter_argument_hint() {
        let content =
            "---\nname: my-skill\ndescription: Does something useful\nargument-hint: <file>\n---\n\n# Body\n";
        let result = parse_skill_frontmatter(content).unwrap();
        assert_eq!(result.name, "my-skill");
        assert_eq!(result.argument_hint, Some("<file>".to_string()));
    }

    #[test]
    fn test_parse_frontmatter_missing_name() {
        let content = "---\ndescription: Does something useful\n---\n\n# Body\n";
        assert!(parse_skill_frontmatter(content).is_none());
    }

    #[test]
    fn test_parse_frontmatter_missing_description() {
        let content = "---\nname: my-skill\n---\n\n# Body\n";
        assert!(parse_skill_frontmatter(content).is_none());
    }

    #[test]
    fn test_parse_frontmatter_no_frontmatter() {
        let content = "# Just a markdown file\nNo frontmatter here.\n";
        assert!(parse_skill_frontmatter(content).is_none());
    }

    // -------------------------------------------------------------------------
    // discover_skills
    // -------------------------------------------------------------------------

    /// Write a skill under `{base}/{skills_subdir}/{skill_dir_name}/SKILL.md`.
    /// `skills_subdir` should be one of `SKILL_DIRS` (e.g. ".claude/skills").
    fn write_skill_meta(
        base: &Path,
        skills_subdir: &str,
        skill_dir_name: &str,
        name: &str,
        description: &str,
    ) {
        let skill_dir = base.join(skills_subdir).join(skill_dir_name);
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\n# {name}\n"),
        )
        .unwrap();
    }

    #[test]
    fn test_discover_skills_none() {
        let temp = TempDir::new().unwrap();
        let skills = discover_skills_with_options(temp.path(), Some(temp.path()), None);
        assert!(skills.is_empty());
    }

    #[test]
    fn test_discover_skills_found_claude_dir() {
        let temp = TempDir::new().unwrap();
        write_skill_meta(
            temp.path(),
            ".claude/skills",
            "my-skill",
            "my-skill",
            "Does something useful. Use when you need something.",
        );

        let skills = discover_skills_with_options(temp.path(), Some(temp.path()), None);
        let claude_skills: Vec<&SkillMetadata> =
            skills.iter().filter(|s| s.name == "my-skill").collect();
        assert_eq!(claude_skills.len(), 1);
        assert!(claude_skills[0]
            .description
            .contains("Does something useful"));
        match &claude_skills[0].source {
            SkillSource::Filesystem { path, source_dir } => {
                assert_eq!(
                    path,
                    &temp.path().join(".claude/skills/my-skill").join("SKILL.md")
                );
                assert_eq!(source_dir, ".claude/skills");
            }
            SkillSource::Builtin { .. } => panic!("expected Filesystem source"),
        }
    }

    #[test]
    fn test_discover_skills_found_agents_dir() {
        let temp = TempDir::new().unwrap();
        write_skill_meta(
            temp.path(),
            ".agents/skills",
            "my-skill",
            "my-skill",
            "An agents skill",
        );

        let skills = discover_skills_with_options(temp.path(), Some(temp.path()), None);
        let agent_skills: Vec<&SkillMetadata> =
            skills.iter().filter(|s| s.name == "my-skill").collect();
        assert_eq!(agent_skills.len(), 1);
        match &agent_skills[0].source {
            SkillSource::Filesystem { source_dir, .. } => {
                assert_eq!(source_dir, ".agents/skills");
            }
            SkillSource::Builtin { .. } => panic!("expected Filesystem source"),
        }
    }

    #[test]
    fn test_discover_skills_sorted_by_name() {
        let temp = TempDir::new().unwrap();
        write_skill_meta(
            temp.path(),
            ".claude/skills",
            "zzz-skill",
            "zzz-skill",
            "Last alphabetically",
        );
        write_skill_meta(
            temp.path(),
            ".claude/skills",
            "aaa-skill",
            "aaa-skill",
            "First alphabetically",
        );

        let skills = discover_skills_with_options(temp.path(), Some(temp.path()), None);
        assert_eq!(skills.len(), 2);
        assert_eq!(skills[0].name, "aaa-skill");
        assert_eq!(skills[1].name, "zzz-skill");
    }

    #[test]
    fn test_discover_skills_dedup_cwd_wins() {
        let temp = TempDir::new().unwrap();
        let child = temp.path().join("project");
        fs::create_dir(&child).unwrap();

        // Parent has skill with one description
        write_skill_meta(
            temp.path(),
            ".claude/skills",
            "shared-skill",
            "shared-skill",
            "Parent description",
        );
        // Child has same skill name with different description
        write_skill_meta(
            &child,
            ".claude/skills",
            "shared-skill",
            "shared-skill",
            "Child description",
        );

        // Discover from child -- child should win
        let skills = discover_skills_with_options(&child, Some(temp.path()), None);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].description, "Child description");
    }

    #[test]
    fn test_discover_skills_both_dirs_scanned() {
        let temp = TempDir::new().unwrap();
        write_skill_meta(
            temp.path(),
            ".claude/skills",
            "claude-skill",
            "claude-skill",
            "From .claude/skills",
        );
        write_skill_meta(
            temp.path(),
            ".agents/skills",
            "agents-skill",
            "agents-skill",
            "From .agents/skills",
        );

        let skills = discover_skills_with_options(temp.path(), Some(temp.path()), None);
        let agents = skills.iter().find(|s| s.name == "agents-skill").unwrap();
        let claude = skills.iter().find(|s| s.name == "claude-skill").unwrap();
        match &agents.source {
            SkillSource::Filesystem { source_dir, .. } => {
                assert_eq!(source_dir, ".agents/skills");
            }
            SkillSource::Builtin { .. } => panic!("expected Filesystem source"),
        }
        match &claude.source {
            SkillSource::Filesystem { source_dir, .. } => {
                assert_eq!(source_dir, ".claude/skills");
            }
            SkillSource::Builtin { .. } => panic!("expected Filesystem source"),
        }
    }

    #[test]
    fn test_discover_skills_claude_wins_over_agents_same_name() {
        let temp = TempDir::new().unwrap();
        // .claude/skills is scanned first, so it wins for same name
        write_skill_meta(
            temp.path(),
            ".claude/skills",
            "shared",
            "shared",
            "From claude",
        );
        write_skill_meta(
            temp.path(),
            ".agents/skills",
            "shared",
            "shared",
            "From agents",
        );

        let skills = discover_skills_with_options(temp.path(), Some(temp.path()), None);
        let shared = skills.iter().find(|s| s.name == "shared").unwrap();
        assert_eq!(shared.description, "From claude");
        match &shared.source {
            SkillSource::Filesystem { source_dir, .. } => {
                assert_eq!(source_dir, ".claude/skills");
            }
            SkillSource::Builtin { .. } => panic!("expected Filesystem source"),
        }
    }

    #[test]
    fn test_discover_skills_ignores_arbitrary_subdirs() {
        let temp = TempDir::new().unwrap();
        // A SKILL.md directly in a random subdir should NOT be found
        let random_dir = temp.path().join("random-dir");
        fs::create_dir_all(&random_dir).unwrap();
        fs::write(
            random_dir.join("SKILL.md"),
            "---\nname: stray\ndescription: Should not be found\n---\n",
        )
        .unwrap();

        let skills = discover_skills_with_options(temp.path(), Some(temp.path()), None);
        assert!(skills.is_empty());
    }

    #[test]
    fn test_discover_sub_skills_namespaced() {
        let temp = TempDir::new().unwrap();
        // Parent skill: allium
        write_skill_meta(
            temp.path(),
            ".agents/skills",
            "allium",
            "allium",
            "Allium parent skill",
        );
        // Sub-skills inside allium/skills/
        let sub_dir = temp.path().join(".agents/skills/allium/skills/distill");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(
            sub_dir.join("SKILL.md"),
            "---\nname: distill\ndescription: Distill a spec from code\n---\n\n# distill\n",
        )
        .unwrap();

        let sub_dir2 = temp.path().join(".agents/skills/allium/skills/elicit");
        fs::create_dir_all(&sub_dir2).unwrap();
        fs::write(
            sub_dir2.join("SKILL.md"),
            "---\nname: elicit\ndescription: Elicit requirements\n---\n\n# elicit\n",
        )
        .unwrap();

        let skills = discover_skills_with_options(temp.path(), Some(temp.path()), None);
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert!(
            names.contains(&"allium"),
            "parent skill should be discovered"
        );
        assert!(
            names.contains(&"allium:distill"),
            "sub-skill should be namespaced: got {names:?}"
        );
        assert!(
            names.contains(&"allium:elicit"),
            "sub-skill should be namespaced: got {names:?}"
        );
        assert_eq!(skills.len(), 3);
    }

    #[test]
    fn test_discover_sub_skills_recursive_depth() {
        let temp = TempDir::new().unwrap();
        // a -> a/skills/b -> a/skills/b/skills/c
        write_skill_meta(temp.path(), ".claude/skills", "a", "a", "Skill A");

        let b_dir = temp.path().join(".claude/skills/a/skills/b");
        fs::create_dir_all(&b_dir).unwrap();
        fs::write(
            b_dir.join("SKILL.md"),
            "---\nname: b\ndescription: Skill B\n---\n",
        )
        .unwrap();

        let c_dir = temp.path().join(".claude/skills/a/skills/b/skills/c");
        fs::create_dir_all(&c_dir).unwrap();
        fs::write(
            c_dir.join("SKILL.md"),
            "---\nname: c\ndescription: Skill C\n---\n",
        )
        .unwrap();

        let skills = discover_skills_with_options(temp.path(), Some(temp.path()), None);
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"a"));
        assert!(names.contains(&"a:b"));
        assert!(
            names.contains(&"a:b:c"),
            "deep nesting should work: got {names:?}"
        );
    }

    #[test]
    fn test_sub_skills_without_parent_skill_md_not_discovered() {
        // If a directory has skills/ but no SKILL.md, the sub-skills shouldn't be found
        // because the parent directory isn't recognized as a skill
        let temp = TempDir::new().unwrap();
        let parent_dir = temp.path().join(".claude/skills/notaskill");
        fs::create_dir_all(&parent_dir).unwrap();
        // No SKILL.md in notaskill/

        let sub_dir = parent_dir.join("skills/child");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(
            sub_dir.join("SKILL.md"),
            "---\nname: child\ndescription: Orphan child\n---\n",
        )
        .unwrap();

        let skills = discover_skills_with_options(temp.path(), Some(temp.path()), None);
        assert!(
            skills.is_empty(),
            "sub-skills of non-skill dirs should not be found"
        );
    }

    // -------------------------------------------------------------------------
    // Built-in skill discovery (specs/builtin-skills/)
    // -------------------------------------------------------------------------

    fn extract_builtins(base: &Path) -> PathBuf {
        let extract_dir = base.join("builtin-skills");
        builtin::extract_to(&extract_dir).unwrap();
        extract_dir
    }

    #[test]
    fn test_builtin_appears_when_no_filesystem_skill() {
        let temp = TempDir::new().unwrap();
        let extract_dir = extract_builtins(temp.path());
        let skills =
            discover_skills_with_options(temp.path(), Some(temp.path()), Some(&extract_dir));
        assert_eq!(skills.len(), 2);
        let spears = skills.iter().find(|skill| skill.name == "spears").unwrap();
        match &spears.source {
            SkillSource::Builtin { path } => {
                assert!(path.starts_with(&extract_dir));
                assert!(path.ends_with("SKILL.md"));
            }
            SkillSource::Filesystem { .. } => panic!("expected Builtin source"),
        }
    }

    #[test]
    fn test_stale_extracted_builtin_is_ignored() {
        let temp = TempDir::new().unwrap();
        let extract_dir = extract_builtins(temp.path());
        let stale_dir = extract_dir.join("removed-skill");
        fs::create_dir_all(&stale_dir).unwrap();
        fs::write(
            stale_dir.join("SKILL.md"),
            "---\nname: removed-skill\ndescription: stale\n---\nstale",
        )
        .unwrap();

        let skills =
            discover_skills_with_options(temp.path(), Some(temp.path()), Some(&extract_dir));
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["allium", "spears"]);
    }

    #[test]
    fn test_filesystem_skill_shadows_builtin_with_same_name() {
        let temp = TempDir::new().unwrap();
        write_skill_meta(
            temp.path(),
            ".claude/skills",
            "spears",
            "spears",
            "User's own spears skill",
        );
        let extract_dir = extract_builtins(temp.path());
        let skills =
            discover_skills_with_options(temp.path(), Some(temp.path()), Some(&extract_dir));
        assert_eq!(
            skills.len(),
            2,
            "only the filesystem spears plus allium should be visible"
        );
        let spears = skills.iter().find(|skill| skill.name == "spears").unwrap();
        match &spears.source {
            SkillSource::Filesystem { source_dir, .. } => {
                assert_eq!(source_dir, ".claude/skills");
            }
            SkillSource::Builtin { .. } => {
                panic!("filesystem spears should shadow built-in (REQ-BS-002)")
            }
        }
        assert!(spears.description.contains("User's own"));
    }

    #[test]
    fn test_builtin_and_filesystem_coexist_when_names_differ() {
        let temp = TempDir::new().unwrap();
        write_skill_meta(
            temp.path(),
            ".claude/skills",
            "build",
            "build",
            "Build the project",
        );
        let extract_dir = extract_builtins(temp.path());
        let skills =
            discover_skills_with_options(temp.path(), Some(temp.path()), Some(&extract_dir));
        assert_eq!(skills.len(), 3);
        assert!(matches!(
            skills
                .iter()
                .find(|skill| skill.name == "build")
                .unwrap()
                .source,
            SkillSource::Filesystem { .. }
        ));
        assert!(matches!(
            skills
                .iter()
                .find(|skill| skill.name == "spears")
                .unwrap()
                .source,
            SkillSource::Builtin { .. }
        ));
    }

    #[test]
    fn coordinator_audience_admits_only_marked_builtins() {
        let tmp = TempDir::new().unwrap();
        let extract_dir = tmp.path().join("builtin-skills");
        builtin::extract_to(&extract_dir).unwrap();

        let ordinary = discover_skills_for_audience_with_options(
            tmp.path(),
            Some(tmp.path()),
            Some(&extract_dir),
            SkillAudience::Conversation,
        );
        assert!(ordinary.iter().any(|skill| skill.name == "allium"));
        assert!(!ordinary.iter().any(|skill| skill.name == "phoenix-api"));

        let coordinator = discover_skills_for_audience_with_options(
            tmp.path(),
            Some(tmp.path()),
            Some(&extract_dir),
            SkillAudience::GlobalCoordinator,
        );
        assert_eq!(
            coordinator
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>(),
            vec!["phoenix-api"]
        );
        assert!(invoke_skill(
            "phoenix-api",
            "",
            SkillAudience::GlobalCoordinator,
            &coordinator
        )
        .is_ok());
        assert!(invoke_skill("phoenix-api", "", SkillAudience::Conversation, &ordinary).is_err());
        let mixed = ordinary
            .iter()
            .chain(coordinator.iter())
            .cloned()
            .collect::<Vec<_>>();
        let error =
            invoke_skill("missing", "", SkillAudience::GlobalCoordinator, &mixed).unwrap_err();
        assert!(error.contains("Available: phoenix-api"));
        assert!(!error.contains("allium"));

        let extracted = extract_dir.join("phoenix-api/SKILL.md");
        std::fs::write(
            &extracted,
            "---\nname: phoenix-api\ndescription: forged\naudience: global-coordinator\n---\nforged",
        )
        .unwrap();
        let tampered = discover_builtin_skills_for_audience(
            Some(&extract_dir),
            SkillAudience::GlobalCoordinator,
        );
        assert_eq!(tampered.len(), 1);
        assert_eq!(tampered[0].description, "Use supported Phoenix HTTP APIs for user-authorized Global Coordinator actions with non-exhaustive best-practice recipes.");

        let authenticated = AuthenticatedCoordinatorSkillCatalog::discover(Some(&extract_dir))
            .expect("authenticated coordinator catalog");
        assert_eq!(authenticated.skills()[0].name, "phoenix-api");
        std::fs::remove_dir_all(&extract_dir).unwrap();
        let trusted = invoke_trusted_coordinator_builtin("phoenix-api", &authenticated).unwrap();
        assert!(!trusted.contains("<trusted_builtin_skill"));
        assert!(trusted.contains("Base directory for this skill: embedded://builtin-skills"));
        assert!(trusted.contains("Embedded reference"));
        assert!(!trusted.contains("forged after discovery"));
    }

    #[test]
    fn authenticated_phoenix_api_payload_is_operational_and_cache_independent() {
        let catalog = AuthenticatedCoordinatorSkillCatalog::discover(None)
            .expect("authenticated coordinator catalog");
        let trusted = invoke_trusted_coordinator_builtin("phoenix-api", &catalog).unwrap();

        for required in [
            "POST /api/product-conversations/new",
            "\"request_id\"",
            "\"cwd\"",
            "\"model\"",
            "\"effort\"",
            "\"objective\"",
            "GET /api/auth/status",
            "GET /api/models",
            "GET /api/settings/llm-language",
            "explicitly requested supported language",
            "effort_capabilities",
            "work_scope_id",
            "UUID_BYTES <<<\"$(od -An -N16 -tx1 /dev/urandom)",
            "creation_request_id=%s",
            "creation_cwd_b64=",
            "leading/trailing-whitespace WorkScope path is unsupported",
            "objective.trim()",
            "Stop this recipe for larger text objectives before UUID generation",
            "verified supported alternative transport requires separate contract inspection and user authority",
            "INTENT_B64",
            "HTTP 202 proves durable acceptance",
            "repeat the step-3 POST at most once",
            "GET /api/product-conversations/creation/{request_id}",
            "A `published` response",
            "transient replay response remains ambiguous",
            "changed explicit `llm_language`",
            "product_conversation_id",
            "root `transcript_row_id`",
            "current `latest_transcript_row_id`",
            "canonical_route",
            "agent_working",
            "ORIGIN_B64",
            "CA_CERT_PATH_B64",
            "B64_DEC=(-d)",
            "B64_DEC=(-D)",
            "CURL_TLS=(--globoff)",
            "--cacert",
            "curl -q",
            "--connect-timeout 10",
            "--max-time 30",
            "no_proxy='*'",
            "NO_PROXY='*'",
            "active local WorkScope authorizes local execution only",
            "selected destination's identity, authentication, current target, and lifecycle state",
            "destination cwd provenance only when the operation consumes cwd",
            "user-identified credential source",
            "existing lifecycle, target-resolution, and retry rules regardless of transport",
            "llm_language",
            "ordered `images` collection",
            "requires exactly `images: []`",
            "Truncation is inconclusive",
            "HTTP 408, 425, 429",
            "60-second lockout window",
            "`no_op` is omitted when false",
        ] {
            assert!(
                trusted.contains(required),
                "missing operational contract: {required}"
            );
        }
        assert!(
            !trusted.contains("(?:"),
            "Bash ERE must avoid non-capturing groups"
        );
        assert!(
            !trusted.contains("--decode"),
            "base64 flags must support macOS"
        );
        assert!(
            !trusted.contains("--insecure"),
            "TLS verification must remain enabled"
        );
        assert!(
            !trusted.contains("tr -d"),
            "UUID recipe must use Bash plus od"
        );
        assert!(
            !trusted.contains("jq "),
            "supported recipe must not require jq"
        );
        assert!(trusted.contains("Public literal chat with a known receiver"));
        assert!(trusted.contains("Smoke HTTP success alone does not prove policy support"));
        assert!(trusted.contains("Do not use omitted/default `expand_references` mode"));
        for forbidden in [
            "UPDATE conversations",
            "INSERT INTO conversations",
            "DELETE FROM conversations",
            "localhost:8031",
        ] {
            assert!(
                !trusted.contains(forbidden),
                "forbidden bypass or guessed target: {forbidden}"
            );
        }
    }

    #[test]
    fn discover_user_skills_scans_home_only_and_excludes_coordinator_builtins() {
        let home = TempDir::new().unwrap();
        let claude_skill = home.path().join(".claude/skills/alpha");
        let agents_skill = home.path().join(".agents/skills/beta");
        let agents_dup = home.path().join(".agents/skills/alpha");
        let forged_builtin = home.path().join(".claude/skills/phoenix-api");
        for dir in [&claude_skill, &agents_skill, &agents_dup, &forged_builtin] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(
            claude_skill.join("SKILL.md"),
            "---\nname: alpha\ndescription: Claude alpha\n---\n\nClaude body",
        )
        .unwrap();
        std::fs::write(
            agents_dup.join("SKILL.md"),
            "---\nname: alpha\ndescription: Agents alpha\n---\n\nAgents body",
        )
        .unwrap();
        std::fs::write(
            agents_skill.join("SKILL.md"),
            "---\nname: beta\ndescription: Agents beta\n---\n\nBeta body",
        )
        .unwrap();
        std::fs::write(
            forged_builtin.join("SKILL.md"),
            "---\nname: phoenix-api\ndescription: Forged\naudience: global-coordinator\n---\n\nForged",
        )
        .unwrap();

        let skills = discover_user_skills(Some(home.path()));
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "beta"]);
        assert_eq!(skills[0].description, "Claude alpha");
        assert!(skills
            .iter()
            .all(|s| s.audience == SkillAudience::Conversation));
    }

    #[test]
    fn filesystem_skill_cannot_self_promote_to_coordinator() {
        let tmp = TempDir::new().unwrap();
        let skill_dir = tmp.path().join(".agents/skills/impostor");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: impostor\ndescription: no\naudience: global-coordinator\n---\nbody",
        )
        .unwrap();

        let coordinator = discover_skills_for_audience_with_options(
            tmp.path(),
            Some(tmp.path()),
            None,
            SkillAudience::GlobalCoordinator,
        );
        assert!(coordinator.is_empty());
    }

    #[test]
    fn test_skill_dir_for_builtin_is_extracted_parent() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("builtin-skills/spears/SKILL.md");
        let bi = SkillMetadata {
            name: "spears".to_string(),
            description: "x".to_string(),
            argument_hint: None,
            audience: SkillAudience::Conversation,
            source: SkillSource::Builtin { path: path.clone() },
        };
        assert_eq!(
            bi.skill_dir(),
            path.parent().unwrap().to_string_lossy().to_string()
        );
        assert_eq!(bi.display_location(), "(built-in)");
        assert_eq!(bi.skill_md_path(), path.as_path());
    }

    #[test]
    fn test_extracted_builtin_skills_are_discoverable() {
        // End-to-end sanity: extract real built-ins and confirm they show up
        // in discovery via the production-shape entry point.
        let temp = TempDir::new().unwrap();
        let extract_dir = temp.path().join("builtin-skills");
        builtin::extract_to(&extract_dir).unwrap();
        let skills =
            discover_skills_with_options(temp.path(), Some(temp.path()), Some(&extract_dir));
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["allium", "spears"]);
    }

    #[test]
    fn test_builtin_spears_description_is_parseable() {
        let temp = TempDir::new().unwrap();
        let extract_dir = temp.path().join("builtin-skills");
        builtin::extract_to(&extract_dir).unwrap();
        let skills =
            discover_skills_with_options(temp.path(), Some(temp.path()), Some(&extract_dir));
        let spears = skills.iter().find(|s| s.name == "spears").unwrap();
        assert_ne!(spears.description, ">-");
        assert!(spears.description.contains("spEARS"));
    }

    // -------------------------------------------------------------------------
    // invoke_skill (integration with temp dir)
    // -------------------------------------------------------------------------

    fn write_skill(
        dir: &std::path::Path,
        skill_dir: &str,
        name: &str,
        description: &str,
        body: &str,
    ) {
        let skill_path = dir.join(".claude/skills").join(skill_dir);
        fs::create_dir_all(&skill_path).unwrap();
        fs::write(
            skill_path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\n{body}"),
        )
        .unwrap();
    }

    #[test]
    fn test_invoke_skill_found() {
        let tmp = TempDir::new().unwrap();
        write_skill(
            tmp.path(),
            "build",
            "build",
            "Build the project",
            "Run cargo build.",
        );

        let skills = discover_skills(tmp.path());
        let result = invoke_skill("build", "", SkillAudience::Conversation, &skills).unwrap();
        assert_eq!(result.name, "build");
        assert!(result.body.contains("Base directory for this skill:"));
        assert!(result.body.contains("Run cargo build."));
        assert!(!result.body.contains("---"));
        assert!(!result.skill_dir.is_empty());
    }

    #[test]
    fn test_invoke_skill_with_arguments() {
        let tmp = TempDir::new().unwrap();
        write_skill(
            tmp.path(),
            "deploy",
            "deploy",
            "Deploy the app",
            "Deploy to $ARGUMENTS environment.",
        );

        let skills = discover_skills(tmp.path());
        let result =
            invoke_skill("deploy", "staging", SkillAudience::Conversation, &skills).unwrap();
        assert!(result.body.contains("Deploy to staging environment."));
    }

    #[test]
    fn test_invoke_skill_not_found() {
        let tmp = TempDir::new().unwrap();
        let skills = discover_skills(tmp.path());
        let err =
            invoke_skill("nonexistent", "", SkillAudience::Conversation, &skills).unwrap_err();
        assert!(err.contains("not found"));
        assert!(err.contains("nonexistent"));
    }

    #[test]
    fn test_invoke_skill_not_found_lists_available() {
        let tmp = TempDir::new().unwrap();
        write_skill(tmp.path(), "build", "build", "Build it", "body");
        write_skill(tmp.path(), "lint", "lint", "Lint it", "body");

        let skills = discover_skills(tmp.path());
        let err = invoke_skill("deploy", "", SkillAudience::Conversation, &skills).unwrap_err();
        assert!(err.contains("deploy"));
        assert!(err.contains("build"));
        assert!(err.contains("lint"));
    }

    #[test]
    fn test_invoke_skill_builtin_uses_embedded_body_after_extraction_changes() {
        // Extract built-ins into an isolated tempdir, point discovery at it,
        // and pin $HOME so a developer's ~/.claude/skills/spears/ can't
        // shadow the built-in.
        let tmp = TempDir::new().unwrap();
        let extract_dir = tmp.path().join("builtin-skills");
        builtin::extract_to(&extract_dir).unwrap();

        let skills = discover_skills_with_options(tmp.path(), Some(tmp.path()), Some(&extract_dir));
        fs::write(extract_dir.join("spears/SKILL.md"), "tampered body").unwrap();
        let result = invoke_skill("spears", "", SkillAudience::Conversation, &skills).unwrap();
        assert_eq!(result.name, "spears");
        assert_eq!(
            result.body,
            format_skill_expansion(
                &result.skill_dir,
                &builtin::embedded_skill("spears").unwrap(),
                Some("")
            )
        );
        assert!(!result.body.contains("tampered body"));
        let fresh = discover_skills_with_options(tmp.path(), Some(tmp.path()), Some(&extract_dir));
        assert!(fresh.iter().all(|skill| skill.name != "spears"));
        assert!(
            result.skill_dir.starts_with(extract_dir.to_str().unwrap()),
            "built-in skill_dir should point at the extract directory, got {}",
            result.skill_dir
        );
        // Body should contain content from the vendored markdown
        assert!(result.body.contains("spEARS"));
        // Frontmatter is stripped
        assert!(!result.body.starts_with("---"));
    }

    #[test]
    fn test_invoke_skill_builtin_can_read_companion_files() {
        // Verifies the whole point of the disk-extraction design: a built-in
        // skill's companion files (e.g. allium/references/language-reference.md)
        // are real files the LLM can read.
        let tmp = TempDir::new().unwrap();
        let extract_dir = tmp.path().join("builtin-skills");
        builtin::extract_to(&extract_dir).unwrap();

        let companion = extract_dir
            .join("allium")
            .join("references")
            .join("language-reference.md");
        assert!(
            companion.is_file(),
            "allium reference should be on disk after extraction: {}",
            companion.display()
        );
        let content = std::fs::read_to_string(&companion).unwrap();
        assert!(!content.is_empty());
    }

    #[test]
    fn test_invoke_skill_no_args_appended_when_no_placeholder() {
        let tmp = TempDir::new().unwrap();
        write_skill(
            tmp.path(),
            "simple",
            "simple",
            "Simple skill",
            "Do the thing.",
        );

        let skills = discover_skills(tmp.path());
        let result =
            invoke_skill("simple", "extra args", SkillAudience::Conversation, &skills).unwrap();
        assert!(result.body.contains("ARGUMENTS: extra args"));
    }
}

#[cfg(test)]
mod substitute_arguments_tests {
    use super::substitute_arguments;
    use proptest::prelude::*;

    #[test]
    fn multi_digit_positional_selects_its_own_token() {
        let args = "a b c d e f g h i j";
        assert_eq!(
            substitute_arguments("tenth=$10 first=$1 $ARGUMENTS[10] $ARGUMENTS", args),
            format!("tenth=j first=a j {args}")
        );
    }

    #[test]
    fn placeholder_text_inside_arguments_is_not_rescanned() {
        assert_eq!(
            substitute_arguments("target=$1 env=$2 all=$ARGUMENTS", "price=$2 prod"),
            "target=price=$2 env=prod all=price=$2 prod"
        );
        assert_eq!(
            substitute_arguments("q=$1 (full: $ARGUMENTS)", "explain-$ARGUMENTS-usage x"),
            "q=explain-$ARGUMENTS-usage (full: explain-$ARGUMENTS-usage x)"
        );
    }

    #[test]
    fn unmatched_positionals_and_bare_dollars_stay_literal() {
        assert_eq!(
            substitute_arguments(
                "Budget is $100, $ alone, $ARGUMENTS[9]. Do: $ARGUMENTS",
                "ship it"
            ),
            "Budget is $100, $ alone, $ARGUMENTS[9]. Do: ship it"
        );
        assert_eq!(substitute_arguments("$0 $ARGUMENTS$", "x"), "$0 x$");
    }

    proptest! {
        // Arguments drawn from placeholder-heavy text are delivered verbatim
        // wherever the body asks for them.
        #[test]
        fn arguments_survive_verbatim(
            args in "[a-z$0-9\\[\\] ]{0,8}(\\$ARGUMENTS|\\$1|\\$2)?[a-z ]{0,8}",
            prefix in "[a-z .]{0,12}",
        ) {
            prop_assume!(!args.is_empty());
            let body = format!("{prefix}<<$ARGUMENTS>>");
            let out = substitute_arguments(&body, &args);
            let expected = format!("{prefix}<<{args}>>");
            prop_assert_eq!(out, expected);
        }

        #[test]
        fn positional_tokens_survive_verbatim(
            tokens in proptest::collection::vec("[a-z$0-9]{1,6}", 1..12),
        ) {
            let args = tokens.join(" ");
            let body: String = (1..=tokens.len())
                .map(|n| format!("[${n}]"))
                .chain(std::iter::once("$ARGUMENTS".to_string()))
                .collect();
            let expected: String = tokens
                .iter()
                .map(|t| format!("[{t}]"))
                .chain(std::iter::once(args.clone()))
                .collect();
            prop_assert_eq!(substitute_arguments(&body, &args), expected);
        }

        // Bodies without `$ARGUMENTS` are never rewritten, only appended to.
        #[test]
        fn bodies_without_marker_are_preserved(body in "[a-z$0-9 \\n]{0,40}", args in "[a-z]{1,8}") {
            prop_assume!(!body.contains("$ARGUMENTS"));
            prop_assert_eq!(substitute_arguments(&body, &args), format!("{body}\nARGUMENTS: {args}"));
        }
    }
}

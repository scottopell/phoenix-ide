#![allow(clippy::wildcard_enum_match_arm)]
//! Message expansion layer for inline references (REQ-IR-002 through REQ-IR-010)
//!
//! Resolves `/skill-name` tokens in user messages before they reach the LLM,
//! producing a `display_text` (stored in DB, shown in history) and an
//! `llm_text` (delivered to the model with the skill's instructions injected).
//!
//! `@` and `./` tokens are never expanded: they reach the model as literal text.

use crate::resolution_root::ResolutionRoot;
use crate::system_prompt::discover_skills;

/// The result of expanding a user message.
///
/// `display_text` is the original shorthand typed by the user — it is what gets
/// stored in the DB and shown in conversation history.  `llm_text` is the fully
/// resolved form delivered to the model.
#[derive(Debug, Clone)]
pub struct ExpandedMessage {
    /// Original user text — stored and displayed (REQ-IR-006)
    pub display_text: String,
    /// Fully resolved text delivered to the LLM (REQ-IR-006)
    pub llm_text: String,
    /// If the message triggered a skill invocation, this contains the details.
    /// The chat handler uses this to persist as `MessageContent::Skill` instead
    /// of `MessageContent::User`.
    pub skill_invocation: Option<crate::skills::SkillInvocation>,
}

/// Errors produced during expansion (REQ-IR-007)
#[derive(Debug, Clone, PartialEq)]
pub enum ExpansionError {
    /// Skill was found but invocation failed (e.g., file read error)
    SkillInvocationFailed { name: String, error: String },
}

impl std::fmt::Display for ExpansionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SkillInvocationFailed { name, error } => {
                write!(f, "Skill '{name}' failed: {error}")
            }
        }
    }
}

impl ExpansionError {
    /// Short machine-readable type string for the frontend
    pub fn error_type(&self) -> &'static str {
        match self {
            Self::SkillInvocationFailed { .. } => "skill_invocation_failed",
        }
    }

    /// The reference token that caused the error (`/skill-name`)
    pub fn reference(&self) -> String {
        match self {
            Self::SkillInvocationFailed { name, .. } => format!("/{name}"),
        }
    }
}

/// A reference found in user text (e.g., `@src/main.rs` or `/build`).
#[derive(Debug, Clone, PartialEq)]
struct InlineReference {
    /// The sigil character (`'@'`, `'/'`)
    sigil: char,
    /// The token after the sigil (e.g., `"src/main.rs"`, `"build"`)
    token: String,
    /// Byte range in the original text (sigil + token)
    span: std::ops::Range<usize>,
}

/// Sorted, non-overlapping byte ranges covering markdown code regions in
/// `text` — fenced code blocks, indented code blocks, and inline code spans.
/// Used by the tokenizer to skip sigils that fall inside code, so a pasted
/// `/path` inside a fence is never taken for a skill invocation.
///
/// Unclosed fences: `pulldown-cmark` auto-closes at EOF, which here means
/// the masked range extends to the end of `text` — conservative by design
/// (any sigil after an unterminated triple-backtick fence is treated as code,
/// not prose).
fn masked_code_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};

    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    let mut block_start: Option<usize> = None;

    for (event, range) in Parser::new(text).into_offset_iter() {
        match event {
            Event::Code(_) => ranges.push(range),
            Event::Start(Tag::CodeBlock(_)) => {
                if block_start.is_none() {
                    block_start = Some(range.start);
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(start) = block_start.take() {
                    ranges.push(start..range.end);
                }
            }
            _ => {}
        }
    }

    ranges.sort_by_key(|r| r.start);
    let mut merged: Vec<std::ops::Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = merged.last_mut() {
            if r.start <= last.end {
                last.end = last.end.max(r.end);
                continue;
            }
        }
        merged.push(r);
    }
    merged
}

/// Returns `true` if byte position `pos` falls inside any of the
/// (sorted, non-overlapping) `ranges`. O(log n).
fn position_in_ranges(pos: usize, ranges: &[std::ops::Range<usize>]) -> bool {
    ranges
        .binary_search_by(|r| {
            if pos < r.start {
                std::cmp::Ordering::Greater
            } else if pos >= r.end {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Scan `text` for inline references. A reference is a sigil character followed by
/// a non-empty token (runs until whitespace or end of string).
///
/// The sigil must be at the start of the text or preceded by whitespace.
/// This prevents matching email addresses (`user@domain`), embedded paths
/// (`foo/bar` when `/` is a sigil), etc.
///
/// Sigils inside markdown code regions (fenced, indented, inline backticks)
/// are skipped — see `masked_code_ranges`. Invariant: `NoExpansionInsideCode`
/// in `specs/inline-references/inline-references.allium`.
fn tokenize_references(text: &str, sigils: &[char]) -> Vec<InlineReference> {
    let masked = masked_code_ranges(text);
    let mut refs = Vec::new();

    for (i, ch) in text.char_indices() {
        if !sigils.contains(&ch) {
            continue;
        }

        // Must be at start of text or preceded by whitespace.
        if i > 0 {
            // Safety: `i` is from `char_indices()` on `text`, so it is a valid
            // char boundary. Slicing `text[..i]` is safe.
            #[allow(clippy::string_slice)]
            let prev_char = text[..i].chars().next_back().unwrap_or(ch);
            if !prev_char.is_whitespace() {
                continue;
            }
        }

        if position_in_ranges(i, &masked) {
            continue;
        }

        // Collect the token after the sigil.
        let token_start = i + ch.len_utf8();
        let mut token_end = token_start;
        // Safety: `token_start` is `i + ch.len_utf8()` where `i` is from
        // `char_indices()` on `text` and `ch` is the char at that index, so
        // `token_start` is a valid UTF-8 boundary. `token_end` is computed
        // from `char_indices()` on the same `text` slice.
        #[allow(clippy::string_slice)]
        for (j, c) in text[token_start..].char_indices() {
            if c.is_whitespace() {
                break;
            }
            token_end = token_start + j + c.len_utf8();
        }

        // Safety: `token_start` and `token_end` are from `char_indices()` on `text`.
        #[allow(clippy::string_slice)]
        let token = &text[token_start..token_end];
        if !token.is_empty() {
            refs.push(InlineReference {
                sigil: ch,
                token: token.to_string(),
                span: i..token_end,
            });
        }
    }

    refs
}

/// Expand a `/skill-name` invocation in `text` against user-level home skills
/// (`$HOME/.claude/skills` and `$HOME/.agents/skills`). Used for Ember so the
/// user can invoke personal skills with `/skill-name` without exposing project
/// directories or built-in skills.
pub fn expand_user_skills(
    text: &str,
    home_override: Option<&std::path::Path>,
) -> Result<ExpandedMessage, ExpansionError> {
    expand_with_lazy_skills(text, || crate::skills::discover_user_skills(home_override))
}

/// Expand a `/skill-name` invocation in `text` against `root`.
///
/// When the first unmasked `/` token names a conversation skill discovered
/// under `root`, the skill's instructions (with the remaining text as
/// arguments) replace the message for the model. Otherwise the text is
/// delivered unchanged.
pub fn expand(text: &str, root: &ResolutionRoot) -> Result<ExpandedMessage, ExpansionError> {
    expand_with_lazy_skills(text, || discover_skills(root.dir()))
}

fn expand_with_lazy_skills(
    text: &str,
    discover: impl FnOnce() -> Vec<crate::skills::SkillMetadata>,
) -> Result<ExpandedMessage, ExpansionError> {
    let refs = tokenize_references(text, &['/']);

    if let Some(skill_ref) = refs.first() {
        let skills = discover();
        if skills.iter().any(|skill| {
            skill.name == skill_ref.token
                && skill.audience == crate::skills::SkillAudience::Conversation
        }) {
            // Safety: `skill_ref.span.end` is produced by the tokenizer from
            // `char_indices()` on `text`, so it is always a valid UTF-8
            // boundary.
            #[allow(clippy::string_slice)]
            let arguments = text[skill_ref.span.end..].trim_start();
            return match crate::skills::invoke_skill(
                &skill_ref.token,
                arguments,
                crate::skills::SkillAudience::Conversation,
                &skills,
            ) {
                Ok(invocation) => Ok(ExpandedMessage {
                    display_text: text.to_string(),
                    llm_text: invocation.body.clone(),
                    skill_invocation: Some(invocation),
                }),
                Err(e) => Err(ExpansionError::SkillInvocationFailed {
                    name: skill_ref.token.clone(),
                    error: e,
                }),
            };
        }
    }

    Ok(ExpandedMessage {
        display_text: text.to_string(),
        llm_text: text.to_string(),
        skill_invocation: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    /// Wrap a temp dir as a working-directory resolution root for tests.
    fn root(dir: &Path) -> ResolutionRoot {
        ResolutionRoot::working_dir(dir)
    }

    fn make_tmp() -> TempDir {
        TempDir::new().unwrap()
    }

    // -------------------------------------------------------------------------
    // tokenize_references — @ sigil
    // -------------------------------------------------------------------------

    #[test]
    fn test_expand_skips_skill_discovery_without_slash_reference() {
        let mut discovered = false;
        let expanded = expand_with_lazy_skills("plain message with `inline /code` only", || {
            discovered = true;
            Vec::new()
        })
        .unwrap();
        assert!(!discovered);
        assert_eq!(
            expanded.display_text,
            "plain message with `inline /code` only"
        );
        assert_eq!(expanded.llm_text, expanded.display_text);
        assert!(expanded.skill_invocation.is_none());
    }

    #[test]
    fn test_tokenize_no_refs() {
        assert!(tokenize_references("hello world", &['@']).is_empty());
    }

    #[test]
    fn test_tokenize_single_at_ref() {
        let refs = tokenize_references("look at @src/main.rs please", &['@']);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].sigil, '@');
        assert_eq!(refs[0].token, "src/main.rs");
    }

    #[test]
    fn test_tokenize_multiple_at_refs() {
        let refs = tokenize_references("@a.rs and @b.rs", &['@']);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].token, "a.rs");
        assert_eq!(refs[1].token, "b.rs");
    }

    #[test]
    fn test_tokenize_bare_at_ignored() {
        // `@` with no following token is not a reference
        let refs = tokenize_references("send @ me", &['@']);
        assert!(refs.is_empty());
    }

    #[test]
    fn test_tokenize_at_ref_at_end_of_string() {
        let refs = tokenize_references("see @foo.rs", &['@']);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].token, "foo.rs");
    }

    #[test]
    fn test_tokenize_email_not_treated_as_ref() {
        // @ embedded in an email address should not be treated as a file reference
        let refs = tokenize_references("contact user@example.com for help", &['@']);
        assert!(
            refs.is_empty(),
            "email @ should not be a reference: {refs:?}"
        );
    }

    #[test]
    fn test_tokenize_at_ref_after_newline() {
        // @ at start of a new line (preceded by \n) is a valid reference
        let refs = tokenize_references("check this:\n@src/main.rs", &['@']);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].token, "src/main.rs");
    }

    // -------------------------------------------------------------------------
    // tokenize_references — markdown code masking (NoExpansionInsideCode)
    // -------------------------------------------------------------------------

    #[test]
    fn test_masked_code_ranges_empty_string() {
        assert!(masked_code_ranges("").is_empty());
    }

    #[test]
    fn test_masked_code_ranges_no_code() {
        assert!(masked_code_ranges("plain prose with no code at all").is_empty());
    }

    #[test]
    fn test_masked_code_ranges_inline_backticks() {
        let text = "see `@foo.rs` here";
        let ranges = masked_code_ranges(text);
        assert_eq!(ranges.len(), 1);
        // Range covers the inline-code span (backtick-bounded). Just assert
        // the @ sigil falls inside it; pulldown-cmark may or may not include
        // the backticks themselves.
        let at_pos = text.find('@').unwrap();
        assert!(position_in_ranges(at_pos, &ranges));
    }

    #[test]
    fn test_masked_code_ranges_fenced_block() {
        let text = "look:\n```\npanic at @src/main.rs:42\n```\nthanks";
        let ranges = masked_code_ranges(text);
        assert_eq!(ranges.len(), 1);
        let at_pos = text.find('@').unwrap();
        assert!(position_in_ranges(at_pos, &ranges));
        // Sigil after the closing fence is NOT in the masked range.
        let trailing_at_pos = text.find("thanks").unwrap();
        assert!(!position_in_ranges(trailing_at_pos, &ranges));
    }

    #[test]
    fn test_masked_code_ranges_indented_block() {
        // Four-space indent triggers an indented code block. Need a blank line
        // before for pulldown-cmark to recognize it.
        let text = "Here is code:\n\n    @src/main.rs is broken\n\ndone";
        let ranges = masked_code_ranges(text);
        assert!(!ranges.is_empty(), "indented block should produce a range");
        let at_pos = text.find('@').unwrap();
        assert!(position_in_ranges(at_pos, &ranges));
    }

    #[test]
    fn test_tokenize_skips_sigil_in_fenced_block() {
        let text = "trace:\n```\n@src/main.rs:42\n```";
        let refs = tokenize_references(text, &['@']);
        assert!(
            refs.is_empty(),
            "@ inside fenced block should not tokenize: {refs:?}"
        );
    }

    #[test]
    fn test_tokenize_skips_sigil_in_inline_code() {
        // Already works by accident via the whitespace-boundary rule (the
        // char before @ is a backtick, not whitespace), but masking now
        // covers it explicitly. This is regression coverage.
        let text = "use `@foo.rs` here";
        let refs = tokenize_references(text, &['@']);
        assert!(refs.is_empty(), "@ inside inline code should not tokenize");
    }

    #[test]
    fn test_tokenize_skips_sigil_in_indented_block() {
        let text = "trace:\n\n    @src/main.rs:42\n\ndone";
        let refs = tokenize_references(text, &['@']);
        assert!(
            refs.is_empty(),
            "@ inside indented code should not tokenize: {refs:?}"
        );
    }

    #[test]
    fn test_tokenize_sigil_after_code_block_still_expands() {
        let text = "```\n@inside.rs\n```\n@after.rs is real";
        let refs = tokenize_references(text, &['@']);
        assert_eq!(refs.len(), 1, "only the @after.rs should tokenize");
        assert_eq!(refs[0].token, "after.rs");
    }

    #[test]
    fn test_tokenize_sigil_before_code_block_still_expands() {
        let text = "@before.rs is real\n```\n@inside.rs\n```";
        let refs = tokenize_references(text, &['@']);
        assert_eq!(refs.len(), 1, "only the @before.rs should tokenize");
        assert_eq!(refs[0].token, "before.rs");
    }

    #[test]
    fn test_tokenize_mixed_inside_and_outside_code() {
        let text = "see @real.rs first\n```\n@fake.rs\n```\nand @final.rs";
        let refs = tokenize_references(text, &['@']);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].token, "real.rs");
        assert_eq!(refs[1].token, "final.rs");
    }

    #[test]
    fn test_tokenize_unclosed_fence_masks_to_eof() {
        // pulldown-cmark auto-closes unclosed fences at EOF — every sigil
        // after the opener is masked. Conservative; safer than letting the
        // parser misinterpret what the user "really meant."
        let text = "starting code:\n```\n@trace.rs:42\nmore @other.rs after";
        let refs = tokenize_references(text, &['@']);
        assert!(
            refs.is_empty(),
            "everything after unclosed fence should be masked: {refs:?}"
        );
    }

    #[test]
    fn test_tokenize_no_code_no_change_in_behavior() {
        // Regression: masking must not affect tokenization of plain prose.
        let text = "look at @src/main.rs and @lib/foo.ts";
        let refs = tokenize_references(text, &['@']);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].token, "src/main.rs");
        assert_eq!(refs[1].token, "lib/foo.ts");
    }

    #[test]
    fn test_tokenize_skill_in_fenced_block_skipped() {
        // Same masking applies to / sigil. Skill resolver fails gently for
        // unknown names anyway, but masking prevents the lookup entirely.
        let text = "logs:\n```\n/build failed\n```";
        let refs = tokenize_references(text, &['/']);
        assert!(refs.is_empty());
    }

    // -------------------------------------------------------------------------
    // expand — success path
    // -------------------------------------------------------------------------

    #[test]
    fn test_expand_no_refs_passthrough() {
        let tmp = make_tmp();
        let result = expand("hello world", &root(tmp.path())).unwrap();
        assert_eq!(result.display_text, "hello world");
        assert_eq!(result.llm_text, "hello world");
        assert!(result.skill_invocation.is_none());
    }

    #[test]
    fn test_expand_at_file_reference_is_literal() {
        // `@path` names an existing text file, yet nothing is read or inlined.
        let tmp = make_tmp();
        fs::write(tmp.path().join("hello.txt"), "SECRET-CONTENTS").unwrap();
        fs::create_dir_all(tmp.path().join("src")).unwrap();
        fs::write(tmp.path().join("src/main.rs"), "fn main() {}").unwrap();

        for input in [
            "check @hello.txt please",
            "@hello.txt and @src/main.rs and @hello.txt",
            "missing @nope/missing.rs is fine",
        ] {
            let result = expand(input, &root(tmp.path())).unwrap();
            assert_eq!(result.display_text, input);
            assert_eq!(result.llm_text, input);
            assert!(result.skill_invocation.is_none());
        }
    }

    #[test]
    fn test_expand_binary_at_reference_is_literal() {
        let tmp = make_tmp();
        fs::write(tmp.path().join("bin.txt"), b"hello\x00world").unwrap();
        let result = expand("check @bin.txt", &root(tmp.path())).unwrap();
        assert_eq!(result.llm_text, "check @bin.txt");
    }

    #[test]
    fn test_error_type_and_reference() {
        let err = ExpansionError::SkillInvocationFailed {
            name: "my-skill".to_string(),
            error: "read failed".to_string(),
        };
        assert_eq!(err.error_type(), "skill_invocation_failed");
        assert_eq!(err.reference(), "/my-skill");
    }

    // -------------------------------------------------------------------------
    // Skill helpers
    // -------------------------------------------------------------------------

    fn write_skill(dir: &Path, skill_dir: &str, name: &str, description: &str, body: &str) {
        let skill_path = dir.join(".claude/skills").join(skill_dir);
        fs::create_dir_all(&skill_path).unwrap();
        fs::write(
            skill_path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\n{body}"),
        )
        .unwrap();
    }

    // -------------------------------------------------------------------------
    // tokenize_references — / sigil
    // -------------------------------------------------------------------------

    #[test]
    fn test_tokenize_slash_at_start() {
        let refs = tokenize_references("/review src/main.rs", &['/']);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].sigil, '/');
        assert_eq!(refs[0].token, "review");
    }

    #[test]
    fn test_tokenize_slash_mid_message() {
        let refs = tokenize_references("use /build to compile", &['/']);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].sigil, '/');
        assert_eq!(refs[0].token, "build");
    }

    #[test]
    fn test_tokenize_no_slash() {
        let refs = tokenize_references("hello world", &['/']);
        assert!(refs.is_empty());
    }

    #[test]
    fn test_tokenize_bare_slash() {
        // "/" at end-of-string has no token after it
        let refs = tokenize_references("/", &['/']);
        assert!(refs.is_empty());
    }

    #[test]
    fn test_tokenize_slash_not_preceded_by_whitespace() {
        // `/build` embedded in a word (e.g. "foo/build") should not match
        let refs = tokenize_references("foo/build bar", &['/']);
        assert!(refs.is_empty());
    }

    // -------------------------------------------------------------------------
    // tokenize_references — mixed sigils
    // -------------------------------------------------------------------------

    #[test]
    fn test_tokenize_mixed_sigils() {
        let refs = tokenize_references("use /build on @src/main.rs", &['/', '@']);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].sigil, '/');
        assert_eq!(refs[0].token, "build");
        assert_eq!(refs[1].sigil, '@');
        assert_eq!(refs[1].token, "src/main.rs");
    }

    #[test]
    fn test_tokenize_span_correctness() {
        let text = "look at @foo.rs please";
        let refs = tokenize_references(text, &['@']);
        assert_eq!(refs.len(), 1);
        // Safety: span indices come from the tokenizer which operates on `text`.
        #[allow(clippy::string_slice)]
        let spanned = &text[refs[0].span.clone()];
        assert_eq!(spanned, "@foo.rs");
    }

    // -------------------------------------------------------------------------
    // expand with skills (REQ-IR-002, REQ-IR-003)
    // -------------------------------------------------------------------------

    #[test]
    fn test_expand_skill_prefix_only() {
        let tmp = make_tmp();
        write_skill(
            tmp.path(),
            "writing-style",
            "writing-style",
            "Apply writing style",
            "Write in a formal tone.",
        );

        let result = expand("/writing-style", &root(tmp.path())).unwrap();
        assert_eq!(result.display_text, "/writing-style");
        assert!(result.llm_text.contains("Write in a formal tone."));
        // No text after the token — arguments is empty, so append fallback does not fire
        assert!(!result.llm_text.contains("ARGUMENTS:"));
        // Skill invocation is populated
        let invocation = result.skill_invocation.as_ref().unwrap();
        assert_eq!(invocation.name, "writing-style");
        assert!(invocation.body.contains("Write in a formal tone."));
    }

    #[test]
    fn test_expand_skill_with_arguments_placeholder() {
        let tmp = make_tmp();
        write_skill(
            tmp.path(),
            "review",
            "review",
            "Code review skill",
            "Please review $ARGUMENTS carefully.",
        );

        let result = expand("/review src/main.rs", &root(tmp.path())).unwrap();
        assert_eq!(result.display_text, "/review src/main.rs");
        // $ARGUMENTS is replaced with only the text after the skill token
        assert!(result
            .llm_text
            .contains("Please review src/main.rs carefully."));
        let invocation = result.skill_invocation.as_ref().unwrap();
        assert_eq!(invocation.name, "review");
    }

    #[test]
    fn test_expand_skill_with_arguments_no_placeholder_appends() {
        let tmp = make_tmp();
        write_skill(
            tmp.path(),
            "deploy",
            "deploy",
            "Deploy skill",
            "Run the deployment steps.",
        );

        let result = expand("/deploy staging", &root(tmp.path())).unwrap();
        assert_eq!(result.display_text, "/deploy staging");
        assert!(result.llm_text.contains("Run the deployment steps."));
        // Only the text after the skill token is appended as ARGUMENTS
        assert!(result.llm_text.contains("ARGUMENTS: staging"));
    }

    #[test]
    fn test_expand_skill_mid_message() {
        let tmp = make_tmp();
        write_skill(
            tmp.path(),
            "build",
            "build",
            "Build skill",
            "Run the build steps.",
        );

        let result = expand("use /build to compile", &root(tmp.path())).unwrap();
        assert_eq!(result.display_text, "use /build to compile");
        assert!(result.llm_text.contains("Run the build steps."));
        assert!(result.llm_text.contains("ARGUMENTS: to compile"));
    }

    #[test]
    fn test_expand_skill_mid_message_with_placeholder() {
        let tmp = make_tmp();
        write_skill(
            tmp.path(),
            "review",
            "review",
            "Code review skill",
            "Please review $ARGUMENTS carefully.",
        );

        let result = expand("use /review to check this PR", &root(tmp.path())).unwrap();
        assert_eq!(result.display_text, "use /review to check this PR");
        assert!(result
            .llm_text
            .contains("Please review to check this PR carefully."));
    }

    #[test]
    fn test_expand_file_path_not_skill() {
        // /usr/bin/ls should not trigger skill expansion
        let tmp = make_tmp();
        let result = expand("run /usr/bin/ls please", &root(tmp.path())).unwrap();
        assert_eq!(result.display_text, "run /usr/bin/ls please");
        assert_eq!(result.llm_text, "run /usr/bin/ls please");
    }

    #[test]
    fn test_expand_skill_not_found_error() {
        let tmp = make_tmp();
        // With no skills defined, /nonexistent should pass through as plain text
        // (tokenizer finds it but expand validates against known skills)
        let result = expand("/nonexistent", &root(tmp.path())).unwrap();
        assert_eq!(result.llm_text, "/nonexistent");
    }

    #[test]
    fn test_expand_skill_not_found_lists_available() {
        let tmp = make_tmp();
        write_skill(tmp.path(), "foo-skill", "foo", "Foo skill", "Foo body.");

        // /missing is not a known skill, so it passes through as plain text
        let result = expand("/missing", &root(tmp.path())).unwrap();
        assert_eq!(result.llm_text, "/missing");
    }

    #[test]
    fn test_expand_skill_display_text_is_original() {
        let tmp = make_tmp();
        write_skill(tmp.path(), "ws", "ws", "Writing style", "Be concise.");

        let result = expand("/ws help with email", &root(tmp.path())).unwrap();
        assert_eq!(result.display_text, "/ws help with email");
    }

    #[test]
    fn test_non_slash_message_unchanged() {
        let tmp = make_tmp();
        let result = expand("hello world", &root(tmp.path())).unwrap();
        assert_eq!(result.display_text, "hello world");
        assert_eq!(result.llm_text, "hello world");
        assert!(result.skill_invocation.is_none());
    }
}

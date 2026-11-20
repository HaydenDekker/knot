use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

use crate::domain::value_objects::{AgentProfile, PromptTemplate, StrandSource, ThinkingLevel};

pub use crate::domain::value_objects::AgentProfileError;

// Re-export AgentProfileError at the knot_file level for convenient access.

// ── Errors ─────────────────────────────────────────────────────────────────

/// Errors produced when parsing or validating a knot definition file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnotFileError {
    /// The `name` field is missing from frontmatter.
    MissingName,
    /// The `prompt-template` section is missing from frontmatter.
    MissingPromptTemplate,
    /// The `strand-dir` field is missing or empty.
    MissingStrandDir,
    /// The frontmatter YAML could not be parsed.
    InvalidFormat,
    /// The `agent-profile-ref` field is missing.
    MissingProfileRef,
    /// No markdown body content after the closing `---` delimiter.
    /// The body is required and contains the knot instructions.
    MissingBody,
    /// The `strand-dir` value could not be parsed as a valid path or
    /// event URI.
    StrandSourceError(String),
}

impl KnotFileError {
    /// Create a `StrandSourceError` from a human-readable message.
    pub fn strand_source(message: impl Into<String>) -> Self {
        Self::StrandSourceError(message.into())
    }
}

impl std::fmt::Display for KnotFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KnotFileError::MissingName => {
                write!(f, "knot file is missing 'name' field")
            }
            KnotFileError::MissingPromptTemplate => {
                write!(f, "knot file is missing prompt instructions (must be in markdown body after frontmatter)")
            }
            KnotFileError::MissingStrandDir => {
                write!(f, "knot file is missing 'strand-dir' field")
            }
            KnotFileError::InvalidFormat => {
                write!(f, "knot file frontmatter is not valid YAML")
            }
            KnotFileError::MissingProfileRef => {
                write!(f, "knot file must have 'agent-profile-ref'")
            }
            KnotFileError::MissingBody => {
                write!(f, "knot file has no body content (prompt instructions must be in the markdown body after the closing frontmatter delimiter)")
            }
            KnotFileError::StrandSourceError(msg) => {
                write!(f, "invalid strand-dir value: {msg}")
            }
        }
    }
}

impl std::error::Error for KnotFileError {}

// ── Knot File ──────────────────────────────────────────────────────────────

/// Parsed representation of a knot definition file.
///
/// A knot file is markdown with YAML frontmatter delimited by `---`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnotFile {
    /// The name of the knot (becomes the `KnotId`).
    pub name: String,
    /// Reference to a named agent profile stored in `profiles/{name}.md`.
    pub agent_profile_ref: String,
    /// Prompt template extracted from frontmatter.
    pub prompt_template: PromptTemplate,
    /// When `true` (default), a git commit is created after each successful
    /// knot run. Parsed from `git-versioned` frontmatter key.
    pub git_versioned: bool,
    /// The source from which this knot receives its input.
    ///
    /// Either a filesystem directory or an event URI (`event:<producer>:<EventId>`).
    /// Populated from `strand-dir` frontmatter — this is the **single** input
    /// direction for the knot.
    pub strand_source: StrandSource,
    /// Semantic description of events this knot subscribes to.
    ///
    /// Injected into the producer knot's prompt when this knot is
    /// an event consumer. Populated from `event-description` frontmatter.
    #[serde(rename = "event-description")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_description: Option<String>,
    /// Explicit skill links for this knot's sessions (plan 105).
    ///
    /// Populated from `skills` frontmatter — a list of file/directory
    /// references resolved **relative to the effective rig directory**
    /// at dispatch (plan 100). Additive to the rig-config and profile
    /// lists; the union is de-duplicated on the resolved path and
    /// delivered as explicit `--skill` spawn args.
    #[serde(default)]
    pub skills: Vec<String>,
}

/// Internal YAML structure for frontmatter parsing.
#[derive(Debug, Deserialize)]
struct RawFrontmatter {
    name: Option<String>,
    #[serde(rename = "agent-profile-ref")]
    agent_profile_ref: Option<String>,
    #[serde(rename = "strand-dir")]
    strand_dir: Option<String>,
    #[serde(rename = "git-versioned")]
    git_versioned: Option<bool>,
    /// Semantic description of events this knot subscribes to.
    ///
    /// Populated from `event-description` frontmatter key.
    #[serde(rename = "event-description")]
    event_description: Option<String>,
    /// Explicit skill links (plan 105) — `skills` frontmatter key.
    #[serde(default)]
    skills: Option<Vec<String>>,
    /// Captures any unknown YAML keys for warning emission.
    #[allow(dead_code)]
    #[serde(flatten)]
    extra: HashMap<String, serde_yaml::Value>,
}

/// Parse a knot definition file from its string content.
///
/// Extracts and validates the YAML frontmatter. The body (markdown after the
/// closing `---`) contains the knot instructions.
///
/// Required frontmatter fields: `name`, `agent-profile-ref`, `strand-dir`.
/// Body (after closing `---`) must contain non-empty instruction text.
///
/// Returns a tuple of `(KnotFile, Vec<String>)` where the second element
/// contains warning messages for each unknown YAML property found in the
/// frontmatter. Unknown properties do not cause parse failures.
pub fn parse(
    content: &str,
) -> Result<(KnotFile, Vec<String>), KnotFileError> {
    let (yaml_text, body) = extract_frontmatter_and_body(content)?;
    let raw: RawFrontmatter =
        serde_yaml::from_str(&yaml_text).map_err(|_| KnotFileError::InvalidFormat)?;

    // Collect warnings for unknown properties.
    let warnings: Vec<String> = raw
        .extra
        .keys()
        .map(|key| format!("unknown property '{key}' in knot frontmatter (not used)"))
        .collect();

    // Validate name
    let name = raw
        .name
        .filter(|n| !n.trim().is_empty())
        .ok_or(KnotFileError::MissingName)?;

    // agent-profile-ref is required
    let agent_profile_ref = raw
        .agent_profile_ref
        .filter(|r| !r.trim().is_empty())
        .ok_or(KnotFileError::MissingProfileRef)?;

    // Body (instructions) is required — must have content after closing ---
    let instructions = body.ok_or(KnotFileError::MissingBody)?;
    let trimmed = instructions.trim();
    if trimmed.is_empty() {
        return Err(KnotFileError::MissingPromptTemplate);
    }

    let prompt_template = PromptTemplate::new(instructions)
        .map_err(|_| KnotFileError::MissingPromptTemplate)?;

    // Parse required strand-dir through StrandSource::from_str().
    // This is the only place the raw strand-dir string is consumed.
    let strand_dir_raw = raw.strand_dir.filter(|s| !s.trim().is_empty());
    let strand_source = match strand_dir_raw {
        Some(ref s) => {
            StrandSource::from_str(s).map_err(|e| KnotFileError::StrandSourceError(e.message))?
        }
        None => return Err(KnotFileError::MissingStrandDir),
    };

    // strand_source must be Filesystem — EventUri is not a valid
    // standalone input (the knot would have no filesystem directory to watch).
    // If strand_source is EventUri, the strand_dir field is absent,
    // and ensure_strand_source_watch is not called.
    // For now (Phase 1), we accept both variants. Downstream code
    // (loom_repository) resolves Filesystem paths to absolute.
    // EventUri knots don't get a strand_dir — they get an event dispatch
    // directory created by ensure_strand_source_watch instead.
    let _ = strand_source.is_event(); // silence unused warning

    // git-versioned defaults to true when absent
    let git_versioned = raw.git_versioned.unwrap_or(true);

    Ok((
        KnotFile {
            name,
            agent_profile_ref,
            prompt_template,
            git_versioned,
            strand_source,
            event_description: raw.event_description,
            skills: raw.skills.unwrap_or_default(),
        },
        warnings,
    ))
}

/// Derive the project-side runtime root for a rig.
///
/// Returns `<project-root>/tie-offs/<rig-basename>/` where
/// `<project-root>` is the parent of the rig directory (the existing
/// project-root convention) and `<rig-basename>` is the rig directory's
/// file name (e.g. `rig`, `dev-rig`).
///
/// All runtime artifacts — tie-off files, event dispatch directories,
/// `state.json`, and the `events/` queue — live under this root. The
/// rig directory itself holds only reusable source (looms, knots,
/// profiles, config), so it can be versioned independently.
///
/// Degenerate case: a rig directory at the filesystem root has no
/// parent — the existing `project_root = rig_dir` fallback applies and
/// the runtime root is derived from the rig dir itself.
pub fn derive_runtime_root(rig_dir: &std::path::Path) -> std::path::PathBuf {
    let project_root = rig_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| rig_dir.to_path_buf());
    let mut root = project_root.join("tie-offs");
    if let Some(basename) = rig_dir.file_name() {
        root = root.join(basename);
    }
    root
}

/// Derive the tie-off output directory for a loom.
///
/// Returns `tie-offs/<rig-basename>/{loom-id}/` (under the runtime root).
/// Individual strand tie-off files (e.g. `tie-off-{knot-name}.md`) are
/// placed flat inside this directory by `ProcessStrand`.
pub fn derive_tieoff_path(
    loom_id: &str,
    _knot_name: &str,
    rig: &std::path::Path,
) -> std::path::PathBuf {
    derive_runtime_root(rig).join(loom_id)
}

/// Resolve the rig-config `system-prompt-artifact-dir` value (plan 107)
/// into the directory the frozen per-session system-prompt artifacts are
/// written to.
///
/// Returns `(directory, warning)`: `directory` is `None` when the
/// artifacts stay disabled (every refusal path — `None` input is the
/// caller's, an unresolvable value lands here), and `warning` is the
/// `type=CONFIG source=prompt-artifact-dir` detail to narrate (if any).
/// Resolution conventions match the instruction links (absolute paths
/// as-is, relative paths against the rig directory, `~/...` expanded to
/// `$HOME`); `file://` URLs are refused (this key names a directory, not
/// a file) and `http(s)://` is refused — local-first.
///
/// The directory's existence is NOT checked here — `create_dir_all` at
/// write time owns that (a write failure falls back to the adapters'
/// inline composition, non-fatal, as before).
pub fn resolve_prompt_artifact_dir(
    value: Option<&str>,
    rig_dir: &std::path::Path,
    home: Option<&std::path::Path>,
) -> (Option<std::path::PathBuf>, Option<String>) {
    let value = match value {
        Some(v) if !v.trim().is_empty() => v,
        _ => return (None, None),
    };
    if value.starts_with("http://") || value.starts_with("https://") {
        return (
            None,
            Some(format!(
                "'{}' uses http(s) — only local directories are supported (absolute, relative to the rig directory, or ~/...); the prompt artifacts stay disabled",
                value
            )),
        );
    }
    if value.starts_with("file://") {
        return (
            None,
            Some(format!(
                "'{}' uses a file:// URL — this key names a directory, not a file (use an absolute path, a rig-relative path, or ~/...); the prompt artifacts stay disabled",
                value
            )),
        );
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return match home {
            Some(h) => (Some(h.join(rest)), None),
            None => (
                None,
                Some(format!(
                    "'{}' uses ~/ but $HOME is not set; the prompt artifacts stay disabled",
                    value
                )),
            ),
        };
    }
    let p = std::path::PathBuf::from(value);
    let dir = if p.is_relative() { rig_dir.join(p) } else { p };
    (Some(dir), None)
}

/// Extract the YAML frontmatter and optional body from a markdown file.
///
/// Returns a tuple of `(yaml_text, body)` where `yaml_text` is the content
/// between the opening and closing `---` delimiters, and `body` is the
/// trimmed content after the closing `---` (or `None` if empty/absent).
fn extract_frontmatter_and_body(
    content: &str,
) -> Result<(String, Option<String>), KnotFileError> {
    let trimmed = content.trim();
    if !trimmed.starts_with("---") {
        return Err(KnotFileError::InvalidFormat);
    }

    // Find the closing `---`
    let rest = &trimmed[3..]; // skip opening `---`
    let closing_pos = rest
        .find("---")
        .ok_or(KnotFileError::InvalidFormat)?;

    let yaml_text = rest[..closing_pos].trim().to_string();

    // Extract body content after the closing `---`
    let after_closing = rest[closing_pos + 3..].trim();
    let body = if after_closing.is_empty() {
        None
    } else {
        Some(after_closing.to_string())
    };

    Ok((yaml_text, body))
}

// ── Agent Profile Parsing ──────────────────────────────────────────────────

/// Internal YAML structure for agent profile frontmatter parsing.
#[derive(Debug, Deserialize)]
struct RawProfileFrontmatter {
    name: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    #[serde(default, rename = "model-ref")]
    model_ref: Option<String>,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default)]
    timeout: Option<u64>,
    /// Optional `thinking-level`, kept as a raw string so an invalid
    /// value produces a precise error naming the bad token.
    #[serde(default, rename = "thinking-level")]
    thinking_level: Option<String>,
    /// Explicit skill links for every knot served by this profile
    /// (plan 105) — `skills` frontmatter key: a list of file/directory
    /// references resolved **relative to the effective rig directory**
    /// at dispatch.
    #[serde(default)]
    skills: Option<Vec<String>>,
}

/// Parse an agent profile file from its string content.
///
/// Extracts and validates the YAML frontmatter. The body (markdown after the
/// closing `---`) contains the profile prompt.
///
/// Required frontmatter fields: `name`, and either `model-ref` (rig-level
/// alias from `rig/models.yml`) or the direct `provider` + `model` pair.
/// When both `model-ref` and `provider`/`model` are present, the alias
/// wins and a parse warning is emitted.
/// Body (after closing `---`) must contain non-empty prompt text.
/// Optional frontmatter fields: `tools`, `timeout`, `thinking-level`
/// (one of `off | minimal | low | medium | high | xhigh` — any other
/// value is `AgentProfileError::InvalidThinkingLevel`), `skills`
/// (plan 105 — explicit skill links for every knot served by this
/// profile; file/directory references resolved relative to the
/// effective rig directory at dispatch).
pub fn parse_agent_profile(
    content: &str,
) -> Result<AgentProfile, AgentProfileError> {
    // Use shared frontmatter extraction (same logic as KnotFile::parse).
    let (yaml_text, body) = extract_frontmatter_and_body(content)
        .map_err(|_| AgentProfileError::InvalidFormat)?;
    let raw: RawProfileFrontmatter = serde_yaml::from_str(&yaml_text).map_err(|_| {
        AgentProfileError::InvalidFormat
    })?;

    // Validate name
    let name = raw
        .name
        .filter(|n| !n.trim().is_empty())
        .ok_or(AgentProfileError::MissingName)?;

    // Body is the profile prompt — required and non-empty
    let profile_prompt = body
        .filter(|b| !b.trim().is_empty())
        .ok_or(AgentProfileError::MissingProfilePrompt)?;

    let tools = raw.tools.unwrap_or_default();

    // Validate thinking-level (lexical only — pi clamps to the model's
    // capabilities at spawn time).
    let thinking_level = match raw.thinking_level {
        None => None,
        Some(raw_value) => {
            let level = ThinkingLevel::parse(&raw_value)
                .ok_or(AgentProfileError::InvalidThinkingLevel(raw_value.clone()))?;
            Some(level)
        }
    };

    // Validate model-ref (when present it must be non-empty).
    let model_ref = match raw.model_ref.as_ref() {
        Some(ref alias) if alias.trim().is_empty() => {
            return Err(AgentProfileError::EmptyModelRef)
        }
        other => other.cloned(),
    };

    let provider_present = raw
        .provider
        .as_ref()
        .map(|p| !p.trim().is_empty())
        .unwrap_or(false);
    let model_present = raw
        .model
        .as_ref()
        .map(|m| !m.trim().is_empty())
        .unwrap_or(false);

    let profile = if let Some(alias) = model_ref {
        // Alias spec. When direct values are also present the alias wins
        // and the redundant direct fields are flagged with a warning.
        if provider_present || model_present {
            eprintln!(
                "WARNING: profile '{name}' defines both model-ref and \
                 provider/model — model-ref takes precedence; \
                 remove the redundant direct fields from rig/profiles/{name}.md"
            );
        }
        AgentProfile::with_model_ref_and_tools(name, alias, tools, profile_prompt)?
    } else if provider_present && model_present {
        // Legacy direct spec — unchanged behaviour.
        AgentProfile::with_tools(
            name,
            raw.provider.unwrap(),
            raw.model.unwrap(),
            tools,
            profile_prompt,
        )?
    } else if !provider_present && !model_present {
        return Err(AgentProfileError::MissingModelSpec);
    } else if !provider_present {
        return Err(AgentProfileError::EmptyProvider);
    } else {
        return Err(AgentProfileError::EmptyModel);
    };

    Ok(profile
        .with_timeout(raw.timeout)
        .with_thinking_level(thinking_level)
        .with_skills(raw.skills.unwrap_or_default()))
}



// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const VALID_KNOT: &str = "---
name: prd-goals-review
agent-profile-ref: fast
strand-dir: \"strands\"
---

Review the goals section of this PRD. Check that:
- Each goal is specific and measurable
- Goals align with the problem statement
";

    #[test]
    fn valid_knot_file_parse() {
        let (file, warnings) = parse(VALID_KNOT).unwrap();
        assert!(
            warnings.is_empty(),
            "valid knot should produce no warnings, got: {warnings:?}"
        );
        assert_eq!(file.name, "prd-goals-review");
        assert_eq!(file.agent_profile_ref, "fast");
        assert!(file.prompt_template.instructions.contains("specific and measurable"));
        match &file.strand_source {
            StrandSource::Filesystem(path) => {
                assert_eq!(**path, PathBuf::from("strands"));
            }
            StrandSource::EventUri { .. } => {
                panic!("expected Filesystem strand source");
            }
        }
    }

    #[test]
    fn knot_file_with_custom_strand_dir() {
        let content = "---
name: custom-dirs-knot
agent-profile-ref: fast
strand-dir: \"../custom-source\"
---

Review the document
";

        let (file, warnings) = parse(content).unwrap();
        assert!(
            warnings.is_empty(),
            "custom-strand-dir knot should produce no warnings, got: {warnings:?}"
        );
        assert_eq!(file.name, "custom-dirs-knot");
        match &file.strand_source {
            StrandSource::Filesystem(path) => {
                assert_eq!(**path, PathBuf::from("../custom-source"));
            }
            StrandSource::EventUri { .. } => {
                panic!("expected Filesystem strand source");
            }
        }
    }

    #[test]
    fn missing_strand_dir_returns_error() {
        let content = "---
name: no-strand-dir-knot
agent-profile-ref: fast
---

Review the document
";

        let result = parse(content);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), KnotFileError::MissingStrandDir);
    }

    #[test]
    fn unknown_property_emits_warning() {
        // Unknown YAML properties (including formerly-accepted tie-off-dir)
        // now emit warnings.
        let content = "---
name: legacy-knot
agent-profile-ref: fast
strand-dir: \"../input\"
tie-off-dir: \"../old-output\"
---

Review the document
";

        let (file, warnings) = parse(content).unwrap();
        assert_eq!(file.name, "legacy-knot");
        assert_eq!(file.agent_profile_ref, "fast");
        match &file.strand_source {
            StrandSource::Filesystem(path) => {
                assert_eq!(**path, PathBuf::from("../input"));
            }
            StrandSource::EventUri { .. } => {
                panic!("expected Filesystem");
            }
        }
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("tie-off-dir"));
    }

    #[test]
    fn parse_detects_unknown_properties() {
        let content = "---
name: unknown-props-knot
agent-profile-ref: fast
strand-dir: \"strands\"
foo: bar
baz: 42
---

Review the document
";

        let (file, warnings) = parse(content).unwrap();
        assert_eq!(file.name, "unknown-props-knot");
        assert_eq!(file.agent_profile_ref, "fast");
        assert_eq!(warnings.len(), 2);
        assert!(
            warnings.iter().any(|w| w.contains("foo")),
            "warning should mention 'foo'"
        );
        assert!(
            warnings.iter().any(|w| w.contains("baz")),
            "warning should mention 'baz'"
        );
    }

    // ── Plan 105: skills frontmatter ─────────────────────────────────

    #[test]
    fn knot_skills_frontmatter_parses_without_warning() {
        let content = "---
name: skilled-knot
agent-profile-ref: fast
strand-dir: \"strands\"
skills:
  - skills/theme-contract.md
  - ../shared/review-skill
---

Do the work
";
        let (file, warnings) = parse(content).unwrap();
        assert!(warnings.is_empty(), "skills is a known key: {warnings:?}");
        assert_eq!(
            file.skills,
            vec![
                "skills/theme-contract.md".to_string(),
                "../shared/review-skill".to_string()
            ]
        );
    }

    #[test]
    fn knot_without_skills_frontmatter_defaults_empty() {
        let content = "---
name: plain-knot
agent-profile-ref: fast
strand-dir: \"strands\"
---

Do the work
";
        let (file, warnings) = parse(content).unwrap();
        assert!(warnings.is_empty());
        assert!(file.skills.is_empty(), "absent → empty (full discovery)");
    }

    #[test]
    fn profile_skills_frontmatter_parses() {
        let content = "---
name: coder
provider: openai
model: gpt-4o
skills:
  - skills/coding-standards.md
---

You code.
";
        let profile = parse_agent_profile(content).unwrap();
        assert_eq!(
            profile.skills,
            vec!["skills/coding-standards.md".to_string()]
        );
    }

    #[test]
    fn profile_without_skills_frontmatter_defaults_empty() {
        let content = "---
name: plain
provider: openai
model: gpt-4o
---

You do things.
";
        let profile = parse_agent_profile(content).unwrap();
        assert!(profile.skills.is_empty());
    }

    #[test]
    fn parse_no_warnings_for_valid_knot() {
        let content = "---
name: clean-knot
agent-profile-ref: fast
strand-dir: \"strands\"
---

Review the document
";

        let (file, warnings) = parse(content).unwrap();
        assert_eq!(file.name, "clean-knot");
        assert!(
            warnings.is_empty(),
            "valid knot should produce no warnings, got: {warnings:?}"
        );
    }

    #[test]
    fn empty_strand_dir_returns_error() {
        let content = "---
name: empty-strand-knot
agent-profile-ref: fast
strand-dir: \"  \"
---

Review the document
";

        let result = parse(content);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), KnotFileError::MissingStrandDir);
    }

    #[test]
    fn knot_file_error_display() {
        assert_eq!(
            KnotFileError::MissingName.to_string(),
            "knot file is missing 'name' field"
        );
        assert_eq!(
            KnotFileError::MissingPromptTemplate.to_string(),
            "knot file is missing prompt instructions (must be in markdown body after frontmatter)"
        );
        assert_eq!(
            KnotFileError::MissingStrandDir.to_string(),
            "knot file is missing 'strand-dir' field"
        );
        assert_eq!(
            KnotFileError::InvalidFormat.to_string(),
            "knot file frontmatter is not valid YAML"
        );
        assert_eq!(
            KnotFileError::MissingProfileRef.to_string(),
            "knot file must have 'agent-profile-ref'"
        );
        assert!(
            KnotFileError::MissingBody.to_string()
                .contains("no body content")
        );
    }

    #[test]
    fn derive_runtime_root_default_rig() {
        let root = derive_runtime_root(Path::new("/workspace/rig"));
        assert_eq!(root, PathBuf::from("/workspace/tie-offs/rig"));
    }

    /// Named rigs (e.g. `knot dev-rig`) namespace the runtime tree by the
    /// rig basename, making multi-rig projects collision-free.
    #[test]
    fn derive_runtime_root_named_rig() {
        let root = derive_runtime_root(Path::new("/workspace/dev-rig"));
        assert_eq!(root, PathBuf::from("/workspace/tie-offs/dev-rig"));
    }

    /// Relative rig dir (e.g. `./rig` from the project root): the parent
    /// is the empty path, so the runtime root is relative too.
    #[test]
    fn derive_runtime_root_relative_rig_dir() {
        let root = derive_runtime_root(Path::new("rig"));
        assert_eq!(root, PathBuf::from("tie-offs/rig"));
    }

    /// Degenerate case: a rig dir at the filesystem root has no parent —
    /// the `project_root = rig_dir` fallback applies and the runtime root
    /// is derived from the rig dir itself.
    #[test]
    fn derive_runtime_root_rig_at_filesystem_root() {
        let root = derive_runtime_root(Path::new("/"));
        assert_eq!(root, PathBuf::from("/tie-offs"));
    }

    // ── Frozen system-prompt artifact dir resolution (plan 107) ──────

    /// Absent key (the default) → disabled, no warning.
    #[test]
    fn resolve_prompt_artifact_dir_absent_is_disabled() {
        let (dir, warning) =
            resolve_prompt_artifact_dir(None, Path::new("/w/rig"), None);
        assert!(dir.is_none());
        assert!(warning.is_none());
    }

    /// Empty/whitespace value → disabled, no warning (same as absent).
    #[test]
    fn resolve_prompt_artifact_dir_blank_is_disabled() {
        let (dir, warning) =
            resolve_prompt_artifact_dir(Some("   "), Path::new("/w/rig"), None);
        assert!(dir.is_none());
        assert!(warning.is_none());
    }

    /// Absolute paths are used as-is.
    #[test]
    fn resolve_prompt_artifact_dir_absolute() {
        let (dir, warning) = resolve_prompt_artifact_dir(
            Some("/tmp/knot-prompts"),
            Path::new("/w/rig"),
            None,
        );
        assert_eq!(dir, Some(PathBuf::from("/tmp/knot-prompts")));
        assert!(warning.is_none());
    }

    /// Relative paths resolve against the rig directory (matching the
    /// instruction-link conventions).
    #[test]
    fn resolve_prompt_artifact_dir_relative_to_rig() {
        let (dir, warning) = resolve_prompt_artifact_dir(
            Some("prompts"),
            Path::new("/w/rig"),
            None,
        );
        assert_eq!(dir, Some(PathBuf::from("/w/rig/prompts")));
        assert!(warning.is_none());
    }

    /// `~/...` expands to $HOME.
    #[test]
    fn resolve_prompt_artifact_dir_tilde_expands() {
        let (dir, warning) = resolve_prompt_artifact_dir(
            Some("~/.cache/knot/rig/prompts"),
            Path::new("/w/rig"),
            Some(Path::new("/home/user")),
        );
        assert_eq!(
            dir,
            Some(PathBuf::from("/home/user/.cache/knot/rig/prompts"))
        );
        assert!(warning.is_none());
    }

    /// `~/...` without $HOME → disabled with a warning.
    #[test]
    fn resolve_prompt_artifact_dir_tilde_without_home_warns() {
        let (dir, warning) =
            resolve_prompt_artifact_dir(Some("~/prompts"), Path::new("/w/rig"), None);
        assert!(dir.is_none());
        assert!(
            warning.as_deref().unwrap().contains("$HOME"),
            "warning names the missing $HOME: {warning:?}"
        );
    }

    /// http(s) is refused with a warning (local-first).
    #[test]
    fn resolve_prompt_artifact_dir_http_refused() {
        for scheme in ["http://x/prompts", "https://x/prompts"] {
            let (dir, warning) =
                resolve_prompt_artifact_dir(Some(scheme), Path::new("/w/rig"), None);
            assert!(dir.is_none());
            assert!(
                warning.as_deref().unwrap().contains("http(s)"),
                "warning names the refusal: {warning:?}"
            );
        }
    }

    /// file:// is refused (the key names a directory, not a file).
    #[test]
    fn resolve_prompt_artifact_dir_file_url_refused() {
        let (dir, warning) = resolve_prompt_artifact_dir(
            Some("file:///tmp/prompts"),
            Path::new("/w/rig"),
            None,
        );
        assert!(dir.is_none());
        assert!(
            warning.as_deref().unwrap().contains("file://"),
            "warning names the refusal: {warning:?}"
        );
    }

    #[test]
    fn derive_tieoff_path_builds_correct_path() {
        let path = derive_tieoff_path("my-loom", "review-knot", Path::new("/workspace/rig"));
        assert_eq!(
            path,
            PathBuf::from("/workspace/tie-offs/rig/my-loom")
        );
    }

    #[test]
    fn derive_tieoff_path_named_rig() {
        let path =
            derive_tieoff_path("my-loom", "review-knot", Path::new("/workspace/dev-rig"));
        assert_eq!(
            path,
            PathBuf::from("/workspace/tie-offs/dev-rig/my-loom")
        );
    }

    // ── Profile Ref Validation Tests ──────────────────────────────────────

    #[test]
    fn knot_with_profile_ref_parses() {
        let (file, warnings) = parse(VALID_KNOT).unwrap();
        assert!(
            warnings.is_empty(),
            "no warnings expected, got: {warnings:?}"
        );
        assert_eq!(file.name, "prd-goals-review");
        assert_eq!(file.agent_profile_ref, "fast");
    }

    #[test]
    fn missing_profile_ref_returns_error() {
        let content = r#"---
name: no-ref-knot
strand-dir: "strands"
---

Do something
"#;

        let result = parse(content);
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            KnotFileError::MissingProfileRef
        );
    }

    #[test]
    fn empty_profile_ref_returns_error() {
        let content = r#"---
name: empty-ref-knot
agent-profile-ref: "  "
strand-dir: "strands"
---

Do something
"#;

        let result = parse(content);
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            KnotFileError::MissingProfileRef
        );
    }

    #[test]
    fn knot_serialization_with_profile_ref() {
        let file = KnotFile {
            name: "test".to_string(),
            agent_profile_ref: "fast".to_string(),
            prompt_template: PromptTemplate::new("do it".to_string())
                .unwrap(),
            git_versioned: true,
            strand_source: StrandSource::Filesystem(PathBuf::from("strands/test")),
            event_description: None,
            skills: Vec::new(),
        };

        let json = serde_json::to_string(&file).unwrap();
        let deserialized: KnotFile = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, file);
    }

    #[test]
    fn roundtrip_generate_and_parse() {
        // generate_knot_file produces content that KnotFile::parse can read
        let content = "---\nname: roundtrip-knot\nagent-profile-ref: fast\nstrand-dir: \"strands\"\n---\n\nProcess this\n";
        let (file, warnings) = parse(content).unwrap();
        assert!(
            warnings.is_empty(),
            "no warnings expected, got: {warnings:?}"
        );
        assert_eq!(file.name, "roundtrip-knot");
        assert_eq!(file.agent_profile_ref, "fast");
        match &file.strand_source {
            StrandSource::Filesystem(path) => {
                assert_eq!(**path, PathBuf::from("strands"));
            }
            StrandSource::EventUri { .. } => {
                panic!("expected Filesystem");
            }
        }
        assert!(file.git_versioned, "should default to true");
    }

    // ── Git Versioned Tests ──────────────────────────────────────────────

    #[test]
    fn knot_file_with_git_versioned_true() {
        let content = "---\nname: git-on-knot\nagent-profile-ref: fast\nstrand-dir: \"strands\"\ngit-versioned: true\n---\n\nDo it\n";
        let (file, warnings) = parse(content).unwrap();
        assert!(
            warnings.is_empty(),
            "no warnings expected, got: {warnings:?}"
        );
        assert_eq!(file.name, "git-on-knot");
        assert!(file.git_versioned);
    }

    #[test]
    fn knot_file_with_git_versioned_false() {
        let content = "---\nname: git-off-knot\nagent-profile-ref: fast\nstrand-dir: \"strands\"\ngit-versioned: false\n---\n\nDo it\n";
        let (file, warnings) = parse(content).unwrap();
        assert!(
            warnings.is_empty(),
            "no warnings expected, got: {warnings:?}"
        );
        assert_eq!(file.name, "git-off-knot");
        assert!(!file.git_versioned);
    }

    #[test]
    fn knot_file_without_git_versioned_defaults_true() {
        let content = "---\nname: default-git-knot\nagent-profile-ref: fast\nstrand-dir: \"strands\"\n---\n\nDo it\n";
        let (file, warnings) = parse(content).unwrap();
        assert!(
            warnings.is_empty(),
            "no warnings expected, got: {warnings:?}"
        );
        assert_eq!(file.name, "default-git-knot");
        assert!(
            file.git_versioned,
            "git_versioned should default to true when absent"
        );
    }

    #[test]
    fn knot_file_roundtrip_with_git_versioned() {
        // Parse a knot file with git-versioned: false, then serialize and
        // parse again to verify the value survives round-trip.
        let content = "---\nname: roundtrip-git-knot\nagent-profile-ref: fast\nstrand-dir: \"strands\"\ngit-versioned: false\n---\n\nDo it\n";
        let (file, _warnings) = parse(content).unwrap();
        assert!(!file.git_versioned);

        // Serialize back to JSON and deserialize
        let json = serde_json::to_string(&file).unwrap();
        let deserialized: KnotFile = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, file);
        assert!(!deserialized.git_versioned);
    }

    // ── Body Extraction Tests ──────────────────────────────────────────────

    #[test]
    fn knot_missing_body_returns_error() {
        let content = "---
name: no-body-knot
agent-profile-ref: fast
strand-dir: \"strands\"
---
";
        let result = parse(content);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), KnotFileError::MissingBody);
    }

    #[test]
    fn knot_whitespace_only_body_returns_error() {
        let content = "---
name: whitespace-body-knot
agent-profile-ref: fast
strand-dir: \"strands\"
---

   \n\n  
";
        let result = parse(content);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), KnotFileError::MissingBody);
    }

    #[test]
    fn knot_body_with_embedded_delimiter() {
        // Body content that contains `---` should not break parsing.
        // The first `---` after the opening `---` is the frontmatter
        // closer; everything after it is body content.
        let content = "---
name: embedded-delimiter
agent-profile-ref: fast
strand-dir: \"strands\"
---

Review the document.

---

This section is also part of the instructions.
";
        let (file, _warnings) = parse(content).unwrap();
        assert_eq!(file.name, "embedded-delimiter");
        assert!(file.prompt_template.instructions.contains("Review the document"));
        assert!(
            file.prompt_template
                .instructions
                .contains("This section is also part")
        );
    }

    // ── Agent Profile Parsing Tests ──────────────────────────────────────────

    const VALID_PROFILE: &str = "---
name: fast
provider: openai
model: gpt-4o
tools:
  - fs
---

You are a fast reviewer. Keep responses concise and direct.
";

    #[test]
    fn parse_valid_agent_profile() {
        let result = parse_agent_profile(VALID_PROFILE);
        assert!(result.is_ok(), "valid profile should parse without error");

        let profile = result.unwrap();
        assert_eq!(profile.name, "fast");
        assert_eq!(profile.provider.as_deref(), Some("openai"));
        assert_eq!(profile.model.as_deref(), Some("gpt-4o"));
        assert_eq!(profile.model_ref, None);
        assert_eq!(profile.tools, vec!["fs"]);
        assert!(profile.profile_prompt.contains("fast reviewer"));
    }

    #[test]
    fn parse_profile_without_tools() {
        let content = "---
name: minimal
provider: anthropic
model: claude-sonnet-4-20250514
---

Review the document.
";
        let profile = parse_agent_profile(content).unwrap();
        assert_eq!(profile.name, "minimal");
        assert_eq!(profile.provider.as_deref(), Some("anthropic"));
        assert_eq!(profile.model.as_deref(), Some("claude-sonnet-4-20250514"));
        assert_eq!(profile.model_ref, None);
        assert!(profile.tools.is_empty());
        assert_eq!(profile.profile_prompt, "Review the document.");
    }

    #[test]
    fn parse_profile_with_multiline_profile_prompt() {
        let content = "---
name: detailed
provider: openai
model: gpt-4o
---

You are a detailed reviewer.

Keep responses thorough.
";
        let profile = parse_agent_profile(content).unwrap();
        assert!(profile.profile_prompt.contains("detailed reviewer"));
        assert!(profile.profile_prompt.contains("thorough"));
    }

    #[test]
    fn parse_profile_with_model_ref() {
        let content = "---\nname: fast\nmodel-ref: fast\n---\n\nReview the document.\n";
        let profile = parse_agent_profile(content).unwrap();
        assert_eq!(profile.name, "fast");
        assert_eq!(profile.model_ref.as_deref(), Some("fast"));
        assert_eq!(profile.provider, None);
        assert_eq!(profile.model, None);
        assert!(profile.tools.is_empty());
        assert_eq!(profile.profile_prompt, "Review the document.");
    }

    #[test]
    fn parse_profile_with_model_ref_tools_and_timeout() {
        let content = "---\nname: fast\nmodel-ref: fast\ntools:\n  - fs\ntimeout: 600\n---\n\nReview.\n";
        let profile = parse_agent_profile(content).unwrap();
        assert_eq!(profile.model_ref.as_deref(), Some("fast"));
        assert_eq!(profile.tools, vec!["fs"]);
        assert_eq!(profile.timeout, Some(600));
    }

    #[test]
    fn parse_profile_model_ref_wins_over_direct_values() {
        // Both model-ref and provider/model present — the alias wins
        // and the redundant direct values are dropped (with a warning).
        let content = "---\nname: fast\nprovider: openai\nmodel: gpt-4o\nmodel-ref: frontier\n---\n\nReview.\n";
        let profile = parse_agent_profile(content).unwrap();
        assert_eq!(profile.model_ref.as_deref(), Some("frontier"));
        assert_eq!(profile.provider, None);
        assert_eq!(profile.model, None);
    }

    #[test]
    fn parse_profile_empty_model_ref() {
        let content = "---\nname: fast\nmodel-ref: \"  \"\n---\n\nReview.\n";
        let result = parse_agent_profile(content);
        assert_eq!(result.unwrap_err(), AgentProfileError::EmptyModelRef);
    }

    #[test]
    fn parse_profile_no_model_spec() {
        let content = "---\nname: fast\n---\n\nReview.\n";
        let result = parse_agent_profile(content);
        assert_eq!(result.unwrap_err(), AgentProfileError::MissingModelSpec);
    }

    #[test]
    fn parse_profile_missing_name() {
        let content = "---
provider: openai
model: gpt-4o
---

Review.
";
        let result = parse_agent_profile(content);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), AgentProfileError::MissingName);
    }

    #[test]
    fn parse_profile_empty_name() {
        let content = "---\nname: \nprovider: openai\nmodel: gpt-4o\n---\n\nReview.\n";
        let result = parse_agent_profile(content);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), AgentProfileError::MissingName);
    }

    #[test]
    fn parse_profile_missing_provider() {
        let content = "---
name: test
model: gpt-4o
---

Review.
";
        let result = parse_agent_profile(content);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), AgentProfileError::EmptyProvider);
    }

    #[test]
    fn parse_profile_missing_model() {
        let content = "---
name: test
provider: openai
---

Review.
";
        let result = parse_agent_profile(content);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), AgentProfileError::EmptyModel);
    }

    #[test]
    fn parse_profile_missing_profile_prompt() {
        let content = "---
name: test
provider: openai
model: gpt-4o
---
";
        let result = parse_agent_profile(content);
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            AgentProfileError::MissingProfilePrompt
        );
    }

    #[test]
    fn parse_profile_empty_profile_prompt() {
        let content = "---\nname: test\nprovider: openai\nmodel: gpt-4o\n---\n\n   \n";
        let result = parse_agent_profile(content);
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            AgentProfileError::MissingProfilePrompt
        );
    }

    #[test]
    fn parse_profile_whitespace_fields() {
        let content = "---\nname:    \nprovider:    \nmodel:    \n---\n\n   \n".to_string();
        let result = parse_agent_profile(&content);
        assert!(result.is_err());
        // name is checked first
        assert_eq!(result.unwrap_err(), AgentProfileError::MissingName);
    }

    #[test]
    fn parse_profile_no_frontmatter() {
        let content = "# Just a markdown file\n\nNo frontmatter.";
        let result = parse_agent_profile(content);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), AgentProfileError::InvalidFormat);
    }

    #[test]
    fn parse_profile_no_closing_delimiter() {
        let content = "---
name: test
provider: openai";
        let result = parse_agent_profile(content);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), AgentProfileError::InvalidFormat);
    }

    #[test]
    fn parse_profile_malformed_yaml() {
        let content = "---
name: test
  broken: yaml: [
provider: openai
model: gpt-4o
---

Review.
";
        let result = parse_agent_profile(content);
        assert!(result.is_err());
    }

    #[test]
    fn agent_profile_error_display() {
        assert_eq!(
            AgentProfileError::MissingName.to_string(),
            "agent profile must have a name"
        );
        assert_eq!(
            AgentProfileError::EmptyProvider.to_string(),
            "agent profile provider must not be empty"
        );
        assert_eq!(
            AgentProfileError::EmptyModel.to_string(),
            "agent profile model must not be empty"
        );
        assert_eq!(
            AgentProfileError::MissingProfilePrompt.to_string(),
            "agent profile profile_prompt must not be empty"
        );
        assert_eq!(
            AgentProfileError::InvalidFormat.to_string(),
            "agent profile file has no valid frontmatter"
        );
        assert_eq!(
            AgentProfileError::EmptyModelRef.to_string(),
            "agent profile model-ref must not be empty"
        );
        assert_eq!(
            AgentProfileError::MissingModelSpec.to_string(),
            "agent profile must define a model (model-ref or provider + model)"
        );
        assert_eq!(
            AgentProfileError::ModelRefNotFound("fast".to_string()).to_string(),
            "model-ref 'fast' not found in rig/models.yml"
        );
        assert_eq!(
            AgentProfileError::InvalidThinkingLevel("turbo".to_string()).to_string(),
            "agent profile has an invalid thinking-level 'turbo'"
        );
    }

    #[test]
    fn parse_profile_with_multiple_tools() {
        let content = "---
name: full-stack
provider: openai
model: gpt-4o
tools:
  - fs
  - web
  - sql
---

Full stack review.
";
        let profile = parse_agent_profile(content).unwrap();
        assert_eq!(profile.tools, vec!["fs", "web", "sql"]);
    }

    #[test]
    fn parse_profile_with_timeout() {
        let content = "---
name: slow-model
provider: anthropic
model: claude-sonnet-4-20250514
timeout: 600
---

Thorough review with long timeout.
";
        let profile = parse_agent_profile(content).unwrap();
        assert_eq!(profile.name, "slow-model");
        assert_eq!(profile.timeout, Some(600));
    }

    #[test]
    fn parse_profile_without_timeout() {
        let content = "---
name: fast
provider: openai
model: gpt-4o
---

Quick review.
";
        let profile = parse_agent_profile(content).unwrap();
        assert_eq!(profile.timeout, None);
    }

    #[test]
    fn parse_profile_with_timeout_and_tools() {
        let content = "---
name: full-timed
provider: anthropic
model: claude-sonnet
tools:
  - fs
  - web
timeout: 300
---

Full review with timeout.
";
        let profile = parse_agent_profile(content).unwrap();
        assert_eq!(profile.timeout, Some(300));
        assert_eq!(profile.tools, vec!["fs", "web"]);
    }

    #[test]
    fn parse_profile_with_thinking_level() {
        let content = "---
name: deep
provider: anthropic
model: claude-sonnet-4-20250514
thinking-level: xhigh
---

Deep review.
";
        let profile = parse_agent_profile(content).unwrap();
        assert_eq!(profile.name, "deep");
        assert_eq!(profile.thinking_level, Some(ThinkingLevel::XHigh));
    }

    #[test]
    fn parse_profile_thinking_level_absent_is_none() {
        let content = "---
name: fast
provider: openai
model: gpt-4o
---

Quick review.
";
        let profile = parse_agent_profile(content).unwrap();
        assert_eq!(profile.thinking_level, None);
    }

    #[test]
    fn parse_profile_with_thinking_level_and_model_ref() {
        // Profile-override case: a model-ref profile with its own level.
        let content = "---\nname: analyst\nmodel-ref: frontier\nthinking-level: xhigh\n---\n\nAnalyze.\n";
        let profile = parse_agent_profile(content).unwrap();
        assert_eq!(profile.model_ref.as_deref(), Some("frontier"));
        assert_eq!(profile.thinking_level, Some(ThinkingLevel::XHigh));
    }

    #[test]
    fn parse_profile_invalid_thinking_level() {
        let content = "---\nname: fast\nprovider: openai\nmodel: gpt-4o\nthinking-level: turbo\n---\n\nReview.\n";
        let result = parse_agent_profile(content);
        assert_eq!(
            result.unwrap_err(),
            AgentProfileError::InvalidThinkingLevel("turbo".to_string())
        );
    }

    // ── StrandSource and event-description Tests ────────────────

    #[test]
    fn knot_file_parses_plain_strand_dir_as_filesystem_source() {
        let content = "---
name: consumer-knot
agent-profile-ref: fast
strand-dir: \"strands\"
---

React to plan creation.
";
        let (file, _warnings) = parse(content).unwrap();
        assert_eq!(file.name, "consumer-knot");
        assert!(matches!(file.strand_source, StrandSource::Filesystem(_)));
        assert!(file.event_description.is_none());
    }

    #[test]
    fn knot_file_parses_event_description() {
        let content = "---
name: consumer-knot
agent-profile-ref: fast
strand-dir: \"strands\"
event-description: When a plan is created
---

React to plan creation.
";
        let (file, _warnings) = parse(content).unwrap();
        assert_eq!(
            file.event_description,
            Some("When a plan is created".to_string())
        );
    }

    #[test]
    fn knot_file_without_event_description_defaults_to_none() {
        let content = "---
name: simple-knot
agent-profile-ref: fast
strand-dir: \"strands\"
---

Do something.
";
        let (file, _warnings) = parse(content).unwrap();
        assert!(file.event_description.is_none());
    }

    #[test]
    fn knot_file_serialization_roundtrip_with_event_description() {
        let content = "---
name: consumer-knot
agent-profile-ref: fast
strand-dir: \"strands\"
event-description: When a plan is created
---

React to plan creation.
";
        let (file, _warnings) = parse(content).unwrap();

        // Serialize to JSON and deserialize back
        let json = serde_json::to_string(&file).unwrap();
        let deserialized: KnotFile = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, file);
        assert_eq!(
            deserialized.event_description,
            Some("When a plan is created".to_string())
        );
    }

    #[test]
    fn knot_file_serialization_with_no_event_description() {
        let content = "---
name: no-listens-knot
agent-profile-ref: fast
strand-dir: \"strands\"
---

Do something.
";
        let (file, _warnings) = parse(content).unwrap();

        let json = serde_json::to_string(&file).unwrap();
        // event_description: None should be omitted from JSON
        assert!(
            !json.contains("event-description"),
            "event-description should be omitted when None: {}",
            json
        );
        let deserialized: KnotFile = serde_json::from_str(&json).unwrap();
        assert!(deserialized.event_description.is_none());
    }

    #[test]
    fn knot_file_listens_for_is_unknown_property() {
        // `listens-for` is no longer a recognised key — it should
        // appear as an unknown property warning.
        let content = "---
name: consumer-knot
agent-profile-ref: fast
strand-dir: \"strands\"
listens-for:
  - target-knot: plan-creator
    event-id: PlanCreated
    event-description: When a new plan is created
---

React to plan creation.
";
        let (file, warnings) = parse(content).unwrap();
        assert_eq!(file.name, "consumer-knot");
        assert!(matches!(file.strand_source, StrandSource::Filesystem(_)));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("listens-for"));
    }

    // ── Phase 9: From<KnotFile> tests ─────────────────────────────────

    #[test]
    fn knot_from_file_produces_identical_knot_to_manual_mapping() {
        use crate::domain::entities::{Knot, KnotId, PromptTemplate};
        use std::path::PathBuf;

        let content = "---
name: my-knot
agent-profile-ref: detailed
strand-dir: \"project/prds\"
git-versioned: false
event-description: When a PRD is updated
---

Review the PRD.
";
        let (file, _warnings) = parse(content).unwrap();

        // Build Knot via From<KnotFile>.
        let via_from = Knot::from_file(file.clone());

        // Build Knot via manual field mapping (the old way).
        let manual = Knot {
            id: KnotId(file.name.clone()),
            agent_profile_ref: file.agent_profile_ref.clone(),
            prompt_template: file.prompt_template.clone(),
            git_versioned: file.git_versioned,
            strand_source: file.strand_source.clone(),
            event_description: file.event_description.clone(),
            skills: Vec::new(),
        };

        // They should be identical.
        assert_eq!(
            via_from, manual,
            "From<KnotFile> should produce identical Knot to manual mapping"
        );
    }

    #[test]
    fn knot_from_file_with_event_uri() {
        use crate::domain::entities::{Knot, KnotId};

        let content = "---
name: validator
agent-profile-ref: fast
strand-dir: \"event:plan-creator:PlanCreated\"
event-description: When a plan is created
---

Validate the plan.
";
        let (file, _warnings) = parse(content).unwrap();
        let knot = Knot::from_file(file);

        assert_eq!(knot.id, KnotId("validator".to_string()));
        assert_eq!(knot.agent_profile_ref, "fast");
        assert_eq!(
            knot.event_description,
            Some("When a plan is created".to_string())
        );
        match &knot.strand_source {
            StrandSource::EventUri {
                producer_knot,
                event_id,
            } => {
                assert_eq!(producer_knot, "plan-creator");
                assert_eq!(event_id, "PlanCreated");
            }
            _ => panic!("expected EventUri"),
        }
    }
}

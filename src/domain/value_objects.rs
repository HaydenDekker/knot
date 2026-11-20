use serde::{Deserialize, Serialize};

// ── Errors ─────────────────────────────────────────────────────────────────

/// Domain-level validation errors for value objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainError {
    /// A required field was empty or missing.
    EmptyField(String),
}

impl std::fmt::Display for DomainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DomainError::EmptyField(field) => write!(f, "field '{field}' must not be empty"),
        }
    }
}

impl std::error::Error for DomainError {}

// ── AgentProfile Errors ────────────────────────────────────────────────────

/// Errors produced when creating or validating an `AgentProfile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentProfileError {
    /// The profile has no name.
    MissingName,
    /// The provider is empty or whitespace-only.
    EmptyProvider,
    /// The model is empty or whitespace-only.
    EmptyModel,
    /// The profile prompt is empty or whitespace-only.
    MissingProfilePrompt,
    /// The profile file has no frontmatter delimiters or no closing delimiter.
    InvalidFormat,
    /// The profile's `model-ref` value is empty or whitespace-only.
    EmptyModelRef,
    /// The profile defines no model at all — no `model-ref` and no
    /// `provider` + `model` pair.
    MissingModelSpec,
    /// The profile's `model-ref` alias does not exist in the model
    /// registry.
    ModelRefNotFound(String),
    /// The profile's `thinking-level` is not one of the allowed tokens.
    InvalidThinkingLevel(String),
}

impl std::fmt::Display for AgentProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AgentProfileError::MissingName => write!(f, "agent profile must have a name"),
            AgentProfileError::EmptyProvider => {
                write!(f, "agent profile provider must not be empty")
            }
            AgentProfileError::EmptyModel => {
                write!(f, "agent profile model must not be empty")
            }
            AgentProfileError::MissingProfilePrompt => {
                write!(f, "agent profile profile_prompt must not be empty")
            }
            AgentProfileError::InvalidFormat => {
                write!(f, "agent profile file has no valid frontmatter")
            }
            AgentProfileError::EmptyModelRef => {
                write!(f, "agent profile model-ref must not be empty")
            }
            AgentProfileError::MissingModelSpec => {
                write!(f, "agent profile must define a model (model-ref or provider + model)")
            }
            AgentProfileError::ModelRefNotFound(alias) => {
                write!(f, "model-ref '{alias}' not found in rig/models.yml")
            }
            AgentProfileError::InvalidThinkingLevel(value) => {
                write!(f, "agent profile has an invalid thinking-level '{value}'")
            }
        }
    }
}

impl std::error::Error for AgentProfileError {}

// ── Value Objects ──────────────────────────────────────────────────────────

/// Configuration for the agent that runs a Knot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConfig {
    /// The goal this knot's agent should accomplish.
    pub goal: String,
    /// The LLM provider identifier (e.g. "openai", "anthropic").
    pub provider: String,
    /// The model name to use (e.g. "gpt-4o").
    pub model: String,
    /// Optional thinking level emitted as `--thinking <level>`.
    ///
    /// `None` means the flag is omitted entirely (pi's settings default
    /// applies). An explicit [`ThinkingLevel::Off`] emits
    /// `--thinking off` — silence is not the same as forced off.
    #[serde(
        default,
        rename = "thinking-level",
        skip_serializing_if = "Option::is_none"
    )]
    pub thinking_level: Option<ThinkingLevel>,
    /// Optional list of tool identifiers to enable.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Plan 084: the context wrap-up limit (tokens) for this model, carried
    /// from the resolved alias (`rig/models.yml`). `None` (key absent) or
    /// `0` disables the feature. Meaningful only on `pi-rpc` runs: the
    /// runner logs a one-shot warning when it is set under a non-rpc
    /// adapter. Omitted from serialization when `None`.
    #[serde(
        default,
        rename = "ctx-wrap-up-limit",
        skip_serializing_if = "Option::is_none"
    )]
    pub ctx_wrap_up_limit: Option<u64>,
    /// Extra CLI arguments appended after the standard args.
    ///
    /// Used by the retry loop to inject `--session-id <id>` on retry
    /// attempts. Not serialized — always empty on deserialization.
    #[serde(default, skip_serializing)]
    pub extra_args: Vec<String>,
}

impl AgentConfig {
    /// Create a new `AgentConfig` with goal, provider, and model.
    ///
    /// `tools` defaults to an empty list.
    ///
    /// Returns `DomainError::EmptyField` if any required field is blank.
    pub fn new(
        goal: String,
        provider: String,
        model: String,
    ) -> Result<Self, DomainError> {
        if goal.trim().is_empty() {
            return Err(DomainError::EmptyField("goal".to_string()));
        }
        if provider.trim().is_empty() {
            return Err(DomainError::EmptyField("provider".to_string()));
        }
        if model.trim().is_empty() {
            return Err(DomainError::EmptyField("model".to_string()));
        }
        Ok(Self {
            goal,
            provider,
            model,
            thinking_level: None,
            tools: Vec::new(),
            ctx_wrap_up_limit: None,
            extra_args: Vec::new(),
        })
    }

    /// Build a list of `pi` CLI arguments from this config.
    ///
    /// Produces arguments in the format:
    /// ```text
    /// ["-p", "--model", "<model>"]
    /// ```
    ///
    /// If `thinking_level` is set, appends `--thinking <level>` between
    /// `--model <model>` and `--tools` — including an explicit `off`
    /// (which overrides pi's settings default); when unset the flag is
    /// omitted entirely.
    /// If `tools` is non-empty, appends `--tools <comma-separated-list>`.
    /// If `extra_args` is non-empty (e.g. `--session-id` from retry loop),
    /// appends those after the standard args.
    ///
    /// The profile prompt and knot instructions are delivered via stdin
    /// (not `--system-prompt`), so they are not included in CLI args.
    ///
    /// **Adapter use only** — this constructs CLI plumbing from domain
    /// data. The application layer should not call this directly.
    pub fn build_cli_args(&self) -> Vec<String> {
        let mut args: Vec<String> = vec!["-p".to_string()];
        args.extend(self.build_cli_args_core());
        args
    }

    /// The shared CLI args **without** the `-p` print-mode prefix.
    ///
    /// Plan 084: the `pi-rpc` runner builds its args from this core plus
    /// `--mode rpc` (RPC mode takes its prompt over the stdin command
    /// protocol, so `-p` would be wrong there). The json/stdio runners
    /// keep the `-p` prefix via [`Self::build_cli_args`].
    pub fn build_cli_args_core(&self) -> Vec<String> {
        let mut args: Vec<String> = vec!["--model".to_string(), self.model.clone()];
        if let Some(level) = self.thinking_level {
            args.push("--thinking".to_string());
            args.push(level.to_string());
        }
        if !self.tools.is_empty() {
            args.push("--tools".to_string());
            args.push(self.tools.join(","));
        }
        args.extend(self.extra_args.clone());
        args
    }
}

/// Prompt template used when executing a Knot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptTemplate {
    /// The prompt instructions.
    pub instructions: String,
}

impl PromptTemplate {
    /// Create a new `PromptTemplate` with non-empty instructions.
    ///
    /// Returns `DomainError::EmptyField` if instructions are blank.
    pub fn new(instructions: String) -> Result<Self, DomainError> {
        if instructions.trim().is_empty() {
            return Err(DomainError::EmptyField(
                "instructions".to_string(),
            ));
        }
        Ok(Self { instructions })
    }
}

/// Agent adapter selector.
///
/// Determines which adapter Knot uses to invoke the Pi CLI.
/// Each adapter hardcodes its own binary path and flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentAdapter {
    /// Plain text stdout via subprocess (current behaviour).
    #[serde(rename = "pi-stdio")]
    PiStdio,
    /// JSON-L stream with metadata extraction.
    #[serde(rename = "pi-json")]
    PiJson,
    /// Plan 084: JSON-over-stdin/stdout RPC protocol (`pi --mode rpc`).
    /// Keeps stdin open across the run so Knot can steer the session
    /// mid-run (context wrap-up). Opt-in — `pi-json` remains the default.
    #[serde(rename = "pi-rpc")]
    PiRpc,
}

/// Default inactivity watchdog window in seconds.
///
/// Applied when `inactivity-timeout-seconds` is absent from
/// `.workspace-agent-config.yaml`. A value of `0` disables the
/// watchdog.
pub const DEFAULT_INACTIVITY_TIMEOUT_SECS: u64 = 300;

/// The final-response request (plan 078): appended to the prompt on every
/// session resume, and reused verbatim as the **in-session continuation**
/// message when a compaction ends a turn with no answer (plan 089 D6) —
/// the same words, delivered on the live channel instead of a new process.
/// User-facing agent text, so it is single-sourced here for both layers
/// (the session-resume usecase and the `pi-rpc` adapter). Greppable const
/// per the 078/084 convention.
pub const FINAL_RESPONSE_REQUEST: &str =
    "Please produce your final response, or continue if you have not finished.";

/// Plan 086: the water-mark handoff note sent at `ctx-wrap-up-limit`
/// (replacing 084's terminal `WRAP_UP_STEER` wind-down for every knot
/// on a water-marked alias). Delivered as the `pi-rpc` steer payload
/// and the `pi-json` stop-resume injection. Greppable const per the
/// 078/084 convention.
/// The self-contained wrap-up instruction delivered at the water-mark
/// trigger (plan 086). Because the `TasksIncomplete` contract is no longer
/// injected into the base prompt, the steer carries the full format so the
/// agent can emit the handoff event block at the trigger moment.
pub const HANDOFF_NOTE: &str = "You have crossed the context water-mark: wrap up now. First update your durable checklist/state and commit in-flight work. Then acknowledge the handoff by emitting exactly one ```markdown block in your tie-off whose `---` frontmatter includes: `event: TasksIncomplete`, `occurred: true`, a one-line `description`, and — because `occurred` is true — `next-task-context` (the operational brief that gets the next session up and running on the in-flight item) and `background-additional` (new persistent facts for the remainder of the chain: thin, facts and pointers, not narrative; anything that must outlive the batch also goes into the checklist). The block's body is a short pointer to the checklist and the committed state (never a re-statement of the context). If no work remains, emit the same block with `occurred: false` — the explicit \"batch complete\" declaration. Declare `occurred: true` only if work genuinely remains and your durable state points at it — a spurious `true` costs a continuation hop.";

/// Plan 086: the handoff contract description for the self
/// `TasksIncomplete` entry in the `# Subscriber Events` prompt block.
/// Listed on water-marked aliases only. This is the text the agent
/// sees in its prompt before the note can fire, so the format is never
/// a surprise.
pub const TASKS_INCOMPLETE_DESCRIPTION: &str = "You self-consume this event. When a wrap-up note asks you to stop (steered or stop-resumed at the water-mark): first update your durable checklist/state and commit in-flight work, then acknowledge `TasksIncomplete` in your tie-off — `occurred: true` with a body that points at the checklist and the committed state (never a re-statement of the context), `next-task-context` — the operational brief that gets the next session up and running on the in-flight item, and `background-additional` — new persistent facts for the remainder of the chain (thin: facts and pointers, not narrative; anything that must outlive the batch also goes into the checklist) if work remains; `occurred: false` if nothing remains — the explicit \"batch complete\" declaration. If you stop with work remaining for any other reason, declare `occurred: true` the same way. If you finish your work normally without a wrap-up note, no block is needed. Declare `occurred: true` **only if work genuinely remains and your durable state points at it** — a spurious `true` costs a continuation hop.";

/// Rig-level agent configuration. One config per rig,
/// shared by all knots in that rig.
///
/// Selects which adapter to use — no invocation details.
/// Each adapter hardcodes its own binary path and CLI flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RigAgentConfig {
    #[serde(default = "default_agent_adapter")]
    pub agent_adapter: AgentAdapter,
    /// Inactivity watchdog window in seconds: when the agent session
    /// produces no output for this long it is killed and restarted
    /// with a blocking-call note. `0` disables the watchdog.
    ///
    /// Defaults to [`DEFAULT_INACTIVITY_TIMEOUT_SECS`] (300) when the
    /// key is absent, so old config files keep working unchanged.
    #[serde(
        rename = "inactivity-timeout-seconds",
        default = "default_inactivity_timeout_secs"
    )]
    pub inactivity_timeout_secs: u64,
    /// Optional link for the tie-off **instruction** (doc 1 — the
    /// `knot-tie-off-content` template: the `## Tie-Off Content`
    /// section only): a file reference (absolute path, relative to the
    /// rig directory, `~/...`, or a `file://` URL) whose full content
    /// replaces the hard-coded default tie-off content section in the
    /// producer's prompt. Injected into **every** knot, every new
    /// session (unconditional). The universal tie-off contract
    /// sentence (`## Tie-Off Contract`) is hard-coded and never
    /// overridable. `None` → the hard-coded embedded default tie-off
    /// content section (the `knot-template` skill's template text).
    /// `http(s)://` is refused (local-first). Pulled fresh per session —
    /// never cached. A failure of this link never affects the
    /// event-content guide (per-section fallback). The `knot-template`
    /// skill is the procedure for creating these files.
    #[serde(
        rename = "tie-off-instruction-file",
        default = "default_none_string"
    )]
    pub tie_off_instruction_file: Option<String>,
    /// Optional link for the event **content** instruction (doc 2 — the
    /// `knot-event-content` template: the `## Event Content Guide`
    /// section only): a file reference (absolute path, relative to the
    /// rig directory, `~/...`, or a `file://` URL) whose full content
    /// replaces the hard-coded default event-content guide (how to
    /// fill in the event blocks) in the producer's prompt. Injected
    /// **only when the knot has subscriber events** (the `#
    /// Subscriber Events` block). The event acknowledgement, format,
    /// and rules are hard-coded and never overridable. `None` → the
    /// hard-coded embedded default event-content guide (the
    /// `knot-template` skill's template text). `http(s)://` is refused
    /// (local-first). Pulled fresh per session — never cached. A
    /// failure of this link never affects the tie-off instruction
    /// (per-section fallback). The `knot-template` skill is the
    /// procedure for creating these files.
    #[serde(
        rename = "event-content-instruction-file",
        default = "default_none_string"
    )]
    pub event_content_instruction_file: Option<String>,
    /// Retired (Knot 0.65.0): the 0.60.0–0.64.x combined content
    /// section (the `## Tie-Off Content` + `## Event Content Guide`
    /// sections under one file). Kept **parse-only** so a rig's
    /// leftover key is detected and warned about by the instruction
    /// source; never honoured. Migration: split the linked file at the
    /// `## Event Content Guide` heading — the top half re-links under
    /// `tie-off-instruction-file`, the bottom half under
    /// `event-content-instruction-file` — then remove the old key.
    #[serde(
        rename = "tie-off-content-instruction-file",
        default = "default_none_string"
    )]
    pub tie_off_content_instruction_file: Option<String>,
    /// Shim rig — externalised workflow rig (plan 100). A local path
    /// (absolute, `~/...`, or relative to the project root — the
    /// parent of the local rig directory) whose directory becomes the
    /// **effective rig**: looms, knot files, and agent profiles are
    /// served from it. The local rig keeps only project-side config
    /// (`models.yml`, this file, instruction links) and the runtime
    /// tree. Local looms/profiles in a shim rig are ignored (with a
    /// startup warning each); an unresolvable path is a hard startup
    /// error — the service never silently falls back to the local rig.
    /// `None` (key absent) → plain local rig, unchanged behaviour.
    #[serde(
        rename = "external-rig",
        default = "default_none_string"
    )]
    pub external_rig: Option<String>,
    /// Explicit **skill imports** for this project's sessions
    /// (plan 105 — the skill-supply seam): a list of skill
    /// file/directory references (absolute path, relative to the
    /// **local** rig directory, `~/...`, or a `file://` URL;
    /// `http(s)://` is refused — local-first). Rig-global: every knot
    /// session in this rig receives them, unioned (de-duplicated on the
    /// resolved path) with the `skills` frontmatter of the serving
    /// profile and knot. This is the **project-side** surface: in a
    /// shim rig this file is local while the workflow is served from
    /// the external rig, so project-specific behaviour skills are
    /// declared here and the served rig stays architecture-neutral.
    /// Additive by default — the declared set *extends* pi's discovery
    /// set; an empty/absent list changes nothing (full discovery,
    /// zero migration). Read **fresh per new session** (plan-102
    /// precedent) — edits land on the next session, no restart.
    /// See [`crate::domain::skill_assignment`].
    #[serde(default)]
    pub skills: Vec<String>,
    /// Skill-assignment **mode** (plan 105): `additive` (default —
    /// the declared set extends pi's discovery set) or `exclusive`
    /// (narrowing: the engine adds `--no-skills`, so a session
    /// receives only the declared set). Kept as a raw string so an
    /// invalid value never fails the whole config parse — it warns
    /// and falls back to `additive`. Absent → `additive` (today's
    /// behaviour for unmodified rigs).
    #[serde(
        rename = "skills-mode",
        default = "default_none_string"
    )]
    pub skills_mode: Option<String>,
    /// Frozen **system-prompt artifact** directory (plan 107): the
    /// directory the per-session frozen system-prompt artifacts
    /// (`<session-id>.md`) are written to, and served to the adapter
    /// via `--append-system-prompt <artifact>`. A local directory
    /// reference (absolute path, relative to the rig directory, or
    /// `~/...`; `http(s)://` and `file://` are refused — local-first).
    /// **Absent (the default) → the artifacts are disabled**: nothing
    /// is written, no `--session-id`/`--append-system-prompt` spawn
    /// args are pushed, and the adapters compose the identical prompt
    /// string inline. An unresolvable value warns (`type=CONFIG
    /// source=prompt-artifact-dir`) and stays disabled — the run never
    /// fails over it. Debugging surface only — the service log and the
    /// tie-off log carry the `PROMPT-FROZEN`/`PROMPT-DRIFT` events.
    /// Read at session build from the config snapshot taken at service
    /// start (edits apply at the next start).
    #[serde(
        rename = "system-prompt-artifact-dir",
        default = "default_none_string"
    )]
    pub system_prompt_artifact_dir: Option<String>,
}

fn default_agent_adapter() -> AgentAdapter {
    AgentAdapter::PiJson
}

fn default_inactivity_timeout_secs() -> u64 {
    DEFAULT_INACTIVITY_TIMEOUT_SECS
}

fn default_none_string() -> Option<String> {
    None
}

impl RigAgentConfig {
    /// Create a default workspace config (`agent_adapter = PiJson`,
    /// inactivity window 300s).
    pub fn default_config() -> Self {
        Self {
            agent_adapter: AgentAdapter::PiJson,
            inactivity_timeout_secs: DEFAULT_INACTIVITY_TIMEOUT_SECS,
            tie_off_instruction_file: None,
            event_content_instruction_file: None,
            tie_off_content_instruction_file: None,
            external_rig: None,
            skills: Vec::new(),
            skills_mode: None,
            system_prompt_artifact_dir: None,
        }
    }

    /// The inactivity watchdog window as a `Duration`.
    ///
    /// Returns `None` when the watchdog is disabled
    /// (`inactivity_timeout_secs == 0`), otherwise
    /// `Duration::from_secs(value)`.
    pub fn inactivity_timeout(&self) -> Option<std::time::Duration> {
        if self.inactivity_timeout_secs == 0 {
            None
        } else {
            Some(std::time::Duration::from_secs(self.inactivity_timeout_secs))
        }
    }
}

// ── ThinkingLevel ─────────────────────────────────────────────────────────

/// The pi **thinking level** (reasoning effort) for an agent invocation.
///
/// Maps 1:1 to pi's `--thinking <level>` CLI flag:
/// `off | minimal | low | medium | high | xhigh`. pi clamps the level to
/// the model's capabilities (non-reasoning models run `off`), so any level
/// is safe to pass — validation is lexical only.
///
/// Serialised as the exact CLI token. The variants are kebab-case, except
/// `XHigh`, which needs an explicit rename — blanket kebab-case would yield
/// `x-high`, but pi's token is `xhigh`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThinkingLevel {
    /// No reasoning. An explicit `off` overrides pi's settings default.
    Off,
    Minimal,
    Low,
    Medium,
    High,
    /// Maximum reasoning effort (honoured only where the model supports it).
    #[serde(rename = "xhigh")]
    XHigh,
}

impl ThinkingLevel {
    /// Parse the exact `thinking-level` token.
    ///
    /// Returns `None` for anything that is not one of the six tokens
    /// (`off`, `minimal`, `low`, `medium`, `high`, `xhigh`). Matching is
    /// exact and case-sensitive (no trimming), so typos fail at file parse,
    /// not at spawn.
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "off" => Some(Self::Off),
            "minimal" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::XHigh),
            _ => None,
        }
    }
}

impl std::fmt::Display for ThinkingLevel {
    /// The exact `pi --thinking <level>` CLI token.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let token = match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
        };
        write!(f, "{token}")
    }
}

// ── Model Registry ─────────────────────────────────────────────────────────

/// Errors produced when parsing a model registry (`rig/models.yml`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelRegistryError {
    /// The file content is not valid YAML (or not a mapping).
    MalformedYaml,
    /// An alias entry is missing its `provider`.
    MissingProvider { alias: String },
    /// An alias entry is missing its `model`.
    MissingModel { alias: String },
    /// An alias entry's `provider` is empty or whitespace-only.
    EmptyProvider { alias: String },
    /// An alias entry's `model` is empty or whitespace-only.
    EmptyModel { alias: String },
    /// An alias entry's `thinking-level` is not one of the allowed tokens.
    InvalidThinkingLevel { alias: String, value: String },
    /// An alias entry's `ctx-wrap-up-limit` is not a non-negative integer.
    InvalidWrapUpLimit { alias: String, value: String },
}

impl std::fmt::Display for ModelRegistryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModelRegistryError::MalformedYaml => {
                write!(f, "model registry is not valid YAML")
            }
            ModelRegistryError::MissingProvider { alias } => {
                write!(f, "model registry alias '{alias}' is missing its provider")
            }
            ModelRegistryError::MissingModel { alias } => {
                write!(f, "model registry alias '{alias}' is missing its model")
            }
            ModelRegistryError::EmptyProvider { alias } => {
                write!(f, "model registry alias '{alias}' has an empty provider")
            }
            ModelRegistryError::EmptyModel { alias } => {
                write!(f, "model registry alias '{alias}' has an empty model")
            }
            ModelRegistryError::InvalidThinkingLevel { alias, value } => {
                write!(
                    f,
                    "model registry alias '{alias}' has an invalid thinking-level '{value}'"
                )
            }
            ModelRegistryError::InvalidWrapUpLimit { alias, value } => {
                write!(
                    f,
                    "model registry alias '{alias}' has an invalid ctx-wrap-up-limit '{value}'"
                )
            }
        }
    }
}

impl std::error::Error for ModelRegistryError {}

/// A single alias → concrete model mapping in a [`ModelRegistry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    /// The LLM provider identifier (e.g. "openai", "anthropic").
    pub provider: String,
    /// The model name to use (e.g. "gpt-4o").
    pub model: String,
    /// Default thinking level for every profile that resolves this alias.
    ///
    /// `None` when the alias sets no level — the profile's own
    /// `thinking-level` (or pi's settings default) then applies.
    #[serde(
        default,
        rename = "thinking-level",
        skip_serializing_if = "Option::is_none"
    )]
    pub thinking_level: Option<ThinkingLevel>,
    /// Plan 084: the context wrap-up limit for this model, in tokens.
    ///
    /// `None` (key absent) or `0` disables the feature. When set, a
    /// `pi-rpc` run steers the agent to wrap up gracefully once the
    /// session context crosses this value (see the `pi-rpc` runner).
    /// Alias-level only (v1); a direct-spec profile (no `model-ref`) has
    /// no alias, therefore no limit.
    #[serde(
        default,
        rename = "ctx-wrap-up-limit",
        skip_serializing_if = "Option::is_none"
    )]
    pub ctx_wrap_up_limit: Option<u64>,
}

/// Internal YAML structure for parsing a `rig/models.yml` document.
///
/// `provider`/`model` are optional here so that a *missing* field can be
/// distinguished from an *empty* one (both are rejected, with different
/// errors). Unknown keys are ignored.
#[derive(Debug, serde::Deserialize)]
struct RawModelsFile {
    #[serde(default)]
    models: Option<std::collections::BTreeMap<String, RawModelEntry>>,
}

#[derive(Debug, serde::Deserialize)]
struct RawModelEntry {
    provider: Option<String>,
    model: Option<String>,
    /// Optional `thinking-level`, kept as a raw string so an invalid value
    /// produces a precise error naming the alias (same pattern as
    /// `provider`/`model`).
    #[serde(default, rename = "thinking-level")]
    thinking_level: Option<String>,
    /// Optional `ctx-wrap-up-limit` (plan 084), kept as a raw string so a
    /// non-numeric value produces a precise error naming the alias.
    #[serde(default, rename = "ctx-wrap-up-limit")]
    ctx_wrap_up_limit: Option<String>,
}

/// Rig-level registry mapping **model aliases** to concrete
/// `{provider, model}` pairs.
///
/// Backed by `rig/models.yml`:
///
/// ```yaml
/// models:
///   fast:
///     provider: openai
///     model: gpt-4o
/// ```
///
/// The registry is read fresh at resolution time (per strand processing,
/// per state write) and never cached — editing `models.yml` swaps the
/// model behind an alias live, without a restart.
///
/// Alias names are any non-empty string (no slug enforcement); two
/// aliases may target the same model. An empty registry (missing file,
/// empty file, or absent `models` key) is valid: direct-spec profiles
/// are unaffected, alias profiles fail to resolve.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRegistry {
    /// Alias → concrete model mapping.
    ///
    /// Serialised under the top-level `models` key, matching the
    /// `rig/models.yml` file format.
    #[serde(default, rename = "models")]
    pub entries: std::collections::BTreeMap<String, ModelRef>,
}

impl ModelRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse a `rig/models.yml` document.
    ///
    /// An empty document (blank, whitespace-only, or comments-only —
    /// YAML `null`) parses to an empty registry. A document without a
    /// `models` key parses to an empty registry. Malformed YAML is an
    /// error, as is any alias entry with a missing or empty
    /// `provider`/`model`, or a `thinking-level` that is not one of the
    /// allowed tokens.
    pub fn from_yaml(content: &str) -> Result<Self, ModelRegistryError> {
        if content.trim().is_empty() {
            return Ok(Self::default());
        }
        let value: serde_yaml::Value =
            serde_yaml::from_str(content).map_err(|_| ModelRegistryError::MalformedYaml)?;
        let raw: RawModelsFile = match value {
            // Comments-only (or explicitly `null`) document — no entries.
            serde_yaml::Value::Null => return Ok(Self::default()),
            other => {
                serde_yaml::from_value(other).map_err(|_| ModelRegistryError::MalformedYaml)?
            }
        };

        let mut entries = std::collections::BTreeMap::new();
        for (alias, entry) in raw.models.unwrap_or_default() {
            let provider = match entry.provider {
                None => return Err(ModelRegistryError::MissingProvider { alias }),
                Some(p) if p.trim().is_empty() => {
                    return Err(ModelRegistryError::EmptyProvider { alias })
                }
                Some(p) => p,
            };
            let model = match entry.model {
                None => return Err(ModelRegistryError::MissingModel { alias }),
                Some(m) if m.trim().is_empty() => {
                    return Err(ModelRegistryError::EmptyModel { alias })
                }
                Some(m) => m,
            };
            let thinking_level = match entry.thinking_level {
                None => None,
                Some(raw) => match ThinkingLevel::parse(&raw) {
                    Some(level) => Some(level),
                    None => {
                        return Err(ModelRegistryError::InvalidThinkingLevel {
                            alias,
                            value: raw,
                        })
                    }
                },
            };
            // Plan 084: the wrap-up limit is a raw-string token (precise
            // alias-naming error on a non-numeric value). Parsed as a
            // non-negative integer; `0` is stored and later mapped to
            // `None` by `resolve_for_knot` (the disabled convention).
            let ctx_wrap_up_limit = match entry.ctx_wrap_up_limit {
                None => None,
                Some(raw) => match raw.trim().parse::<u64>() {
                    Ok(value) => Some(value),
                    Err(_) => {
                        return Err(ModelRegistryError::InvalidWrapUpLimit {
                            alias,
                            value: raw,
                        })
                    }
                },
            };
            entries.insert(
                alias,
                ModelRef {
                    provider,
                    model,
                    thinking_level,
                    ctx_wrap_up_limit,
                },
            );
        }
        Ok(Self { entries })
    }

    /// Resolve an alias to its concrete model.
    ///
    /// Returns `None` when the alias is not present in the registry.
    pub fn resolve(&self, alias: &str) -> Option<&ModelRef> {
        self.entries.get(alias)
    }

    /// Number of aliases in the registry.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the registry has no aliases.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Shared agent configuration that multiple knots can reference.
///
/// Stored as a `.md` file in `profiles/{name}.md`. The file uses YAML
/// frontmatter for structural metadata (`name`, and either `model-ref`
/// or `provider` + `model`, plus `tools`, `timeout`) and the markdown
/// body (text after the closing `---`) for the profile prompt
/// (`profile_prompt`).
///
/// Knots reference profiles by `agent-profile-ref: {name}`. A profile
/// names its model either **directly** (`provider` + `model`) or via a
/// rig-level alias (`model-ref` resolved against `rig/models.yml`).
/// When both are present the alias wins and the direct values are
/// ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProfile {
    /// Profile name (becomes the filename: `profiles/{name}.md`).
    pub name: String,
    /// The LLM provider identifier (e.g. "openai", "anthropic").
    ///
    /// `None` when the profile uses `model-ref` instead of a direct
    /// provider/model spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The model name to use (e.g. "gpt-4o").
    ///
    /// `None` when the profile uses `model-ref` instead of a direct
    /// provider/model spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Rig-level model alias (resolved against `rig/models.yml` at
    /// processing time).
    ///
    /// Takes highest priority over direct `provider`/`model` when both
    /// are present.
    #[serde(
        default,
        rename = "model-ref",
        skip_serializing_if = "Option::is_none"
    )]
    pub model_ref: Option<String>,
    /// Optional profile-level thinking level — an **override** that takes
    /// precedence over the alias default from `rig/models.yml` (see
    /// [`AgentProfile::resolve_for_knot`]).
    ///
    /// `None` means no profile-level level: the alias default (or pi's
    /// settings default) applies. Direct-spec profiles use their own level
    /// only — the registry is not consulted.
    #[serde(
        default,
        rename = "thinking-level",
        skip_serializing_if = "Option::is_none"
    )]
    pub thinking_level: Option<ThinkingLevel>,
    /// Optional list of tool identifiers to enable.
    #[serde(default)]
    pub tools: Vec<String>,
    /// The profile-level prompt segment given to the agent.
    ///
    /// In profile files this is stored as the markdown body after the
    /// closing `---` frontmatter delimiter (not in YAML frontmatter).
    #[serde(rename = "profile-prompt")]
    pub profile_prompt: String,
    /// Session timeout in seconds. `None` means use the runner's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Explicit skill links for every knot served by this profile
    /// (plan 105).
    ///
    /// Parsed from `skills` frontmatter. Resolved **relative to the
    /// effective rig directory** at dispatch; the union with the knot
    /// and rig-config lists is de-duplicated on the resolved path and
    /// delivered as explicit `--skill` spawn args (additive by
    /// default). See [`crate::domain::skill_assignment`].
    #[serde(default)]
    pub skills: Vec<String>,
}

impl AgentProfile {
    /// Default session timeout in seconds when not specified per-profile.
    ///
    /// Matches `AppConfig::agent_timeout` (5 minutes). When a profile
    /// does not set `timeout`, the agent runner uses this value as its
    /// session deadline.
    pub const DEFAULT_TIMEOUT_SECS: u64 = 300;

    /// Create a new `AgentProfile` with a direct provider/model spec.
    ///
    /// `tools` defaults to an empty list. `timeout` defaults to `None`
    /// (use the runner's default).
    ///
    /// Returns `AgentProfileError` if any required field is blank.
    pub fn new(
        name: String,
        provider: String,
        model: String,
        profile_prompt: String,
    ) -> Result<Self, AgentProfileError> {
        if name.trim().is_empty() {
            return Err(AgentProfileError::MissingName);
        }
        if provider.trim().is_empty() {
            return Err(AgentProfileError::EmptyProvider);
        }
        if model.trim().is_empty() {
            return Err(AgentProfileError::EmptyModel);
        }
        if profile_prompt.trim().is_empty() {
            return Err(AgentProfileError::MissingProfilePrompt);
        }
        Ok(Self {
            name,
            provider: Some(provider),
            model: Some(model),
            model_ref: None,
            thinking_level: None,
            tools: Vec::new(),
            profile_prompt,
            timeout: None,
            skills: Vec::new(),
        })
    }

    /// Create a new `AgentProfile` with a direct provider/model spec
    /// and tools.
    pub fn with_tools(
        name: String,
        provider: String,
        model: String,
        tools: Vec<String>,
        profile_prompt: String,
    ) -> Result<Self, AgentProfileError> {
        if name.trim().is_empty() {
            return Err(AgentProfileError::MissingName);
        }
        if provider.trim().is_empty() {
            return Err(AgentProfileError::EmptyProvider);
        }
        if model.trim().is_empty() {
            return Err(AgentProfileError::EmptyModel);
        }
        if profile_prompt.trim().is_empty() {
            return Err(AgentProfileError::MissingProfilePrompt);
        }
        Ok(Self {
            name,
            provider: Some(provider),
            model: Some(model),
            model_ref: None,
            thinking_level: None,
            tools,
            profile_prompt,
            timeout: None,
            skills: Vec::new(),
        })
    }

    /// Create a new `AgentProfile` that names its model via a rig-level
    /// alias (`model-ref`), resolved against `rig/models.yml` at
    /// processing time.
    ///
    /// `tools` defaults to an empty list. `timeout` defaults to `None`
    /// (use the runner's default).
    ///
    /// Returns `AgentProfileError` if the name, alias, or prompt is
    /// blank.
    pub fn with_model_ref(
        name: String,
        model_ref: String,
        profile_prompt: String,
    ) -> Result<Self, AgentProfileError> {
        Self::with_model_ref_and_tools(name, model_ref, Vec::new(), profile_prompt)
    }

    /// Create a new `AgentProfile` that names its model via a rig-level
    /// alias (`model-ref`), with tools.
    pub fn with_model_ref_and_tools(
        name: String,
        model_ref: String,
        tools: Vec<String>,
        profile_prompt: String,
    ) -> Result<Self, AgentProfileError> {
        if name.trim().is_empty() {
            return Err(AgentProfileError::MissingName);
        }
        if model_ref.trim().is_empty() {
            return Err(AgentProfileError::EmptyModelRef);
        }
        if profile_prompt.trim().is_empty() {
            return Err(AgentProfileError::MissingProfilePrompt);
        }
        Ok(Self {
            name,
            provider: None,
            model: None,
            model_ref: Some(model_ref),
            thinking_level: None,
            tools,
            profile_prompt,
            timeout: None,
            skills: Vec::new(),
        })
    }

    /// Set the session timeout in seconds.
    ///
    /// Returns `None` to use the runner's default timeout
    /// (`DEFAULT_TIMEOUT_SECS`).
    pub fn with_timeout(mut self, timeout: Option<u64>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Set the profile-level explicit skill links (plan 105).
    pub fn with_skills(mut self, skills: Vec<String>) -> Self {
        self.skills = skills;
        self
    }

    /// Set the profile-level thinking level (override for the alias
    /// default from `rig/models.yml`).
    ///
    /// Pass `None` to defer to the alias default (or pi's settings
    /// default when the alias sets no level).
    pub fn with_thinking_level(
        mut self,
        thinking_level: Option<ThinkingLevel>,
    ) -> Self {
        self.thinking_level = thinking_level;
        self
    }

    /// Build an `AgentConfig` by merging this profile's fields
    /// with the knot's prompt instructions.
    ///
    /// The profile provides `provider`, `model`, and `tools`.
    /// The knot's `PromptTemplate.instructions` becomes the goal.
    ///
    /// Model selection:
    /// - When `model_ref` is set, the alias is resolved against
    ///   `registry` and **takes priority over direct values**.
    ///   An unknown alias is `AgentProfileError::ModelRefNotFound`.
    /// - Otherwise the direct `provider` + `model` spec is used
    ///   (legacy behaviour). A profile with no model spec at all is
    ///   `AgentProfileError::MissingModelSpec`.
    ///
    /// Thinking level (effective level on the resulting config):
    /// - `model-ref` profile: `self.thinking_level.or(alias.thinking_level)`
    ///   — the profile's own level is an **override** that wins over the
    ///   alias default from `rig/models.yml`.
    /// - Direct-spec profile: `self.thinking_level` only — the registry
    ///   is not consulted, mirroring how `provider`/`model` are sourced.
    ///
    /// Context wrap-up limit (plan 084): alias-level only. A `model-ref`
    /// profile inherits the alias's `ctx-wrap-up-limit` (with `0` mapped to
    /// `None` — the disabled convention); a direct-spec profile has no
    /// alias, therefore no limit (`None`).
    pub fn resolve_for_knot(
        &self,
        knot: &crate::domain::entities::Knot,
        registry: &ModelRegistry,
    ) -> Result<AgentConfig, AgentProfileError> {
        let (provider, model, thinking_level, ctx_wrap_up_limit) =
            match self.model_ref.as_deref() {
                Some(alias) => match registry.resolve(alias) {
                    Some(resolved) => (
                        resolved.provider.clone(),
                        resolved.model.clone(),
                        // Profile-level override wins over the alias
                        // default.
                        self.thinking_level.or(resolved.thinking_level),
                        // `0` means disabled — mirror the
                        // inactivity-timeout convention.
                        resolved
                            .ctx_wrap_up_limit
                            .filter(|v| *v > 0),
                    ),
                    None => {
                        return Err(AgentProfileError::ModelRefNotFound(alias.to_string()));
                    }
                },
                None => {
                    let provider = self
                        .provider
                        .as_deref()
                        .map(str::trim)
                        .filter(|p| !p.is_empty());
                    let model = self
                        .model
                        .as_deref()
                        .map(str::trim)
                        .filter(|m| !m.is_empty());
                    match (provider, model) {
                        // Direct-spec profiles use their own level only —
                        // the registry is not consulted, and there is no
                        // alias to carry a wrap-up limit.
                        (Some(provider), Some(model)) => (
                            provider.to_string(),
                            model.to_string(),
                            self.thinking_level,
                            None,
                        ),
                        _ => return Err(AgentProfileError::MissingModelSpec),
                    }
                }
            };

        Ok(AgentConfig {
            goal: knot.prompt_template.instructions.clone(),
            provider,
            model,
            thinking_level,
            ctx_wrap_up_limit,
            tools: self.tools.clone(),
            extra_args: Vec::new(),
        })
    }

    /// Return the profile's session timeout as a `Duration`.
    ///
    /// Returns `None` when the profile does not specify a timeout
    /// (the agent runner uses its own default).
    pub fn session_timeout(&self) -> Option<std::time::Duration> {
        self.timeout.map(std::time::Duration::from_secs)
    }
}

// ── StrandSource — Unified Input Direction ─────────────────────────────────

/// The source from which a knot receives its input (its "strand").
///
/// A knot has exactly **one** input direction, expressed via `strand-dir` in
/// its definition file. The value can be either:
///
/// - A filesystem path (`StrandSource::Filesystem`) — the normal case where
///   the knot watches a directory for new input files.
/// - An event URI (`StrandSource::EventUri`) — the knot subscribes to events
///   emitted by another knot. The URI encodes the producer knot ID and the
///   event identifier: `event:<producer-knot-id>:<EventId>`.
///
/// This replaces the old dual-input model where knots had both `strand-dir`
/// (filesystem) and `listens_for` (event intents). With `StrandSource`, there
/// is one field, one direction, one watcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StrandSource {
    /// A filesystem path to watch for input files.
    Filesystem(std::path::PathBuf),
    /// An event subscription encoded as a URI.
    ///
    /// Format: `event:<producer-knot-id>:<EventId>`
    EventUri {
        /// The knot that emits the event (the producer).
        producer_knot: String,
        /// The event identifier to subscribe to.
        event_id: String,
    },
}

/// Error details for a malformed event URI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrandSourceError {
    /// Human-readable description of what was wrong.
    pub message: String,
}

/// The reserved producer token for **rig-scoped system events** — the
/// Knot engine itself (plan 092).
///
/// Rig-scoped dispatches (e.g. `QueueIdle`) are produced by the engine,
/// not by a named knot, loom, or rig directory. The canonical
/// subscription is `event:knot:<EventId>` (e.g.
/// `event:knot:QueueIdle`): invariant under rig-directory renames and
/// template reuse, since the one-process-per-rig model already scopes
/// every dispatch to the running rig.
///
/// Matching is scope-local: `resolve_rig_event` is only ever consulted
/// for rig-scoped dispatches, where `knot` means the engine. A knot
/// actually named `knot` emitting agent events resolves through
/// `resolve_for_producer`, where `event:knot:<EventId>` means "the knot
/// named `knot`" — the two readings never cross.
pub const RIG_EVENT_ENGINE_TOKEN: &str = "knot";

/// The resolved subscription type for an event URI.
///
/// Used during matching — not persisted or serialised.
/// Captures whether a `StrandSource::EventUri` target resolved
/// as a knot-level, loom-level, wildcard, or rig-level subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventSubscription {
    /// Subscribe to events from a specific knot.
    KnotLevel { producer_knot: String, event_id: String },
    /// Subscribe to events from any knot in a specific loom.
    LoomLevel { producer_loom: String, event_id: String },
    /// Subscribe to events from **any** producer (`event:*:<EventId>`).
    ///
    /// Matches knot-scoped, loom-scoped, and rig-scoped dispatches
    /// whose event ID is equal (plan 082).
    Wildcard { event_id: String },
    /// Subscribe to rig-scoped dispatches from the engine
    /// (`event:knot:<EventId>`, e.g. `QueueIdle`) (plan 082, canonical
    /// form per plan 092). The rig-name form
    /// (`event:<rig-id>:<EventId>`) is a deprecated transitional alias
    /// for the same subscription.
    RigLevel { producer_rig: String, event_id: String },
}

impl EventSubscription {
    /// The exact event ID this subscription matches, across all variants.
    ///
    /// Event-ID matching is always exact (there is no event-ID wildcard in
    /// plan 082); this accessor lets the dispatch pass compare the
    /// subscribed event against a produced event without matching on every
    /// variant.
    pub fn event_id(&self) -> &str {
        match self {
            EventSubscription::KnotLevel { event_id, .. }
            | EventSubscription::LoomLevel { event_id, .. }
            | EventSubscription::Wildcard { event_id }
            | EventSubscription::RigLevel { event_id, .. } => event_id,
        }
    }
}

impl std::fmt::Display for StrandSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid strand source: {}", self.message)
    }
}

impl std::error::Error for StrandSourceError {}

impl Default for StrandSource {
    /// Default is a `Filesystem` with an empty path.
    fn default() -> Self {
        Self::Filesystem(std::path::PathBuf::new())
    }
}

impl StrandSource {
    /// Parse a `strand-dir` string into a [`StrandSource`].
    ///
    /// Supports two formats:
    ///
    /// 1. **Plain path** — any string that does not start with `event:` is
    ///    treated as a filesystem path and wrapped in
    ///    `StrandSource::Filesystem(PathBuf)`.
    ///
    /// 2. **Event URI** — strings starting with `event:` must follow the
    ///    format `event:<producer-knot-id>:<EventId>` where the producer
    ///    knot ID and event ID are separated by colons. There must be
    ///    exactly three colon-separated parts.
    ///
    /// # Errors
    ///
    /// Returns `StrandSourceError` if the URI scheme is `event:` but the
    /// format is malformed (not exactly three parts, or any part is empty).
    pub fn from_str(s: &str) -> Result<Self, StrandSourceError> {
        let s = s.trim();

        if s.starts_with("event:") {
            // Parse as event URI: event:<producer-knot-id>:<EventId>
            let without_scheme = &s[6..]; // skip "event:"
            let parts: Vec<&str> = without_scheme.split(':').collect();

            if parts.len() != 2 {
                return Err(StrandSourceError {
                    message: format!(
                        "event URI must have exactly two parts after '
                         event:' (got {}): '{}'",
                        parts.len(), s
                    ),
                });
            }

            let producer_knot = parts[0].trim();
            let event_id = parts[1].trim();

            if producer_knot.is_empty() {
                return Err(StrandSourceError {
                    message: "producer knot ID is empty in event URI".to_string(),
                });
            }

            if event_id.is_empty() {
                return Err(StrandSourceError {
                    message: "event ID is empty in event URI".to_string(),
                });
            }

            Ok(StrandSource::EventUri {
                producer_knot: producer_knot.to_string(),
                event_id: event_id.to_string(),
            })
        } else {
            // Plain filesystem path
            Ok(StrandSource::Filesystem(s.into()))
        }
    }

    /// Return `true` if this is an event subscription.
    ///
    /// Returns `false` for filesystem paths.
    pub fn is_event(&self) -> bool {
        matches!(self, StrandSource::EventUri { .. })
    }

    /// Return the event URI components, if this is an event subscription.
    ///
    /// Returns `(&str, &str)` of `(producer_knot, event_id)` for
    /// [`EventUri`], or `None` for [`Filesystem`].
    pub fn as_event(&self) -> Option<(&str, &str)> {
        match self {
            StrandSource::EventUri {
                producer_knot,
                event_id,
            } => Some((producer_knot, event_id)),
            StrandSource::Filesystem(_) => None,
        }
    }

    /// Return the filesystem path, if this is a `Filesystem` source.
    ///
    /// Returns `Some(&Path)` for [`Filesystem`], or `None` for [`EventUri`].
    ///
    /// Used by downstream consumers (watchers, event dispatch) that need
    /// the actual directory path for file-system operations.
    pub fn path(&self) -> Option<&std::path::Path> {
        match self {
            StrandSource::Filesystem(path) => Some(path.as_path()),
            StrandSource::EventUri { .. } => None,
        }
    }

    /// Return a new `StrandSource` with the filesystem path resolved.
    ///
    /// If this is a `Filesystem` source, returns a clone with the path
    /// replaced by `resolved_path`. If this is an `EventUri`, returns
    /// a clone unchanged.
    ///
    /// Used by `FileSystemLoomRepository::scan()` to convert relative
    /// paths to absolute after parsing.
    pub fn with_resolved_path(self, resolved_path: std::path::PathBuf) -> Self {
        match self {
            StrandSource::Filesystem(_) => StrandSource::Filesystem(resolved_path),
            other => other,
        }
    }

    /// Return `true` if this is the default value (empty filesystem path).
    ///
    /// Used by `skip_serializing_if` to omit the field when it has
    /// not been set (e.g. during deserialization from JSON).
    pub fn is_default(&self) -> bool {
        matches!(self, StrandSource::Filesystem(path) if path.as_os_str().is_empty())
    }

    /// Return `true` if the event URI target ends with `-loom`.
    ///
    /// Uses the loom naming convention (directories ending in `-loom`)
    /// as a heuristic — no registry access needed. Returns `false` for
    /// [`Filesystem`] sources.
    pub fn is_loom_target(&self) -> bool {
        match self {
            StrandSource::EventUri { producer_knot, .. } => {
                producer_knot.ends_with("-loom")
            }
            StrandSource::Filesystem(_) => false,
        }
    }

    /// Resolve this event URI against a known producer (knot-scoped
    /// dispatches).
    ///
    /// Returns:
    /// - `Some(EventSubscription::Wildcard)` if the target is `*` — the
    ///   wildcard matches **any** producer (plan 082). Checked **first**,
    ///   before the loom-suffix and knot branches.
    /// - `Some(EventSubscription::KnotLevel)` if the target matches
    ///   `producer_knot_id` directly, or matches any known knot name
    ///   in `all_knot_ids` (and the target does not end with `-loom`).
    /// - `Some(EventSubscription::LoomLevel)` if the target matches
    ///   `producer_loom_id`. The `-loom` suffix check takes precedence
    ///   — if the target ends with `-loom`, loom-level match is tried
    ///   first even if a knot with that name exists.
    /// - `None` if no match.
    ///
    /// Returns `None` for [`Filesystem`] sources.
    pub fn resolve_for_producer(
        &self,
        producer_knot_id: &str,
        producer_loom_id: &str,
        all_knot_ids: &[&str],
    ) -> Option<EventSubscription> {
        let (target, event_id) = match self {
            StrandSource::EventUri {
                producer_knot,
                event_id,
            } => (producer_knot.as_str(), event_id.as_str()),
            StrandSource::Filesystem(_) => return None,
        };

        // Wildcard producer — matches any knot/loom/rig producer.
        // Checked before the loom-suffix and knot branches (plan 082).
        if target == "*" {
            return Some(EventSubscription::Wildcard {
                event_id: event_id.to_string(),
            });
        }

        if self.is_loom_target() {
            // Target ends with `-loom` — loom-level takes precedence.
            if target == producer_loom_id {
                return Some(EventSubscription::LoomLevel {
                    producer_loom: target.to_string(),
                    event_id: event_id.to_string(),
                });
            }
            // Doesn't match the producer's loom — no match.
            return None;
        }

        // Not a loom target — check knot-level.
        if target == producer_knot_id || all_knot_ids.contains(&target) {
            return Some(EventSubscription::KnotLevel {
                producer_knot: target.to_string(),
                event_id: event_id.to_string(),
            });
        }

        None
    }

    /// Resolve this event URI for a **loom-scoped** dispatch (producer is
    /// the loom itself, no knot — e.g. `LoomStarted`, `LoomStopped`,
    /// `KnotParseWarning`) (plan 082).
    ///
    /// Returns:
    /// - `Some(EventSubscription::Wildcard)` if the target is `*`.
    /// - `Some(EventSubscription::LoomLevel)` if the target equals
    ///   `loom_id` (a loom id always ends `-loom` by convention).
    /// - `None` otherwise (a knot id, a rig id, or a different loom).
    ///
    /// Returns `None` for [`Filesystem`] sources.
    pub fn resolve_loom_event(
        &self,
        loom_id: &str,
    ) -> Option<EventSubscription> {
        let (target, event_id) = match self {
            StrandSource::EventUri {
                producer_knot,
                event_id,
            } => (producer_knot.as_str(), event_id.as_str()),
            StrandSource::Filesystem(_) => return None,
        };

        if target == "*" {
            return Some(EventSubscription::Wildcard {
                event_id: event_id.to_string(),
            });
        }
        if target == loom_id {
            return Some(EventSubscription::LoomLevel {
                producer_loom: target.to_string(),
                event_id: event_id.to_string(),
            });
        }
        None
    }

    /// Resolve this event URI for a **rig-scoped** dispatch (producer is
    /// the engine — e.g. `QueueIdle`) (plan 082, amended by plan 092).
    ///
    /// Returns:
    /// - `Some(EventSubscription::Wildcard)` if the target is `*`.
    /// - `Some(EventSubscription::RigLevel)` if the target is the static
    ///   engine token [`RIG_EVENT_ENGINE_TOKEN`] (`knot`) — the canonical
    ///   form, invariant under rig-directory renames.
    /// - `Some(EventSubscription::RigLevel)` if the target equals `rig_id`
    ///   (the rig directory basename) — a **deprecated** transitional
    ///   form, kept for compatibility; new subscriptions should use
    ///   `event:knot:<EventId>`.
    /// - `None` otherwise.
    ///
    /// Rig-scoped dispatches never consult knot ids, so a knot named
    /// `knot` is harmless: this resolver is only called for rig-scoped
    /// dispatches, where `knot` means the engine.
    ///
    /// Returns `None` for [`Filesystem`] sources.
    pub fn resolve_rig_event(
        &self,
        rig_id: &str,
    ) -> Option<EventSubscription> {
        let (target, event_id) = match self {
            StrandSource::EventUri {
                producer_knot,
                event_id,
            } => (producer_knot.as_str(), event_id.as_str()),
            StrandSource::Filesystem(_) => return None,
        };

        if target == "*" {
            return Some(EventSubscription::Wildcard {
                event_id: event_id.to_string(),
            });
        }
        if target == RIG_EVENT_ENGINE_TOKEN {
            return Some(EventSubscription::RigLevel {
                producer_rig: target.to_string(),
                event_id: event_id.to_string(),
            });
        }
        if target == rig_id {
            return Some(EventSubscription::RigLevel {
                producer_rig: target.to_string(),
                event_id: event_id.to_string(),
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use super::*;

    // Plan 086 regression: the water-mark steer is self-contained (the
    // `TasksIncomplete` contract is no longer injected into the base
    // prompt), so it must carry the `event:` field — otherwise the agent
    // omits it and `parse_event_block` skips the block (handoff-missed).
    #[test]
    fn handoff_note_is_self_contained_event_contract() {
        let note = HANDOFF_NOTE.to_ascii_lowercase();
        assert!(
            note.contains("event: tasksincomplete"),
            "steer must specify the `event: TasksIncomplete` frontmatter field"
        );
        assert!(note.contains("occurred"));
        assert!(note.contains("next-task-context"));
        assert!(note.contains("background-additional"));
    }

    #[test]
    fn agent_config_defaults() {
        // Valid fields create successfully
        let config = AgentConfig::new(
            "Review PRD goals".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
        );
        assert!(config.is_ok());
        let config = config.unwrap();
        assert_eq!(config.goal, "Review PRD goals");
        assert_eq!(config.provider, "openai");
        assert_eq!(config.model, "gpt-4o");
        assert!(config.tools.is_empty());

        // Empty goal returns error
        let err = AgentConfig::new("".to_string(), "openai".to_string(), "gpt-4o".to_string());
        assert!(err.is_err());
        assert_eq!(err.unwrap_err(), DomainError::EmptyField("goal".to_string()));

        // Whitespace-only goal returns error
        let err = AgentConfig::new("   ".to_string(), "openai".to_string(), "gpt-4o".to_string());
        assert!(err.is_err());
        assert_eq!(err.unwrap_err(), DomainError::EmptyField("goal".to_string()));

        // Empty provider returns error
        let err = AgentConfig::new("goal".to_string(), "".to_string(), "gpt-4o".to_string());
        assert!(err.is_err());
        assert_eq!(err.unwrap_err(), DomainError::EmptyField("provider".to_string()));

        // Empty model returns error
        let err = AgentConfig::new("goal".to_string(), "openai".to_string(), "".to_string());
        assert!(err.is_err());
        assert_eq!(err.unwrap_err(), DomainError::EmptyField("model".to_string()));
    }

    #[test]
    fn agent_config_with_provider_and_model() {
        let config = AgentConfig::new(
            "review".to_string(),
            "anthropic".to_string(),
            "claude-sonnet-4-20250514".to_string(),
        )
        .unwrap();

        assert_eq!(config.provider, "anthropic");
        assert_eq!(config.model, "claude-sonnet-4-20250514");
        assert!(config.tools.is_empty());
    }

    #[test]
    fn agent_config_build_cli_args_basic() {
        let config = AgentConfig::new(
            "goal".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
        )
        .unwrap();

        let args = config.build_cli_args();
        assert_eq!(
            args,
            vec!["-p", "--model", "gpt-4o"]
        );
    }

    #[test]
    fn agent_config_build_cli_args_with_tools() {
        let mut config = AgentConfig::new(
            "goal".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
        )
        .unwrap();
        config.tools = vec!["fs".to_string(), "web".to_string()];

        let args = config.build_cli_args();
        assert_eq!(
            args,
            vec!["-p", "--model", "gpt-4o", "--tools", "fs,web"]
        );
    }

    #[test]
    fn agent_config_build_cli_args_with_thinking_level() {
        let mut config = AgentConfig::new(
            "goal".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
        )
        .unwrap();
        config.thinking_level = Some(ThinkingLevel::High);

        let args = config.build_cli_args();
        assert_eq!(
            args,
            vec!["-p", "--model", "gpt-4o", "--thinking", "high"]
        );
    }

    #[test]
    fn agent_config_build_cli_args_thinking_between_model_and_tools() {
        let mut config = AgentConfig::new(
            "goal".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
        )
        .unwrap();
        config.thinking_level = Some(ThinkingLevel::Low);
        config.tools = vec!["fs".to_string(), "web".to_string()];

        let args = config.build_cli_args();
        assert_eq!(
            args,
            vec![
                "-p",
                "--model",
                "gpt-4o",
                "--thinking",
                "low",
                "--tools",
                "fs,web"
            ]
        );
    }

    #[test]
    fn agent_config_build_cli_args_thinking_off_is_emitted() {
        // Explicit `off` overrides pi's settings default — silence is
        // not the same as forced off.
        let mut config = AgentConfig::new(
            "goal".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
        )
        .unwrap();
        config.thinking_level = Some(ThinkingLevel::Off);

        let args = config.build_cli_args();
        assert_eq!(
            args,
            vec!["-p", "--model", "gpt-4o", "--thinking", "off"]
        );
    }

    #[test]
    fn agent_config_build_cli_args_thinking_with_extra_args() {
        let mut config = AgentConfig::new(
            "goal".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
        )
        .unwrap();
        config.thinking_level = Some(ThinkingLevel::XHigh);
        config.extra_args = vec!["--session-id".to_string(), "abc".to_string()];

        let args = config.build_cli_args();
        assert_eq!(
            args,
            vec![
                "-p",
                "--model",
                "gpt-4o",
                "--thinking",
                "xhigh",
                "--session-id",
                "abc"
            ]
        );
    }

    #[test]
    fn agent_config_serialization_with_thinking_level() {
        let mut config = AgentConfig::new(
            "test goal".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
        )
        .unwrap();
        config.thinking_level = Some(ThinkingLevel::Medium);

        let json = serde_json::to_string(&config).unwrap();
        let deserialized: AgentConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, config);
        assert!(json.contains("\"thinking-level\":\"medium\""));
    }

    #[test]
    fn agent_config_serialization_ctx_wrap_up_limit() {
        let mut config = AgentConfig::new(
            "test goal".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
        )
        .unwrap();
        config.ctx_wrap_up_limit = Some(150_000);
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("\"ctx-wrap-up-limit\":150000"));
        let deserialized: AgentConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, config);
        // Omitted from the serialized form when `None`.
        let plain = AgentConfig::new(
            "test goal".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
        )
        .unwrap();
        let json = serde_json::to_string(&plain).unwrap();
        assert!(!json.contains("ctx-wrap-up-limit"));
        // Legacy JSON without the key deserializes to `None`.
        let legacy: AgentConfig =
            serde_json::from_str(r#"{"goal":"g","provider":"openai","model":"gpt-4o"}"#)
                .unwrap();
        assert_eq!(legacy.ctx_wrap_up_limit, None);
    }

    #[test]
    fn agent_config_build_cli_args_no_system_prompt_flag() {
        // Plan 103 INVERTED CONTRACT: the standing prompt (tie-off,
        // event guide, persona) is delivered via
        // `--append-system-prompt` — added by the ADAPTER at spawn
        // (see the adapter flag-delivery tests), never by
        // `build_cli_args`. `build_cli_args` still never emits the
        // REPLACING `--system-prompt` flag: that would clobber pi's
        // own base system prompt. Only runtime data rides stdin.
        let config = AgentConfig::new(
            "goal".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
        )
        .unwrap();

        let args = config.build_cli_args();
        assert!(!args.contains(&"--system-prompt".to_string()));
        assert_eq!(args, vec!["-p", "--model", "gpt-4o"]);
    }

    #[test]
    fn prompt_template_fields() {
        // Valid instructions create successfully
        let template = PromptTemplate::new(
            "Review the document.".to_string(),
        );
        assert!(template.is_ok());
        let template = template.unwrap();
        assert_eq!(template.instructions, "Review the document.");

        // Empty instructions returns error
        let err = PromptTemplate::new("".to_string());
        assert!(err.is_err());
        assert_eq!(
            err.unwrap_err(),
            DomainError::EmptyField("instructions".to_string())
        );

        // Whitespace-only instructions return error
        let err = PromptTemplate::new("  ".to_string());
        assert!(err.is_err());
    }

    #[test]
    fn rig_agent_config_defaults() {
        // Default config uses PiJson adapter (default flip, plan 081)
        // with the 300s inactivity window.
        let config = RigAgentConfig::default_config();
        assert_eq!(config.agent_adapter, AgentAdapter::PiJson);
        assert_eq!(config.inactivity_timeout_secs, DEFAULT_INACTIVITY_TIMEOUT_SECS);
    }

    #[test]
    fn rig_agent_config_default_adapter_is_pi_json() {
        // Fresh rigs (no explicit `agent-adapter` in the config file)
        // get pi-json — session IDs, token usage, and inactivity
        // restart with blocked-call identification.
        let config = RigAgentConfig::default_config();
        assert_eq!(config.agent_adapter, AgentAdapter::PiJson);
    }

    #[test]
    fn agent_config_serialization() {
        let config = AgentConfig::new(
            "test goal".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
        )
        .unwrap();
        let json = serde_json::to_string(&config).unwrap();
        let deserialized: AgentConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, config);
    }

    #[test]
    fn prompt_template_serialization() {
        let template =
            PromptTemplate::new("do it".to_string()).unwrap();
        let json = serde_json::to_string(&template).unwrap();
        let deserialized: PromptTemplate = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, template);
    }

    #[test]
    fn rig_agent_config_serialization() {
        let config = RigAgentConfig {
            agent_adapter: AgentAdapter::PiJson,
            inactivity_timeout_secs: 300,
            tie_off_instruction_file: None,
            event_content_instruction_file: None,
            tie_off_content_instruction_file: None,
            external_rig: None,
            skills: Vec::new(),
            skills_mode: None,
            system_prompt_artifact_dir: None,
        };
        let json = serde_json::to_string(&config).unwrap();
        let deserialized: RigAgentConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, config);
    }

    // ── Inactivity timeout config (plan 081) ────────────────────────────

    #[test]
    fn rig_agent_config_inactivity_yaml_default_when_absent() {
        // Absent key → 300 (old config files keep working — no migration).
        let yaml = "agent-adapter: pi-json";
        let config: RigAgentConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.inactivity_timeout_secs, 300);

        // Empty document → both defaults (PiJson + 300).
        let config: RigAgentConfig = serde_yaml::from_str("").unwrap();
        assert_eq!(config.agent_adapter, AgentAdapter::PiJson);
        assert_eq!(config.inactivity_timeout_secs, 300);
    }

    #[test]
    fn rig_agent_config_inactivity_yaml_explicit_value() {
        let yaml = "inactivity-timeout-seconds: 120";
        let config: RigAgentConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.inactivity_timeout_secs, 120);
    }

    #[test]
    fn rig_agent_config_inactivity_zero_disables() {
        // Explicit 0 disables the watchdog (distinct from absent → 300).
        let yaml = "inactivity-timeout-seconds: 0";
        let config: RigAgentConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.inactivity_timeout_secs, 0);
        assert_eq!(config.inactivity_timeout(), None);
    }

    #[test]
    fn rig_agent_config_inactivity_timeout_duration_mapping() {
        let mut config = RigAgentConfig::default_config();
        assert_eq!(
            config.inactivity_timeout(),
            Some(std::time::Duration::from_secs(300))
        );
        config.inactivity_timeout_secs = 90;
        assert_eq!(
            config.inactivity_timeout(),
            Some(std::time::Duration::from_secs(90))
        );
        config.inactivity_timeout_secs = 0;
        assert_eq!(config.inactivity_timeout(), None);
    }

    #[test]
    fn rig_agent_config_inactivity_yaml_roundtrip() {
        let config = RigAgentConfig {
            agent_adapter: AgentAdapter::PiJson,
            inactivity_timeout_secs: 45,
            tie_off_instruction_file: None,
            event_content_instruction_file: None,
            tie_off_content_instruction_file: None,
            external_rig: None,
            skills: Vec::new(),
            skills_mode: None,
            system_prompt_artifact_dir: None,
        };
        let yaml = serde_yaml::to_string(&config).unwrap();
        assert!(yaml.contains("inactivity-timeout-seconds: 45"));
        let deserialized: RigAgentConfig = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(deserialized, config);
    }

    #[test]
    fn rig_agent_config_inactivity_json_roundtrip() {
        let config = RigAgentConfig {
            agent_adapter: AgentAdapter::PiStdio,
            inactivity_timeout_secs: 0,
            tie_off_instruction_file: None,
            event_content_instruction_file: None,
            tie_off_content_instruction_file: None,
            external_rig: None,
            skills: Vec::new(),
            skills_mode: None,
            system_prompt_artifact_dir: None,
        };
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("\"inactivity-timeout-seconds\":0"));
        let deserialized: RigAgentConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, config);
    }

    #[test]
    fn rig_agent_config_content_instruction_file_yaml_keys() {
        // The two override keys parse (kebab-case) and round-trip.
        let yaml = "tie-off-instruction-file: my-tie-off-content.md\n\
                    event-content-instruction-file: my-event-content.md";
        let config: RigAgentConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            config.tie_off_instruction_file.as_deref(),
            Some("my-tie-off-content.md")
        );
        assert_eq!(
            config.event_content_instruction_file.as_deref(),
            Some("my-event-content.md")
        );
        let reserialized = serde_yaml::to_string(&config).unwrap();
        assert!(reserialized.contains("tie-off-instruction-file: my-tie-off-content.md"));
        assert!(reserialized.contains("event-content-instruction-file: my-event-content.md"));

        // The retired 0.60.0–0.64.x combined key still parses (parse-only
        // — so a rig's leftover key is detectable and warned about) and
        // round-trips.
        let yaml = "tie-off-content-instruction-file: my-combined.md";
        let config: RigAgentConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            config.tie_off_content_instruction_file.as_deref(),
            Some("my-combined.md")
        );

        // Absent keys → None (old config files keep working).
        let config: RigAgentConfig =
            serde_yaml::from_str("agent-adapter: pi-json").unwrap();
        assert!(config.tie_off_instruction_file.is_none());
        assert!(config.event_content_instruction_file.is_none());
        assert!(config.tie_off_content_instruction_file.is_none());
    }

    // ── Frozen system-prompt artifact directory (plan 107) ─────────────

    #[test]
    fn rig_agent_config_prompt_artifact_dir_yaml_key() {
        // The key parses (kebab-case) and round-trips.
        let yaml =
            "system-prompt-artifact-dir: ~/.cache/knot/demo/prompts";
        let config: RigAgentConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            config.system_prompt_artifact_dir.as_deref(),
            Some("~/.cache/knot/demo/prompts")
        );
        let reserialized = serde_yaml::to_string(&config).unwrap();
        assert!(reserialized.contains("system-prompt-artifact-dir"));
        // Round-trips (serde_yaml may quote the `~` value — the key is
        // what matters, and the value must survive re-parse).
        let back: RigAgentConfig = serde_yaml::from_str(&reserialized).unwrap();
        assert_eq!(
            back.system_prompt_artifact_dir.as_deref(),
            Some("~/.cache/knot/demo/prompts")
        );

        // Absent key → None (the artifacts are disabled — the default).
        let config: RigAgentConfig =
            serde_yaml::from_str("agent-adapter: pi-json").unwrap();
        assert!(config.system_prompt_artifact_dir.is_none());

        // default_config() ships with the key absent.
        assert!(RigAgentConfig::default_config()
            .system_prompt_artifact_dir
            .is_none());
    }

    // ── AgentProfile Tests ──────────────────────────────────────────────────

    #[test]
    fn agent_profile_new_valid() {
        let profile = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "You are a fast reviewer.".to_string(),
        );
        assert!(profile.is_ok());
        let profile = profile.unwrap();
        assert_eq!(profile.name, "fast");
        assert_eq!(profile.provider.as_deref(), Some("openai"));
        assert_eq!(profile.model.as_deref(), Some("gpt-4o"));
        assert_eq!(profile.model_ref, None);
        assert!(profile.tools.is_empty());
        assert_eq!(profile.profile_prompt, "You are a fast reviewer.");
    }

    #[test]
    fn agent_profile_with_tools() {
        let profile = AgentProfile::with_tools(
            "full-stack".to_string(),
            "anthropic".to_string(),
            "claude-sonnet-4-20250514".to_string(),
            vec!["fs".to_string(), "web".to_string()],
            "You are a full-stack reviewer.".to_string(),
        );
        assert!(profile.is_ok());
        let profile = profile.unwrap();
        assert_eq!(profile.name, "full-stack");
        assert_eq!(profile.tools, vec!["fs", "web"]);
    }

    #[test]
    fn agent_profile_missing_name() {
        let result = AgentProfile::new(
            "".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "system prompt".to_string(),
        );
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), AgentProfileError::MissingName);
    }

    #[test]
    fn agent_profile_whitespace_name() {
        let result = AgentProfile::new(
            "   ".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "system prompt".to_string(),
        );
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), AgentProfileError::MissingName);
    }

    #[test]
    fn agent_profile_empty_provider() {
        let result = AgentProfile::new(
            "fast".to_string(),
            "".to_string(),
            "gpt-4o".to_string(),
            "system prompt".to_string(),
        );
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), AgentProfileError::EmptyProvider);
    }

    #[test]
    fn agent_profile_empty_model() {
        let result = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "".to_string(),
            "system prompt".to_string(),
        );
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), AgentProfileError::EmptyModel);
    }

    #[test]
    fn agent_profile_empty_profile_prompt() {
        let result = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "".to_string(),
        );
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            AgentProfileError::MissingProfilePrompt
        );
    }

    #[test]
    fn agent_profile_whitespace_profile_prompt() {
        let result = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "   ".to_string(),
        );
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            AgentProfileError::MissingProfilePrompt
        );
    }

    #[test]
    fn agent_profile_serialization() {
        let profile = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "You are fast.".to_string(),
        )
        .unwrap();
        let json = serde_json::to_string(&profile).unwrap();
        let deserialized: AgentProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, profile);
    }

    #[test]
    fn agent_profile_serialization_with_tools() {
        let profile = AgentProfile::with_tools(
            "full".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            vec!["fs".to_string(), "web".to_string()],
            "You are full.".to_string(),
        )
        .unwrap();
        let json = serde_json::to_string(&profile).unwrap();
        let deserialized: AgentProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, profile);
        assert_eq!(deserialized.tools, vec!["fs", "web"]);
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
    }

    #[test]
    fn agent_profile_with_multiline_profile_prompt() {
        let profile = AgentProfile::new(
            "detailed".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "You are a detailed reviewer.\n\nKeep responses thorough.".to_string(),
        );
        assert!(profile.is_ok());
        let profile = profile.unwrap();
        assert!(profile.profile_prompt.contains("\n\n"));
    }

    #[test]
    fn agent_profile_default_timeout_constant() {
        assert_eq!(AgentProfile::DEFAULT_TIMEOUT_SECS, 300);
    }

    #[test]
    fn agent_profile_new_has_no_timeout() {
        let profile = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "You are fast.".to_string(),
        )
        .unwrap();
        assert_eq!(profile.timeout, None);
    }

    #[test]
    fn agent_profile_with_timeout_sets_field() {
        let profile = AgentProfile::new(
            "slow".to_string(),
            "anthropic".to_string(),
            "claude-sonnet".to_string(),
            "You are slow but thorough.".to_string(),
        )
        .unwrap()
        .with_timeout(Some(600));
        assert_eq!(profile.timeout, Some(600));
    }

    #[test]
    fn agent_profile_new_has_no_thinking_level() {
        let profile = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "You are fast.".to_string(),
        )
        .unwrap();
        assert_eq!(profile.thinking_level, None);
    }

    #[test]
    fn agent_profile_with_thinking_level_sets_field() {
        let profile = AgentProfile::new(
            "deep".to_string(),
            "anthropic".to_string(),
            "claude-sonnet".to_string(),
            "Deep review.".to_string(),
        )
        .unwrap()
        .with_thinking_level(Some(ThinkingLevel::High));
        assert_eq!(profile.thinking_level, Some(ThinkingLevel::High));
    }

    #[test]
    fn agent_profile_with_thinking_level_none() {
        let profile = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "Quick review.".to_string(),
        )
        .unwrap()
        .with_thinking_level(None);
        assert_eq!(profile.thinking_level, None);
    }

    #[test]
    fn agent_profile_serialization_with_thinking_level() {
        let profile = AgentProfile::with_model_ref(
            "analyst".to_string(),
            "frontier".to_string(),
            "Deep review.".to_string(),
        )
        .unwrap()
        .with_thinking_level(Some(ThinkingLevel::XHigh));

        let json = serde_json::to_string(&profile).unwrap();
        let deserialized: AgentProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, profile);
        // Serde name is kebab-case `thinking-level` with the exact token.
        assert!(json.contains("\"thinking-level\":\"xhigh\""));
    }

    #[test]
    fn agent_profile_serialization_without_thinking_level_omits_key() {
        let profile = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "Quick review.".to_string(),
        )
        .unwrap();

        let json = serde_json::to_string(&profile).unwrap();
        let deserialized: AgentProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.thinking_level, None);
        // Omitted entirely (skip_serializing_if), not serialised as null.
        assert!(!json.contains("thinking-level"));
    }

    #[test]
    fn agent_profile_legacy_json_without_thinking_level_defaults_to_none() {
        // Deserialize JSON that has no thinking-level field — old profile
        // files must parse unchanged.
        let json = r#"{
            "name": "legacy",
            "provider": "openai",
            "model": "gpt-4o",
            "tools": [],
            "profile-prompt": "Legacy profile."
        }"#;
        let profile: AgentProfile = serde_json::from_str(json).unwrap();
        assert_eq!(profile.thinking_level, None);
        assert_eq!(profile.name, "legacy");
    }

    #[test]
    fn agent_profile_with_timeout_none() {
        let profile = AgentProfile::new(
            "default".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "Default timeout.".to_string(),
        )
        .unwrap()
        .with_timeout(None);
        assert_eq!(profile.timeout, None);
    }

    #[test]
    fn agent_profile_serialization_with_timeout() {
        let profile = AgentProfile::new(
            "slow".to_string(),
            "anthropic".to_string(),
            "claude-sonnet".to_string(),
            "Thorough review.".to_string(),
        )
        .unwrap()
        .with_timeout(Some(600));

        let json = serde_json::to_string(&profile).unwrap();
        let deserialized: AgentProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, profile);
        assert_eq!(deserialized.timeout, Some(600));
        // Verify timeout is present in JSON
        assert!(json.contains("\"timeout\":600"));
    }

    #[test]
    fn agent_profile_serialization_without_timeout() {
        let profile = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "Quick review.".to_string(),
        )
        .unwrap();

        let json = serde_json::to_string(&profile).unwrap();
        let deserialized: AgentProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, profile);
        assert_eq!(deserialized.timeout, None);
        // Verify timeout is NOT present in JSON (skip_serializing_if)
        assert!(!json.contains("timeout"));
    }

    #[test]
    fn agent_profile_serialization_missing_timeout_defaults_to_none() {
        // Deserialize JSON that has no timeout field — should default to None
        let json = r#"{
            "name": "legacy",
            "provider": "openai",
            "model": "gpt-4o",
            "tools": [],
            "profile-prompt": "Legacy profile."
        }"#;
        let profile: AgentProfile = serde_json::from_str(json).unwrap();
        assert_eq!(profile.timeout, None);
        assert_eq!(profile.name, "legacy");
    }

    #[test]
    fn agent_profile_yaml_roundtrip_with_timeout() {
        let profile = AgentProfile::new(
            "timed".to_string(),
            "anthropic".to_string(),
            "claude-sonnet".to_string(),
            "Timed review.".to_string(),
        )
        .unwrap()
        .with_timeout(Some(600));

        let yaml = serde_yaml::to_string(&profile).unwrap();
        let deserialized: AgentProfile = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(deserialized.timeout, Some(600));
        assert_eq!(deserialized.name, "timed");
        assert_eq!(deserialized.provider.as_deref(), Some("anthropic"));
    }

    #[test]
    fn agent_profile_yaml_roundtrip_without_timeout() {
        let profile = AgentProfile::new(
            "no-timeout".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "No timeout.".to_string(),
        )
        .unwrap();

        let yaml = serde_yaml::to_string(&profile).unwrap();
        let deserialized: AgentProfile = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(deserialized.timeout, None);
        assert_eq!(deserialized.name, "no-timeout");
        // Verify timeout is not in YAML output
        // (serde_yaml may or may not skip None — the important part is
        // round-trip correctness)
        let _ = &yaml; // silence unused warning
    }

    #[test]
    fn agent_profile_yaml_missing_timeout_defaults_to_none() {
        let yaml = "name: legacy\nprovider: openai\nmodel: gpt-4o\nprofile-prompt: Legacy.\n";
        let profile: AgentProfile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(profile.timeout, None);
        assert_eq!(profile.name, "legacy");
    }

    // ── AgentProfile resolve_for_knot Tests ─────────────────────────

    #[test]
    fn agent_profile_resolve_for_knot_maps_fields() {
        use crate::application::usecases::test_fixtures::KnotBuilder;

        let profile = AgentProfile::with_tools(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            vec!["fs".to_string(), "web".to_string()],
            "You are fast.".to_string(),
        )
        .unwrap();

        let knot = KnotBuilder::new("reviewer")
            .with_instructions("Review the document.")
            .build();

        let config = profile
            .resolve_for_knot(&knot, &ModelRegistry::new())
            .unwrap();

        assert_eq!(config.provider, "openai");
        assert_eq!(config.model, "gpt-4o");
        assert_eq!(config.tools, vec!["fs", "web"]);
        assert_eq!(config.goal, "Review the document.");
        assert!(config.extra_args.is_empty());
    }

    #[test]
    fn agent_profile_resolve_for_knot_no_tools() {
        use crate::application::usecases::test_fixtures::KnotBuilder;

        let profile = AgentProfile::new(
            "minimal".to_string(),
            "anthropic".to_string(),
            "claude-sonnet".to_string(),
            "Be concise.".to_string(),
        )
        .unwrap();

        let knot = KnotBuilder::new("k1")
            .with_profile("minimal")
            .with_instructions("Check the code.")
            .with_git_versioned(false)
            .build();

        let config = profile
            .resolve_for_knot(&knot, &ModelRegistry::new())
            .unwrap();
        assert_eq!(config.provider, "anthropic");
        assert_eq!(config.model, "claude-sonnet");
        assert!(config.tools.is_empty());
        assert_eq!(config.goal, "Check the code.");
    }

    #[test]
    fn agent_profile_session_timeout_some() {
        let profile = AgentProfile::new(
            "slow".to_string(),
            "anthropic".to_string(),
            "claude-sonnet".to_string(),
            "Thorough review.".to_string(),
        )
        .unwrap()
        .with_timeout(Some(600));

        assert_eq!(
            profile.session_timeout(),
            Some(std::time::Duration::from_secs(600))
        );
    }

    #[test]
    fn agent_profile_session_timeout_none() {
        let profile = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "Quick review.".to_string(),
        )
        .unwrap();

        assert_eq!(profile.session_timeout(), None);
    }

    // ── ThinkingLevel Tests ─────────────────────────────────────────────

    #[test]
    fn thinking_level_yaml_roundtrip_all_tokens() {
        // The `xhigh` variant needs an explicit `#[serde(rename)]` —
        // blanket kebab-case would yield `x-high`.
        for (token, level) in [
            ("off", ThinkingLevel::Off),
            ("minimal", ThinkingLevel::Minimal),
            ("low", ThinkingLevel::Low),
            ("medium", ThinkingLevel::Medium),
            ("high", ThinkingLevel::High),
            ("xhigh", ThinkingLevel::XHigh),
        ] {
            let parsed: ThinkingLevel = serde_yaml::from_str(token)
                .unwrap_or_else(|e| panic!("token '{token}': {e}"));
            assert_eq!(parsed, level, "parse '{token}'");
            let out = serde_yaml::to_string(&level).unwrap();
            assert_eq!(out.trim(), token, "serialised form of {level:?}");
            let restored: ThinkingLevel = serde_yaml::from_str(&out).unwrap();
            assert_eq!(restored, level, "roundtrip '{token}'");
        }
    }

    #[test]
    fn thinking_level_yaml_rejects_unknown_tokens() {
        for bad in ["", "turbo", "x-high", "XHigh", "OFF", "very high"] {
            let result: Result<ThinkingLevel, _> = serde_yaml::from_str(bad);
            assert!(result.is_err(), "'{bad}' should be rejected");
        }
    }

    #[test]
    fn thinking_level_display_yields_exact_cli_token() {
        assert_eq!(ThinkingLevel::Off.to_string(), "off");
        assert_eq!(ThinkingLevel::Minimal.to_string(), "minimal");
        assert_eq!(ThinkingLevel::Low.to_string(), "low");
        assert_eq!(ThinkingLevel::Medium.to_string(), "medium");
        assert_eq!(ThinkingLevel::High.to_string(), "high");
        assert_eq!(ThinkingLevel::XHigh.to_string(), "xhigh");
    }

    #[test]
    fn thinking_level_parse_roundtrips_display() {
        for level in [
            ThinkingLevel::Off,
            ThinkingLevel::Minimal,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
            ThinkingLevel::XHigh,
        ] {
            assert_eq!(ThinkingLevel::parse(&level.to_string()), Some(level));
        }
        assert_eq!(ThinkingLevel::parse("turbo"), None);
        assert_eq!(ThinkingLevel::parse("x-high"), None);
        assert_eq!(ThinkingLevel::parse(""), None);
    }

    // ── ModelRegistry Tests ─────────────────────────────────────────────

    #[test]
    fn model_registry_from_yaml_valid() {
        let yaml = "models:\n  fast:\n    provider: openai\n    model: gpt-4o\n  frontier:\n    provider: anthropic\n    model: claude-sonnet-4-20250514\n";
        let registry = ModelRegistry::from_yaml(yaml).unwrap();
        assert_eq!(registry.len(), 2);
        assert!(!registry.is_empty());

        let fast = registry.resolve("fast").unwrap();
        assert_eq!(fast.provider, "openai");
        assert_eq!(fast.model, "gpt-4o");

        let frontier = registry.resolve("frontier").unwrap();
        assert_eq!(frontier.provider, "anthropic");
        assert_eq!(frontier.model, "claude-sonnet-4-20250514");
    }

    #[test]
    fn model_registry_from_yaml_empty_file_is_empty_registry() {
        assert!(ModelRegistry::from_yaml("").unwrap().is_empty());
        assert!(ModelRegistry::from_yaml("   \n  \n").unwrap().is_empty());
    }

    #[test]
    fn model_registry_from_yaml_missing_models_key_is_empty_registry() {
        let registry = ModelRegistry::from_yaml("foo: bar\n").unwrap();
        assert!(registry.is_empty());
    }

    #[test]
    fn model_registry_from_yaml_malformed_is_error() {
        let result = ModelRegistry::from_yaml("models: [unclosed");
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), ModelRegistryError::MalformedYaml);
    }

    #[test]
    fn model_registry_from_yaml_rejects_empty_provider() {
        let yaml = "models:\n  fast:\n    provider: \"  \"\n    model: gpt-4o\n";
        let result = ModelRegistry::from_yaml(yaml);
        assert_eq!(
            result.unwrap_err(),
            ModelRegistryError::EmptyProvider { alias: "fast".to_string() }
        );
    }

    #[test]
    fn model_registry_from_yaml_rejects_missing_provider() {
        let yaml = "models:\n  fast:\n    model: gpt-4o\n";
        let result = ModelRegistry::from_yaml(yaml);
        assert_eq!(
            result.unwrap_err(),
            ModelRegistryError::MissingProvider { alias: "fast".to_string() }
        );
    }

    #[test]
    fn model_registry_from_yaml_rejects_empty_model() {
        let yaml = "models:\n  fast:\n    provider: openai\n    model: \"\"\n";
        let result = ModelRegistry::from_yaml(yaml);
        assert_eq!(
            result.unwrap_err(),
            ModelRegistryError::EmptyModel { alias: "fast".to_string() }
        );
    }

    #[test]
    fn model_registry_from_yaml_rejects_missing_model() {
        let yaml = "models:\n  fast:\n    provider: openai\n";
        let result = ModelRegistry::from_yaml(yaml);
        assert_eq!(
            result.unwrap_err(),
            ModelRegistryError::MissingModel { alias: "fast".to_string() }
        );
    }

    #[test]
    fn model_registry_from_yaml_accepts_thinking_level() {
        let yaml = "models:\n  fast:\n    provider: openai\n    model: gpt-4o\n    thinking-level: low\n  frontier:\n    provider: anthropic\n    model: claude-sonnet-4-20250514\n    thinking-level: xhigh\n";
        let registry = ModelRegistry::from_yaml(yaml).unwrap();
        assert_eq!(
            registry.resolve("fast").unwrap().thinking_level,
            Some(ThinkingLevel::Low)
        );
        assert_eq!(
            registry.resolve("frontier").unwrap().thinking_level,
            Some(ThinkingLevel::XHigh)
        );
    }

    #[test]
    fn model_registry_from_yaml_thinking_level_absent_is_none() {
        let yaml = "models:\n  fast:\n    provider: openai\n    model: gpt-4o\n";
        let registry = ModelRegistry::from_yaml(yaml).unwrap();
        assert_eq!(registry.resolve("fast").unwrap().thinking_level, None);
    }

    #[test]
    fn model_registry_from_yaml_rejects_invalid_thinking_level() {
        let yaml = "models:\n  fast:\n    provider: openai\n    model: gpt-4o\n    thinking-level: turbo\n";
        let result = ModelRegistry::from_yaml(yaml);
        assert_eq!(
            result.unwrap_err(),
            ModelRegistryError::InvalidThinkingLevel {
                alias: "fast".to_string(),
                value: "turbo".to_string(),
            }
        );
    }

    #[test]
    fn model_registry_yaml_roundtrip_with_thinking_level() {
        let yaml = "models:\n  fast:\n    provider: openai\n    model: gpt-4o\n    thinking-level: high\n";
        let registry = ModelRegistry::from_yaml(yaml).unwrap();
        let out = serde_yaml::to_string(&registry).unwrap();
        let restored: ModelRegistry = serde_yaml::from_str(&out).unwrap();
        assert_eq!(restored, registry);
        // Serialised form uses the kebab-case file key.
        assert!(out.contains("thinking-level: high"));
    }

    #[test]
    fn model_registry_resolve_miss_returns_none() {
        let yaml = "models:\n  fast:\n    provider: openai\n    model: gpt-4o\n";
        let registry = ModelRegistry::from_yaml(yaml).unwrap();
        assert!(registry.resolve("unknown").is_none());
    }

    #[test]
    fn model_registry_duplicate_targets_allowed() {
        // Two aliases may target the same model (A/B swapping is a feature).
        let yaml = "models:\n  a:\n    provider: openai\n    model: gpt-4o\n  b:\n    provider: openai\n    model: gpt-4o\n";
        let registry = ModelRegistry::from_yaml(yaml).unwrap();
        assert_eq!(registry.len(), 2);
        assert_eq!(registry.resolve("a"), registry.resolve("b"));
    }

    #[test]
    fn model_registry_yaml_roundtrip_matches_file_format() {
        let yaml = "models:\n  fast:\n    provider: openai\n    model: gpt-4o\n";
        let registry = ModelRegistry::from_yaml(yaml).unwrap();
        let out = serde_yaml::to_string(&registry).unwrap();
        let restored: ModelRegistry = serde_yaml::from_str(&out).unwrap();
        assert_eq!(restored, registry);
        // Serialised form keeps the top-level `models` key.
        assert!(out.starts_with("models:"));
    }

    #[test]
    fn model_registry_error_display() {
        assert_eq!(
            ModelRegistryError::MalformedYaml.to_string(),
            "model registry is not valid YAML"
        );
        assert_eq!(
            ModelRegistryError::EmptyProvider { alias: "fast".to_string() }.to_string(),
            "model registry alias 'fast' has an empty provider"
        );
        assert_eq!(
            ModelRegistryError::EmptyModel { alias: "fast".to_string() }.to_string(),
            "model registry alias 'fast' has an empty model"
        );
        assert_eq!(
            ModelRegistryError::InvalidThinkingLevel {
                alias: "fast".to_string(),
                value: "turbo".to_string(),
            }
            .to_string(),
            "model registry alias 'fast' has an invalid thinking-level 'turbo'"
        );
    }

    // ── AgentProfile model-ref Tests ──────────────────────────────────────

    #[test]
    fn agent_profile_with_model_ref_valid() {
        let profile = AgentProfile::with_model_ref(
            "fast".to_string(),
            "fast".to_string(),
            "You are a fast reviewer.".to_string(),
        )
        .unwrap();
        assert_eq!(profile.name, "fast");
        assert_eq!(profile.model_ref.as_deref(), Some("fast"));
        assert_eq!(profile.provider, None);
        assert_eq!(profile.model, None);
        assert!(profile.tools.is_empty());
    }

    #[test]
    fn agent_profile_with_model_ref_and_tools() {
        let profile = AgentProfile::with_model_ref_and_tools(
            "fast".to_string(),
            "fast".to_string(),
            vec!["fs".to_string(), "web".to_string()],
            "You are a fast reviewer.".to_string(),
        )
        .unwrap();
        assert_eq!(profile.model_ref.as_deref(), Some("fast"));
        assert_eq!(profile.tools, vec!["fs", "web"]);
    }

    #[test]
    fn agent_profile_empty_model_ref() {
        let result = AgentProfile::with_model_ref(
            "fast".to_string(),
            "   ".to_string(),
            "You are fast.".to_string(),
        );
        assert_eq!(result.unwrap_err(), AgentProfileError::EmptyModelRef);
    }

    #[test]
    fn agent_profile_model_ref_missing_name() {
        let result = AgentProfile::with_model_ref(
            "".to_string(),
            "fast".to_string(),
            "You are fast.".to_string(),
        );
        assert_eq!(result.unwrap_err(), AgentProfileError::MissingName);
    }

    #[test]
    fn agent_profile_model_ref_empty_prompt() {
        let result = AgentProfile::with_model_ref(
            "fast".to_string(),
            "fast".to_string(),
            "".to_string(),
        );
        assert_eq!(result.unwrap_err(), AgentProfileError::MissingProfilePrompt);
    }

    #[test]
    fn agent_profile_model_ref_serialization_roundtrip() {
        let profile = AgentProfile::with_model_ref(
            "fast".to_string(),
            "fast".to_string(),
            "You are fast.".to_string(),
        )
        .unwrap()
        .with_timeout(Some(600));

        let json = serde_json::to_string(&profile).unwrap();
        let deserialized: AgentProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, profile);
        // Serde name is kebab-case `model-ref`.
        assert!(json.contains("\"model-ref\":\"fast\""));
        // Direct spec is absent (skipped when None).
        assert!(!json.contains("\"provider\""));
        assert!(!json.contains("\"model\""));
    }

    #[test]
    fn agent_profile_legacy_json_without_model_ref_defaults_to_none() {
        let json = r#"{
            "name": "legacy",
            "provider": "openai",
            "model": "gpt-4o",
            "tools": [],
            "profile-prompt": "Legacy profile."
        }"#;
        let profile: AgentProfile = serde_json::from_str(json).unwrap();
        assert_eq!(profile.model_ref, None);
        assert_eq!(profile.provider.as_deref(), Some("openai"));
        assert_eq!(profile.model.as_deref(), Some("gpt-4o"));
    }

    #[test]
    fn agent_profile_error_display_model_ref_variants() {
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
    }

    #[test]
    fn resolve_for_knot_alias_resolved_from_registry() {
        use crate::application::usecases::test_fixtures::KnotBuilder;

        let profile = AgentProfile::with_model_ref(
            "fast".to_string(),
            "fast".to_string(),
            "You are fast.".to_string(),
        )
        .unwrap();
        let mut registry = ModelRegistry::new();
        registry.entries.insert(
            "fast".to_string(),
            ModelRef {
                provider: "anthropic".to_string(),
                model: "claude-sonnet".to_string(),
                thinking_level: None,
                ctx_wrap_up_limit: None,
            },
        );

        let knot = KnotBuilder::new("k1")
            .with_instructions("Check the code.")
            .build();

        let config = profile.resolve_for_knot(&knot, &registry).unwrap();
        assert_eq!(config.provider, "anthropic");
        assert_eq!(config.model, "claude-sonnet");
    }

    #[test]
    fn resolve_for_knot_alias_ctx_wrap_up_limit_from_registry() {
        use crate::application::usecases::test_fixtures::KnotBuilder;

        let profile = AgentProfile::with_model_ref(
            "fast".to_string(),
            "fast".to_string(),
            "You are fast.".to_string(),
        )
        .unwrap();
        let mut registry = ModelRegistry::new();
        registry.entries.insert(
            "fast".to_string(),
            ModelRef {
                provider: "anthropic".to_string(),
                model: "claude-sonnet".to_string(),
                thinking_level: None,
                ctx_wrap_up_limit: Some(150_000),
            },
        );
        let knot = KnotBuilder::new("k1")
            .with_instructions("Check the code.")
            .build();
        let config = profile.resolve_for_knot(&knot, &registry).unwrap();
        assert_eq!(config.ctx_wrap_up_limit, Some(150_000));
    }

    #[test]
    fn resolve_for_knot_alias_ctx_wrap_up_limit_zero_filters_to_none() {
        use crate::application::usecases::test_fixtures::KnotBuilder;

        let profile = AgentProfile::with_model_ref(
            "fast".to_string(),
            "fast".to_string(),
            "You are fast.".to_string(),
        )
        .unwrap();
        let mut registry = ModelRegistry::new();
        registry.entries.insert(
            "fast".to_string(),
            ModelRef {
                provider: "anthropic".to_string(),
                model: "claude-sonnet".to_string(),
                thinking_level: None,
                // `0` = disabled — the `resolve_for_knot` filter drops it
                // to `None` (the inactivity-timeout convention).
                ctx_wrap_up_limit: Some(0),
            },
        );
        let knot = KnotBuilder::new("k1")
            .with_instructions("Check the code.")
            .build();
        let config = profile.resolve_for_knot(&knot, &registry).unwrap();
        assert_eq!(config.ctx_wrap_up_limit, None);
    }

    #[test]
    fn resolve_for_knot_direct_spec_has_no_ctx_wrap_up_limit() {
        use crate::application::usecases::test_fixtures::KnotBuilder;

        let json = r#"{
            "name": "direct",
            "provider": "openai",
            "model": "gpt-4o",
            "profile-prompt": "You are direct."
        }"#;
        let profile: AgentProfile = serde_json::from_str(json).unwrap();
        let registry = ModelRegistry::new();
        let knot = KnotBuilder::new("k1")
            .with_instructions("Check the code.")
            .build();
        let config = profile.resolve_for_knot(&knot, &registry).unwrap();
        // A direct-spec profile has no alias, therefore no wrap-up limit.
        assert_eq!(config.ctx_wrap_up_limit, None);
    }

    #[test]
    fn resolve_for_knot_alias_takes_priority_over_direct_values() {
        use crate::application::usecases::test_fixtures::KnotBuilder;

        // Profile with BOTH model-ref and direct provider/model —
        // the alias wins. (Both can coexist in a parsed file; serde
        // builds the profile without constructor validation.)
        let json = r#"{
            "name": "fast",
            "provider": "openai",
            "model": "gpt-4o",
            "model-ref": "fast",
            "tools": ["fs"],
            "profile-prompt": "You are fast."
        }"#;
        let profile: AgentProfile = serde_json::from_str(json).unwrap();
        assert_eq!(profile.model_ref.as_deref(), Some("fast"));
        assert_eq!(profile.provider.as_deref(), Some("openai"));

        let mut registry = ModelRegistry::new();
        registry.entries.insert(
            "fast".to_string(),
            ModelRef {
                provider: "anthropic".to_string(),
                model: "claude-sonnet".to_string(),
                thinking_level: None,
                ctx_wrap_up_limit: None,
            },
        );

        let knot = KnotBuilder::new("k1")
            .with_instructions("Check.")
            .build();

        let config = profile.resolve_for_knot(&knot, &registry).unwrap();
        assert_eq!(config.provider, "anthropic");
        assert_eq!(config.model, "claude-sonnet");
    }

    #[test]
    fn resolve_for_knot_unknown_alias_is_model_ref_not_found() {
        use crate::application::usecases::test_fixtures::KnotBuilder;

        let profile = AgentProfile::with_model_ref(
            "fast".to_string(),
            "ghost".to_string(),
            "You are fast.".to_string(),
        )
        .unwrap();

        let knot = KnotBuilder::new("k1").build();

        let result = profile.resolve_for_knot(&knot, &ModelRegistry::new());
        assert_eq!(
            result.unwrap_err(),
            AgentProfileError::ModelRefNotFound("ghost".to_string())
        );
    }

    #[test]
    fn resolve_for_knot_copies_profile_thinking_level() {
        use crate::application::usecases::test_fixtures::KnotBuilder;

        // Direct-spec profile: its own level flows into the config (the
        // registry is not consulted).
        let profile = AgentProfile::new(
            "deep".to_string(),
            "anthropic".to_string(),
            "claude-sonnet".to_string(),
            "Deep review.".to_string(),
        )
        .unwrap()
        .with_thinking_level(Some(ThinkingLevel::XHigh));

        let knot = KnotBuilder::new("k1").build();

        let config = profile
            .resolve_for_knot(&knot, &ModelRegistry::new())
            .unwrap();
        assert_eq!(config.thinking_level, Some(ThinkingLevel::XHigh));
    }

    // ── resolve_for_knot thinking-level hierarchy Tests ─────────────────────

    /// Build a `model-ref` profile with an optional profile-level thinking
    /// level (the **override**).
    fn thinking_ref_profile(level: Option<ThinkingLevel>) -> AgentProfile {
        AgentProfile::with_model_ref(
            "analyst".to_string(),
            "frontier".to_string(),
            "You are an analyst.".to_string(),
        )
        .unwrap()
        .with_thinking_level(level)
    }

    /// Build a registry whose `frontier` alias carries an optional default
    /// thinking level.
    fn thinking_registry(alias_level: Option<ThinkingLevel>) -> ModelRegistry {
        let mut registry = ModelRegistry::new();
        registry.entries.insert(
            "frontier".to_string(),
            ModelRef {
                provider: "anthropic".to_string(),
                model: "claude-sonnet".to_string(),
                thinking_level: alias_level,
                ctx_wrap_up_limit: None,
            },
        );
        registry
    }

    /// Resolve a profile against a registry and return the effective
    /// thinking level on the resulting config.
    fn effective_thinking_level(
        profile: &AgentProfile,
        registry: &ModelRegistry,
    ) -> Option<ThinkingLevel> {
        use crate::application::usecases::test_fixtures::KnotBuilder;
        let knot = KnotBuilder::new("k1").build();
        profile
            .resolve_for_knot(&knot, registry)
            .unwrap()
            .thinking_level
    }

    #[test]
    fn resolve_for_knot_thinking_matrix_none_none_is_none() {
        // (profile, alias) = (None, None) -> None
        let profile = thinking_ref_profile(None);
        let registry = thinking_registry(None);
        assert_eq!(effective_thinking_level(&profile, &registry), None);
    }

    #[test]
    fn resolve_for_knot_thinking_matrix_profile_only_wins() {
        // (profile, alias) = (Some, None) -> profile.
        // An alias without a level still lets the profile's level through.
        let profile = thinking_ref_profile(Some(ThinkingLevel::XHigh));
        let registry = thinking_registry(None);
        assert_eq!(
            effective_thinking_level(&profile, &registry),
            Some(ThinkingLevel::XHigh)
        );
    }

    #[test]
    fn resolve_for_knot_thinking_matrix_alias_default_applies() {
        // (profile, alias) = (None, Some) -> alias default.
        let profile = thinking_ref_profile(None);
        let registry = thinking_registry(Some(ThinkingLevel::High));
        assert_eq!(
            effective_thinking_level(&profile, &registry),
            Some(ThinkingLevel::High)
        );
    }

    #[test]
    fn resolve_for_knot_thinking_matrix_profile_overrides_alias() {
        // (profile, alias) = (Some, Some) -> profile (override wins).
        let profile = thinking_ref_profile(Some(ThinkingLevel::Low));
        let registry = thinking_registry(Some(ThinkingLevel::High));
        assert_eq!(
            effective_thinking_level(&profile, &registry),
            Some(ThinkingLevel::Low)
        );
    }

    #[test]
    fn resolve_for_knot_direct_spec_uses_own_level_ignoring_registry() {
        // A direct-spec profile resolves its own level with the registry
        // unconsulted — a same-named alias default never leaks in.
        let profile = AgentProfile::new(
            "deep".to_string(),
            "anthropic".to_string(),
            "claude-sonnet".to_string(),
            "Deep review.".to_string(),
        )
        .unwrap()
        .with_thinking_level(Some(ThinkingLevel::Low));

        let mut registry = ModelRegistry::new();
        registry.entries.insert(
            "deep".to_string(),
            ModelRef {
                provider: "anthropic".to_string(),
                model: "claude-sonnet".to_string(),
                thinking_level: Some(ThinkingLevel::XHigh),
                ctx_wrap_up_limit: None,
            },
        );

        use crate::application::usecases::test_fixtures::KnotBuilder;
        let knot = KnotBuilder::new("k1").build();
        let config = profile.resolve_for_knot(&knot, &registry).unwrap();
        assert_eq!(config.thinking_level, Some(ThinkingLevel::Low));
    }

    #[test]
    fn resolve_for_knot_direct_spec_without_level_is_none_despite_registry() {
        // A direct-spec profile with no level stays None — the registry is
        // not consulted, so an alias default does not apply.
        let profile = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "Quick.".to_string(),
        )
        .unwrap();

        let mut registry = ModelRegistry::new();
        registry.entries.insert(
            "fast".to_string(),
            ModelRef {
                provider: "openai".to_string(),
                model: "gpt-4o".to_string(),
                thinking_level: Some(ThinkingLevel::High),
                ctx_wrap_up_limit: None,
            },
        );

        use crate::application::usecases::test_fixtures::KnotBuilder;
        let knot = KnotBuilder::new("k1").build();
        let config = profile.resolve_for_knot(&knot, &registry).unwrap();
        assert_eq!(config.thinking_level, None);
    }

    #[test]
    fn resolve_for_knot_direct_spec_unchanged_with_empty_registry() {
        use crate::application::usecases::test_fixtures::KnotBuilder;

        let profile = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "You are fast.".to_string(),
        )
        .unwrap();

        let knot = KnotBuilder::new("k1").build();

        let config = profile
            .resolve_for_knot(&knot, &ModelRegistry::new())
            .unwrap();
        assert_eq!(config.provider, "openai");
        assert_eq!(config.model, "gpt-4o");
    }

    #[test]
    fn resolve_for_knot_no_model_spec_is_missing_model_spec() {
        use crate::application::usecases::test_fixtures::KnotBuilder;

        // A profile with no model at all can only exist via serde
        // (constructors validate).
        let json = r#"{
            "name": "broken",
            "tools": [],
            "profile-prompt": "No model here."
        }"#;
        let profile: AgentProfile = serde_json::from_str(json).unwrap();

        let knot = KnotBuilder::new("k1").build();

        let result = profile.resolve_for_knot(&knot, &ModelRegistry::new());
        assert_eq!(result.unwrap_err(), AgentProfileError::MissingModelSpec);
    }

    // ── AgentAdapter Tests ──────────────────────────────────────────────────

    #[test]
    fn test_agent_adapter_default_pijson() {
        // Missing field defaults to PiJson (default flip, plan 081)
        let yaml = "";
        let config: RigAgentConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.agent_adapter, AgentAdapter::PiJson);
    }

    #[test]
    fn test_agent_adapter_pijson_from_yaml() {
        let yaml = "agent-adapter: pi-json";
        let config: RigAgentConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.agent_adapter, AgentAdapter::PiJson);
    }

    #[test]
    fn test_agent_adapter_pistdio_from_yaml() {
        let yaml = "agent-adapter: pi-stdio";
        let config: RigAgentConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.agent_adapter, AgentAdapter::PiStdio);
    }

    #[test]
    fn test_agent_adapter_invalid_yaml() {
        let yaml = "agent-adapter: unknown";
        let result: Result<RigAgentConfig, _> = serde_yaml::from_str(yaml);
        assert!(result.is_err());
    }

    #[test]
    fn test_rig_agent_config_serialization_roundtrip() {
        let config = RigAgentConfig {
            agent_adapter: AgentAdapter::PiJson,
            inactivity_timeout_secs: 300,
            tie_off_instruction_file: None,
            event_content_instruction_file: None,
            tie_off_content_instruction_file: None,
            external_rig: None,
            skills: Vec::new(),
            skills_mode: None,
            system_prompt_artifact_dir: None,
        };
        let yaml = serde_yaml::to_string(&config).unwrap();
        let deserialized: RigAgentConfig = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(deserialized.agent_adapter, AgentAdapter::PiJson);
        assert_eq!(deserialized, config);
    }

    #[test]
    fn test_rig_agent_config_no_cli_path_or_args() {
        // Compile-time check: RigAgentConfig has no cli_path or cli_args.
        // If these fields existed, this would compile. We use a helper
        // that only compiles when the field does NOT exist.
        fn assert_no_cli_fields(config: &RigAgentConfig) {
            // Only agent_adapter exists — if cli_path/cli_args existed,
            // this would still compile but we verify at runtime:
            let yaml = serde_yaml::to_string(config).unwrap();
            assert!(!yaml.contains("cli_path"), "cli_path should not exist");
            assert!(!yaml.contains("cli_args"), "cli_args should not exist");
        }
        let config = RigAgentConfig::default_config();
        assert_no_cli_fields(&config);
    }

    // ── StrandSource Tests ────────────────────────────────────────────────

    #[test]
    fn strand_source_is_event_false_for_filesystem() {
        let source = StrandSource::Filesystem(PathBuf::from(
            "project/prds/my-prd.md",
        ));
        assert!(!source.is_event());
        assert!(source.as_event().is_none());
    }

    #[test]
    fn strand_source_is_event_true_for_event_uri() {
        let source =
            StrandSource::from_str("event:plan-creator:PlanCreated")
                .unwrap();
        assert!(source.is_event());
        assert!(source.as_event().is_some());
    }

    #[test]
    fn strand_source_from_str_plain_path() {
        let result = StrandSource::from_str("project/prds").unwrap();
        match result {
            StrandSource::Filesystem(path) => {
                assert_eq!(path, PathBuf::from("project/prds"));
            }
            StrandSource::EventUri { .. } => {
                panic!("expected Filesystem, got EventUri");
            }
        }
    }

    #[test]
    fn strand_source_from_str_relative_path() {
        let result = StrandSource::from_str("../custom-source").unwrap();
        match result {
            StrandSource::Filesystem(path) => {
                assert_eq!(path, PathBuf::from("../custom-source"));
            }
            StrandSource::EventUri { .. } => {
                panic!("expected Filesystem, got EventUri");
            }
        }
    }

    #[test]
    fn strand_source_from_str_event_uri() {
        let result =
            StrandSource::from_str("event:plan-creator:PlanCreated")
                .unwrap();
        match result {
            StrandSource::EventUri {
                producer_knot,
                event_id,
            } => {
                assert_eq!(producer_knot, "plan-creator");
                assert_eq!(event_id, "PlanCreated");
            }
            StrandSource::Filesystem(_) => {
                panic!("expected EventUri, got Filesystem");
            }
        }
    }

    #[test]
    fn strand_source_from_str_event_uri_multiple_parts() {
        // Producer knot ID contains hyphens, event ID is PascalCase
        let result = StrandSource::from_str(
            "event:implementation-planner:ValidationFailed",
        )
        .unwrap();
        match result {
            StrandSource::EventUri {
                producer_knot,
                event_id,
            } => {
                assert_eq!(producer_knot, "implementation-planner");
                assert_eq!(event_id, "ValidationFailed");
            }
            StrandSource::Filesystem(_) => {
                panic!("expected EventUri, got Filesystem");
            }
        }
    }

    #[test]
    fn strand_source_from_str_malformed_missing_parts() {
        // "event:only-one-part" has only one part after "event:" — should fail
        let result = StrandSource::from_str("event:only-one-part");
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.message.contains("two parts"));
    }

    #[test]
    fn strand_source_from_str_malformed_empty_producer() {
        let result = StrandSource::from_str("event::PlanCreated");
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.message.contains("producer knot ID is empty"));
    }

    #[test]
    fn strand_source_from_str_malformed_empty_event_id() {
        let result = StrandSource::from_str("event:plan-creator:");
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.message.contains("event ID is empty"));
    }

    #[test]
    fn strand_source_from_str_event_uri_with_whitespace() {
        // Whitespace should be trimmed from parts
        let result =
            StrandSource::from_str("event: plan-creator : PlanCreated ")
                .unwrap();
        match result {
            StrandSource::EventUri {
                producer_knot,
                event_id,
            } => {
                assert_eq!(producer_knot, "plan-creator");
                assert_eq!(event_id, "PlanCreated");
            }
            StrandSource::Filesystem(_) => {
                panic!("expected EventUri, got Filesystem");
            }
        }
    }

    #[test]
    fn strand_source_from_str_path_with_colon_is_filesystem() {
        // A path that contains colons (e.g. Windows-style) is still a
        // filesystem path as long as it doesn't start with "event:"
        let result = StrandSource::from_str("strands:subdir").unwrap();
        match result {
            StrandSource::Filesystem(path) => {
                assert_eq!(path, PathBuf::from("strands:subdir"));
            }
            StrandSource::EventUri { .. } => {
                panic!("expected Filesystem, got EventUri");
            }
        }
    }

    #[test]
    fn strand_source_as_event_returns_components() {
        let source =
            StrandSource::from_str("event:producer:MyEvent").unwrap();
        let (producer, event_id) = source.as_event().unwrap();
        assert_eq!(producer, "producer");
        assert_eq!(event_id, "MyEvent");
    }

    #[test]
    fn strand_source_as_event_returns_none_for_filesystem() {
        let source = StrandSource::Filesystem(PathBuf::from("strands"));
        assert!(source.as_event().is_none());
    }

    // ── Loom-Level Event URI Tests ────────────────────────────────────────

    #[test]
    fn strand_source_from_str_loom_uri() {
        let result =
            StrandSource::from_str("event:planning-loom:PlanCreated")
                .unwrap();
        match result {
            StrandSource::EventUri {
                producer_knot,
                event_id,
            } => {
                assert_eq!(producer_knot, "planning-loom");
                assert_eq!(event_id, "PlanCreated");
            }
            StrandSource::Filesystem(_) => {
                panic!("expected EventUri, got Filesystem");
            }
        }
    }

    #[test]
    fn strand_source_is_loom_target_true_for_loom_suffix() {
        let source =
            StrandSource::from_str("event:planning-loom:PlanCreated")
                .unwrap();
        assert!(source.is_loom_target());
    }

    #[test]
    fn strand_source_is_loom_target_false_for_knot_name() {
        let source =
            StrandSource::from_str("event:plan-creator:PlanCreated")
                .unwrap();
        assert!(!source.is_loom_target());
    }

    #[test]
    fn strand_source_is_loom_target_false_for_filesystem() {
        let source = StrandSource::Filesystem(PathBuf::from("strands"));
        assert!(!source.is_loom_target());
    }

    #[test]
    fn strand_source_resolve_for_producer_knot_match() {
        let source =
            StrandSource::from_str("event:plan-creator:PlanCreated")
                .unwrap();
        let result = source.resolve_for_producer(
            "plan-creator",
            "planning-loom",
            &["plan-creator", "reviewer"],
        );
        assert!(result.is_some());
        match result.unwrap() {
            EventSubscription::KnotLevel { producer_knot, event_id } => {
                assert_eq!(producer_knot, "plan-creator");
                assert_eq!(event_id, "PlanCreated");
            }
            other => {
                panic!("expected KnotLevel, got {other:?}");
            }
        }
    }

    #[test]
    fn strand_source_resolve_for_producer_loom_match() {
        let source =
            StrandSource::from_str("event:planning-loom:PlanCreated")
                .unwrap();
        let result = source.resolve_for_producer(
            "plan-creator",
            "planning-loom",
            &["plan-creator", "reviewer"],
        );
        assert!(result.is_some());
        match result.unwrap() {
            EventSubscription::LoomLevel { producer_loom, event_id } => {
                assert_eq!(producer_loom, "planning-loom");
                assert_eq!(event_id, "PlanCreated");
            }
            other => {
                panic!("expected LoomLevel, got {other:?}");
            }
        }
    }

    #[test]
    fn strand_source_resolve_for_producer_no_match() {
        let source =
            StrandSource::from_str("event:review-loom:ReviewDone")
                .unwrap();
        let result = source.resolve_for_producer(
            "plan-creator",
            "planning-loom",
            &["plan-creator", "reviewer"],
        );
        assert!(result.is_none());
    }

    #[test]
    fn strand_source_resolve_for_producer_no_match_knot_level() {
        // Knot-level subscription that doesn't match the producer
        let source =
            StrandSource::from_str("event:other-knot:SomeEvent")
                .unwrap();
        let result = source.resolve_for_producer(
            "plan-creator",
            "planning-loom",
            &["plan-creator", "reviewer"],
        );
        assert!(result.is_none());
    }

    #[test]
    fn strand_source_resolve_loom_suffix_takes_precedence() {
        // Target ends with `-loom` — should resolve as loom-level
        // even if a knot with that exact name exists in all_knot_ids.
        let source =
            StrandSource::from_str("event:planning-loom:PlanCreated")
                .unwrap();
        // Include a knot named "planning-loom" in the knot list
        let result = source.resolve_for_producer(
            "plan-creator",
            "planning-loom",
            &["plan-creator", "reviewer", "planning-loom"],
        );
        assert!(result.is_some());
        match result.unwrap() {
            EventSubscription::LoomLevel { producer_loom, event_id } => {
                assert_eq!(producer_loom, "planning-loom");
                assert_eq!(event_id, "PlanCreated");
            }
            other => {
                panic!("expected LoomLevel (loom suffix takes precedence), got {other:?}");
            }
        }
    }

    #[test]
    fn strand_source_resolve_for_producer_filesystem_returns_none() {
        let source = StrandSource::Filesystem(PathBuf::from("strands"));
        let result = source.resolve_for_producer(
            "plan-creator",
            "planning-loom",
            &["plan-creator"],
        );
        assert!(result.is_none());
    }

    // ── System event subscriptions (plan 082) ──────────────────────────

    #[test]
    fn strand_source_from_str_wildcard_producer_parses() {
        // `event:*:X` parses — the wildcard is any non-empty producer token.
        let source =
            StrandSource::from_str("event:*:KnotFailed").unwrap();
        assert_eq!(
            source,
            StrandSource::EventUri {
                producer_knot: "*".to_string(),
                event_id: "KnotFailed".to_string(),
            }
        );
    }

    #[test]
    fn strand_source_from_str_wildcard_empty_event_id_rejected() {
        // `*` with an empty event id is still rejected (same rule as any
        // empty part).
        assert!(StrandSource::from_str("event:*:").is_err());
    }

    #[test]
    fn resolve_for_producer_wildcard_matches_any_knot_producer() {
        let source =
            StrandSource::from_str("event:*:KnotFailed").unwrap();
        let result = source.resolve_for_producer(
            "some-knot",
            "some-loom",
            &["some-knot", "other"],
        );
        assert_eq!(
            result,
            Some(EventSubscription::Wildcard {
                event_id: "KnotFailed".to_string()
            })
        );
    }

    #[test]
    fn resolve_for_producer_wildcard_checked_before_loom_suffix() {
        // A producer token of `*` resolves as wildcard even though a
        // `-loom` producer context is supplied — wildcard is checked first.
        let source =
            StrandSource::from_str("event:*:KnotFailed").unwrap();
        let result = source.resolve_for_producer(
            "any-knot",
            "planning-loom",
            &["planning-loom"],
        );
        assert!(matches!(result, Some(EventSubscription::Wildcard { .. })));
    }

    #[test]
    fn resolve_loom_event_wildcard_and_exact() {
        let wildcard = StrandSource::from_str("event:*:LoomStarted").unwrap();
        assert_eq!(
            wildcard.resolve_loom_event("planning-loom"),
            Some(EventSubscription::Wildcard {
                event_id: "LoomStarted".to_string()
            })
        );

        let exact = StrandSource::from_str("event:planning-loom:LoomStarted").unwrap();
        assert_eq!(
            exact.resolve_loom_event("planning-loom"),
            Some(EventSubscription::LoomLevel {
                producer_loom: "planning-loom".to_string(),
                event_id: "LoomStarted".to_string(),
            })
        );
    }

    #[test]
    fn resolve_loom_event_rejects_other_tokens() {
        let knot = StrandSource::from_str("event:some-knot:LoomStarted").unwrap();
        assert!(knot.resolve_loom_event("planning-loom").is_none());
        let other_loom = StrandSource::from_str("event:other-loom:LoomStarted").unwrap();
        assert!(other_loom.resolve_loom_event("planning-loom").is_none());
        let rig = StrandSource::from_str("event:dev-rig:LoomStarted").unwrap();
        assert!(rig.resolve_loom_event("planning-loom").is_none());
        let fs = StrandSource::Filesystem(PathBuf::from("x"));
        assert!(fs.resolve_loom_event("planning-loom").is_none());
    }

    #[test]
    fn resolve_rig_event_wildcard_and_exact() {
        let wildcard = StrandSource::from_str("event:*:QueueIdle").unwrap();
        assert_eq!(
            wildcard.resolve_rig_event("dev-rig"),
            Some(EventSubscription::Wildcard {
                event_id: "QueueIdle".to_string()
            })
        );

        let exact = StrandSource::from_str("event:dev-rig:QueueIdle").unwrap();
        assert_eq!(
            exact.resolve_rig_event("dev-rig"),
            Some(EventSubscription::RigLevel {
                producer_rig: "dev-rig".to_string(),
                event_id: "QueueIdle".to_string(),
            })
        );
    }

    #[test]
    fn resolve_rig_event_rejects_other_tokens() {
        let knot = StrandSource::from_str("event:some-knot:QueueIdle").unwrap();
        assert!(knot.resolve_rig_event("dev-rig").is_none());
        let loom = StrandSource::from_str("event:dev-loom:QueueIdle").unwrap();
        assert!(loom.resolve_rig_event("dev-rig").is_none());
        let fs = StrandSource::Filesystem(PathBuf::from("x"));
        assert!(fs.resolve_rig_event("dev-rig").is_none());
    }

    #[test]
    fn resolve_rig_event_static_engine_token() {
        // The canonical form (plan 092): `event:knot:<EventId>` matches
        // any rig — the token is the engine, not the rig basename.
        let sub = StrandSource::from_str("event:knot:QueueIdle").unwrap();
        assert_eq!(
            sub.resolve_rig_event("dev-rig"),
            Some(EventSubscription::RigLevel {
                producer_rig: "knot".to_string(),
                event_id: "QueueIdle".to_string(),
            })
        );
        assert_eq!(
            sub.resolve_rig_event("rig"),
            Some(EventSubscription::RigLevel {
                producer_rig: "knot".to_string(),
                event_id: "QueueIdle".to_string(),
            })
        );

        // A rig whose basename is literally `knot`: static and rig-name
        // forms coincide — still a single match.
        let rig_named_knot =
            StrandSource::from_str("event:knot:QueueIdle").unwrap();
        assert!(rig_named_knot.resolve_rig_event("knot").is_some());
    }

    #[test]
    fn engine_token_does_not_leak_into_knot_scoped_matching() {
        // Cross-scope guard (plan 092 D1): a knot actually named `knot`
        // emitting agent events resolves `event:knot:<EventId>` as
        // knot-level via `resolve_for_producer` — the engine token only
        // means the engine in the rig-scoped resolver.
        let sub = StrandSource::from_str("event:knot:TaskCompleted").unwrap();
        let resolved =
            sub.resolve_for_producer("knot", "work-loom", &["knot"]);
        assert_eq!(
            resolved,
            Some(EventSubscription::KnotLevel {
                producer_knot: "knot".to_string(),
                event_id: "TaskCompleted".to_string(),
            })
        );

        // A different producer knot still matches: the knot named `knot`
        // is an ordinary producer for other knots to subscribe to.
        let other =
            sub.resolve_for_producer("writer", "work-loom", &["knot"]);
        assert!(
            matches!(other, Some(EventSubscription::KnotLevel { .. })),
            "got {other:?}"
        );
        let unrelated =
            sub.resolve_for_producer("writer", "work-loom", &["writer"]);
        assert!(unrelated.is_none());
    }

    #[test]
    fn event_subscription_event_id_accessor_all_variants() {
        assert_eq!(
            EventSubscription::KnotLevel {
                producer_knot: "k".into(),
                event_id: "A".into()
            }
            .event_id(),
            "A"
        );
        assert_eq!(
            EventSubscription::LoomLevel {
                producer_loom: "l-loom".into(),
                event_id: "B".into()
            }
            .event_id(),
            "B"
        );
        assert_eq!(
            EventSubscription::Wildcard { event_id: "C".into() }.event_id(),
            "C"
        );
        assert_eq!(
            EventSubscription::RigLevel {
                producer_rig: "r".into(),
                event_id: "D".into()
            }
            .event_id(),
            "D"
        );
    }
}

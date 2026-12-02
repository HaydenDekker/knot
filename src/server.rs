//! Composition root and server lifecycle.
//!
//! Wires all hexagonal layers together and manages the server lifecycle
//! (startup, event pipeline, graceful shutdown).

use crate::adapters::outbound::{
    DiskBackedEventQueue, FileSystemPromptInstructionSource, FileSystemStateWriter,
};
use crate::adapters::pi_json::PiJsonAgentRunner;
use crate::adapters::pi_rpc::PiRpcAgentRunner;
use crate::adapters::pi_stdio::PiStdioAgentRunner;
use crate::application;
use crate::application::ports::{GitVersioningPort, StateWriterPort, StrandEventQueue};
use crate::domain;
use crate::domain::entities::Loom;
use crate::domain::knot_file::derive_runtime_root;
use crate::domain::events::{ConfigEvent, PromptInstructionSource, StrandEvent};
use crate::adapters::outbound::event_source::WatchType;
use crate::domain::value_objects::{AgentAdapter, RigAgentConfig};

use std::path::{Path as StdPath, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

// ── AppContext ────────────────────────────────────────────────────────────

/// Application context passed to all layers.
///
/// Holds port instances, the in-memory store, and rig configuration.
/// Cloned and passed to use cases and background tasks.
#[derive(Clone)]
pub struct AppContext {
    /// In-memory loom registry.
    pub store: application::store::LoomStore,
    /// Loom repository port.
    pub loom_repo: Arc<dyn application::ports::LoomRepository>,
    /// Loom log port.
    pub loom_log_port: Arc<dyn application::ports::LoomLogPort>,
    /// Tie-off sink port.
    pub tie_off_sink: Arc<dyn application::ports::TieOffSink>,
    /// File-system event source — used to watch/unwatch source dirs.
    pub event_source: Arc<dyn application::ports::EventSource>,
    /// Debounce engine sender — feed raw strand events.
    pub event_sender: mpsc::Sender<StrandEvent>,
    /// Agent runner for subprocess execution.
    pub agent_runner: Arc<dyn application::ports::AgentRunner>,
    /// Agent profile repository for dynamic profile resolution.
    pub profile_repo: Arc<dyn application::ports::AgentProfileRepository>,
    /// Model registry (rig/models.yml) for resolving `model-ref`
    /// aliases — read fresh per strand and per state write.
    pub model_registry: Arc<dyn application::ports::ModelRegistryPort>,
    /// Rig-log port for recording operational events (timeouts, idle).
    pub rig_log_port: Arc<dyn application::ports::RigLogPort>,
    /// Rig-level agent configuration.
    pub rig_config: RigAgentConfig,
    /// Discovered loom IDs (populated at startup, used for shutdown logging).
    pub loom_ids: Vec<domain::entities::LoomId>,
    /// Rig directory path — used by discover and config endpoints.
    /// Holds reusable rig source only (no runtime data).
    pub rig_dir: PathBuf,
    /// Effective rig directory (shim rig — plan 100) — the
    /// directory the workflow (looms, knot files, profiles) is
    /// served from. Equals `rig_dir` for a plain local rig; the
    /// resolved `external-rig` path for a shim rig.
    pub effective_rig_dir: PathBuf,
    /// Project-side runtime root — `tie-offs/<rig-basename>/` under the
    /// project root. Holds all runtime artifacts (tie-offs, dispatch
    /// dirs, loom-logs, state.json, .rig-log, events/).
    pub runtime_root: PathBuf,
    /// State writer port — writes `state.json` at the runtime root.
    pub state_writer: Arc<dyn StateWriterPort>,
    /// Git versioning port — commits agent work at the project root and
    /// ensures the rig has its own git repository at startup.
    pub git_versioning: Arc<dyn GitVersioningPort>,
    /// Strand event queue — shared with WriteState for queue visibility.
    pub strand_queue: Arc<std::sync::Mutex<Option<Arc<dyn StrandEventQueue>>>>,
    /// The one persistent event queue (plan 099). Created with the
    /// context so both the system-event emitter and the strand processor
    /// deliver into and drain from the same queue.
    pub event_queue: Arc<DiskBackedEventQueue>,
    /// System event emitter (plan 082) — dispatches every system event to
    /// subscribed consumers. Shared by `ProcessStrand`, the config pipeline,
    /// the loom use cases, and the pipeline loop (`QueueIdle`).
    pub system_emitter: Arc<application::usecases::SystemEventEmitter>,
    /// Per-session instruction source (the tie-off / event-content
    /// instructions — the `knot-template` skill's templates) — a per-rig
    /// config link wins if readable, otherwise the hard-coded embedded
    /// default. Resolved fresh on every new session, never cached.
    /// Shared with `ProcessStrand`.
    pub instruction_source: Arc<dyn PromptInstructionSource>,
    /// Per-session skill-assignment source (plan 105 — the rig-config
    /// `skills` list + `skills-mode`, the project-side skill-supply
    /// seam). Read fresh on every new session, never cached. Shared
    /// with `ProcessStrand`.
    pub skill_source: Arc<dyn domain::skill_assignment::SkillAssignmentSource>,
}

// ── Configuration ─────────────────────────────────────────────────────────

/// Configuration for starting the Knot service.
#[derive(Debug, Clone)]
pub struct AppConfig {
    /// Rig directory for filesystem adapters.
    pub rig_dir: PathBuf,
    /// Effective rig directory — the directory the workflow (looms,
    /// knot files, profiles) is actually served from. Equals
    /// `rig_dir` for a plain local rig; for a **shim rig** (plan
    /// 100) it is the resolved `external-rig` path. Resolved at
    /// startup by [`resolve_shim_rig_dir`]; the local `rig_dir`
    /// keeps identity, project-side config (`models.yml`, the
    /// config file, instruction links) and the runtime tree.
    pub effective_rig_dir: PathBuf,
    /// Rig-level agent configuration.
    pub rig_config: RigAgentConfig,
    /// Timeout for subprocess agent runner.
    pub agent_timeout: Duration,
    /// Optional explicit path to the agent CLI binary.
    ///
    /// When `Some`, overrides the default PATH-based resolution of
    /// the `pi` binary. Used by integration smoke tests to inject
    /// a mock agent without manipulating process-global `PATH`.
    pub cli_path: Option<PathBuf>,
}

impl AppConfig {
    /// Create default configuration: rig dir `./rig`.
    pub fn default_config() -> Self {
        let rig_dir = std::env::current_dir()
            .map(|cwd| cwd.join("rig"))
            .unwrap_or_else(|_| PathBuf::from("./rig"));
        Self {
            rig_dir: rig_dir.clone(),
            effective_rig_dir: rig_dir,
            rig_config: RigAgentConfig::default_config(),
            agent_timeout: Duration::from_secs(300),
            cli_path: None,
        }
    }

    /// Create configuration with an explicit rig directory.
    ///
    /// All other fields use the same defaults as `default_config()`
    /// (default rig config, 300s agent timeout).
    pub fn with_rig_dir(rig_dir: PathBuf) -> Self {
        Self {
            rig_dir: rig_dir.clone(),
            effective_rig_dir: rig_dir,
            rig_config: RigAgentConfig::default_config(),
            agent_timeout: Duration::from_secs(300),
            cli_path: None,
        }
    }

    /// Create configuration with an explicit agent CLI path.
    ///
    /// Clones all fields from the given config and overrides `cli_path`.
    /// When set, the agent runner uses this path directly instead of
    /// resolving `pi` from PATH or `KNOT_TEST_CLI_PATH`.
    pub fn with_cli_path(mut self, cli_path: PathBuf) -> Self {
        self.cli_path = Some(cli_path);
        self
    }

    /// Set the effective rig directory (shim rig — plan 100).
    ///
    /// Normally set by the startup resolution in `start_knot`/
    /// `step_knot`; exposed for tests that want to pin the
    /// effective directory explicitly.
    pub fn with_effective_rig_dir(mut self, effective_rig_dir: PathBuf) -> Self {
        self.effective_rig_dir = effective_rig_dir;
        self
    }
}

/// Resolve the effective rig directory for a local rig directory
/// (shim rig — plan 100).
///
/// Reads the local rig's `.workspace-agent-config.yaml` (falling
/// back to `fallback`) and resolves the `external-rig` key against
/// the project root (parent of the local rig dir). `Ok(local)` for
/// a plain rig; `Ok(external)` for a shim rig; `Err` when the key
/// is present but unresolvable — the caller must treat that as a
/// hard startup failure (never a silent fallback to the local rig).
pub fn resolve_shim_rig_dir(
    local_rig_dir: &StdPath,
    fallback: &RigAgentConfig,
) -> Result<PathBuf, domain::shim_rig::ExternalRigError> {
    let cfg = load_rig_config(local_rig_dir, fallback.clone());
    domain::shim_rig::resolve_effective_rig_dir(
        local_rig_dir,
        cfg.external_rig.as_deref(),
    )
}

/// Load the rig agent configuration from `.workspace-agent-config.yaml`
/// in the given directory. Falls back to `default` if the file does not
/// exist or cannot be parsed.
fn load_rig_config(
    rig_dir: &std::path::Path,
    default: RigAgentConfig,
) -> RigAgentConfig {
    let config_path = rig_dir.join(".workspace-agent-config.yaml");
    if !config_path.exists() {
        return default;
    }
    let content = match std::fs::read_to_string(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "WARNING: could not read {}: {}, using defaults",
                config_path.display(),
                e
            );
            return default;
        }
    };
    match serde_yaml::from_str::<RigAgentConfig>(&content) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!(
                "WARNING: malformed YAML in {}: {}, using defaults",
                config_path.display(),
                e
            );
            default
        }
    }
}

// ── Composition Root ───────────────────────────────────────────────────────

/// Build the `AppContext` by wiring together all hex layers.
///
/// Creates:
/// - Outbound adapter instances (filesystem adapters, notify watcher, subprocess)
/// - `LoomStore` (in-memory loom registry)
/// - `AppContext` holding store, ports, and rig config
/// - Event channels: strand sender and config sender go into AppContext,
///   receivers are returned
///
/// Returns `(AppContext, Receiver<StrandEvent>, Receiver<ConfigEvent>)` —
/// the strand receiver is wired into the debounce engine by
/// `start_event_pipeline`, and the config receiver is wired into
/// `start_config_pipeline`.
///
/// This is the composition root — the only place where all layers meet.
pub fn build_app_context(
    config: &AppConfig,
) -> (
    AppContext,
    mpsc::Receiver<StrandEvent>,
    mpsc::Receiver<ConfigEvent>,
) {
    let store = application::store::LoomStore::new();

    // Load rig config from .rig-agent-config.yaml (falls back to defaults).
    let rig_config =
        load_rig_config(&config.rig_dir, config.rig_config.clone());

    // Outbound adapters (ports implemented with filesystem / subprocess IO)
    // Shim rig (plan 100): when the workflow is served from an
    // external rig, relative knot paths must still resolve against
    // the consuming project (parent of the LOCAL rig dir) — the
    // strands belong to the project, not to the external rig's
    // neighbourhood. Non-shim rigs keep the default (parent of the
    // scanned rig, canonicalised).
    let loom_repo: Arc<dyn application::ports::LoomRepository> =
        if config.effective_rig_dir != config.rig_dir {
            let local_project_root = config
                .rig_dir
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| config.rig_dir.clone());
            Arc::new(
                crate::adapters::outbound::FileSystemLoomRepository::with_project_root(
                    local_project_root,
                ),
            )
        } else {
            Arc::new(crate::adapters::outbound::FileSystemLoomRepository::new())
        };

    // Plan 083: the current run's activity lives in memory — one shared
    // RunActivity behind the loom-log and rig-log ports. Append logs the
    // consolidated `[KNOT][EVENT]` stderr line (captured into
    // knot-service.log); nothing is written to `.loom-log` / `.rig-log`.
    let activity = std::sync::Arc::new(application::activity::RunActivity::new());
    let loom_log_port: Arc<dyn application::ports::LoomLogPort> = Arc::new(
        application::activity::InMemoryLoomLog::new(std::sync::Arc::clone(
            &activity,
        )),
    );
    let tie_off_sink: Arc<dyn application::ports::TieOffSink> =
        Arc::new(crate::adapters::outbound::FileSystemTieOffSink::new(
            config.rig_dir.clone(),
        ));
    // Plan 081: the inactivity watchdog window flows from the rig config
    // (loaded at startup — restart Knot after editing the file); `None`
    // (`inactivity-timeout-seconds: 0`) disables the watchdog.
    let inactivity_timeout = rig_config.inactivity_timeout();
    let agent_runner: Arc<dyn application::ports::AgentRunner> =
        match rig_config.agent_adapter {
            AgentAdapter::PiJson => {
                if let Some(ref cli_path) = config.cli_path {
                    Arc::new(PiJsonAgentRunner::with_cli_path_and_timeouts(
                        cli_path.to_string_lossy().to_string(),
                        config.agent_timeout,
                        inactivity_timeout,
                    ))
                } else {
                    Arc::new(PiJsonAgentRunner::with_timeouts(
                        config.agent_timeout,
                        inactivity_timeout,
                    ))
                }
            }
            AgentAdapter::PiStdio => {
                if let Some(ref cli_path) = config.cli_path {
                    Arc::new(PiStdioAgentRunner::with_cli_path_and_timeouts(
                        cli_path.to_string_lossy().to_string(),
                        config.agent_timeout,
                        inactivity_timeout,
                    ))
                } else {
                    Arc::new(PiStdioAgentRunner::with_timeouts(
                        config.agent_timeout,
                        inactivity_timeout,
                    ))
                }
            }
            AgentAdapter::PiRpc => {
                if let Some(ref cli_path) = config.cli_path {
                    Arc::new(PiRpcAgentRunner::with_cli_path_and_timeouts(
                        cli_path.to_string_lossy().to_string(),
                        config.agent_timeout,
                        inactivity_timeout,
                    ))
                } else {
                    Arc::new(PiRpcAgentRunner::with_timeouts(
                        config.agent_timeout,
                        inactivity_timeout,
                    ))
                }
            }
        };
    let profile_repo: Arc<dyn application::ports::AgentProfileRepository> =
        Arc::new(
            crate::adapters::outbound::FileSystemAgentProfileRepository::new(
                // Shim rig (plan 100): profiles are workflow source,
                // served from the effective rig directory.
                config.effective_rig_dir.join("profiles"),
            ),
        );

    // Model registry: reads rig/models.yml fresh on every load (no
    // caching) so a model swap behind an alias is picked up on the next
    // strand, without a restart.
    let model_registry: Arc<dyn application::ports::ModelRegistryPort> =
        Arc::new(crate::adapters::outbound::FileSystemModelRegistry::new(
            config.rig_dir.clone(),
        ));

    // Runtime root: all runtime artifacts (tie-offs, dispatch dirs,
    // loom-logs, state.json, .rig-log, events/) live under
    // tie-offs/<rig-basename>/ at the project level — the rig directory
    // holds reusable source only.
    let runtime_root = derive_runtime_root(&config.rig_dir);

    let rig_log_port: Arc<dyn application::ports::RigLogPort> = Arc::new(
        application::activity::InMemoryRigLog::new(std::sync::Arc::clone(
            &activity,
        )),
    );

    // State writer: writes state.json at the runtime root on a poll cycle.
    let state_writer: Arc<dyn StateWriterPort> =
        Arc::new(FileSystemStateWriter::new(runtime_root.clone()));

    // Project root is the parent of the rig directory, matching the
    // resolution in FileSystemLoomRepository::scan(). This ensures
    // relative strand_dir paths resolve against the project root,
    // not the rig directory.
    let project_root = config.rig_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| config.rig_dir.clone());

    // Git versioning: commits agent work at the project root, keeps the
    // rig out of every project commit (gitlink/stale-file guard), and
    // ensures the rig has its own git repository at startup
    // (ensure_rig_repo).
    let git_versioning: Arc<dyn GitVersioningPort> = Arc::new(
        crate::adapters::outbound::FileSystemGitVersioner::new(
            project_root.clone(),
            config.rig_dir.clone(),
        ),
    );

    // Event channels: NotifyEventSource sends StrandEvents and ConfigEvents.
    // Strand receiver is wired into the debounce engine.
    // Config receiver is wired into the ConfigEventHandler.
    let (strand_tx, strand_rx) = mpsc::channel(100);
    let (config_tx, config_rx) = mpsc::channel(100);

    // File-system event source — created once, shared via AppContext.
    // Handlers can pass this to use cases for watch/unwatch.
    let event_source: Arc<dyn application::ports::EventSource> =
        Arc::new(
            crate::adapters::outbound::NotifyEventSource::new(
                strand_tx.clone(),
                config_tx,
                project_root,
            ),
        );

    // Event queue — created here (not in the pipeline) so the system
    // event emitter can deliver straight into it. Plan 099: delivery is
    // a queue write, not a dispatched file, so the emitter and the
    // strand processor must share one queue.
    //
    // The legacy-layout migration runs FIRST: creating the events dir
    // would otherwise create the runtime root before the migration, and
    // a legacy `rig/tie-offs/` would then look like a conflict and never
    // be moved (see `start_knot`'s ordering note). The migration is
    // idempotent, so `run_startup`'s later call is a no-op.
    migrate_legacy_rig_layout(&config.rig_dir);
    let events_dir = runtime_root.join("events");
    std::fs::create_dir_all(&events_dir).unwrap_or_else(|e| {
        eprintln!(
            "WARNING: failed to create events dir {}: {e}",
            events_dir.display()
        );
    });
    let event_queue: Arc<DiskBackedEventQueue> =
        Arc::new(DiskBackedEventQueue::new(events_dir));

    // System event emitter (plan 082) — dispatches every system event to
    // subscribed consumers. Plan 099: delivery goes straight into the
    // queue as a payload-bearing entry; no event file is written.
    let system_emitter = Arc::new(
        application::usecases::SystemEventEmitter::new(
            store.clone(),
            Arc::new(crate::adapters::outbound::QueueEventDispatcher::new(
                Arc::clone(&event_queue) as Arc<dyn application::ports::StrandEventQueue>,
            )),
            config.rig_dir.clone(),
        ),
    );

    // Per-session instruction source (the tie-off **content section** —
    // the hard-coded core is never sourced): reads the rig config + the
    // linked file fresh on every new session so user edits take effect
    // immediately (no restart needed). Nothing is written into the rig.
    let instruction_source: Arc<dyn PromptInstructionSource> = Arc::new(
        FileSystemPromptInstructionSource::new(config.rig_dir.clone()),
    );

    // Per-session skill-assignment source (plan 105): the rig-config
    // `skills` list + `skills-mode`, read fresh on every new session so
    // a project can add, re-point, or remove a skill import without a
    // restart. Rooted at the **local** rig directory (project-side
    // config, even for a shim rig).
    let skill_source: Arc<dyn domain::skill_assignment::SkillAssignmentSource> =
        Arc::new(crate::adapters::outbound::FileSystemSkillAssignmentSource::new(
            config.rig_dir.clone(),
        ));

    (
        AppContext {
            system_emitter,
            instruction_source,
            skill_source,
            store,
            loom_repo,
            loom_log_port,
            tie_off_sink,
            event_source,
            event_sender: strand_tx,
            agent_runner,
            profile_repo,
            model_registry,
            rig_log_port,
            rig_config,
            loom_ids: Vec::new(),
            rig_dir: config.rig_dir.clone(),
            effective_rig_dir: config.effective_rig_dir.clone(),
            runtime_root,
            state_writer,
            git_versioning,
            strand_queue: Arc::new(std::sync::Mutex::new(None)),
            event_queue,
        },
        strand_rx,
        config_rx,
    )
}

/// Set up the event processing pipeline (queue + debounce engine).
///
/// Wires:
/// NotifyEventSource → event_sender → event_rx → DebounceEngine
/// → StrandEventQueue (disk-backed)
///
/// The `event_rx` parameter is the receiver from the channel that
/// `NotifyEventSource` sends raw events into.
///
/// This creates the queue, loads persisted events, and spawns the
/// debounce engine into the provided `JoinSet`. The process-strand
/// loop is **not** spawned here — call `spawn_process_strand_loop()`
/// after `run_startup()` completes so that persisted events are only
/// processed after looms have been discovered.
///
/// Returns the `Arc<dyn StrandEventQueue>` so it can be shared with
/// `start_state_writer` for queue visibility.
pub fn start_event_pipeline(
    ctx: &AppContext,
    event_rx: mpsc::Receiver<domain::events::StrandEvent>,
    join_set: &mut tokio::task::JoinSet<()>,
) -> Arc<DiskBackedEventQueue> {
    // Wire event_rx into the debounce engine, spawned into the join set.
    //
    // The debounce engine pushes `PendingEvent` for debounced events
    // and calls `push_shutdown()` as a sentinel after flushing pending
    // entries. ProcessStrand reads from the queue directly using
    // pop() + notified().await, breaking on Shutdown.
    // Read test debounce timing from env vars (set by test helpers),
    // falling back to production defaults.
    let debounce_window = std::env::var("KNOT_TEST_DEBOUNCE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(application::debounce::DEFAULT_DEBOUNCE_WINDOW);
    let check_interval = std::env::var("KNOT_TEST_CHECK_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(application::debounce::DEFAULT_CHECK_INTERVAL);

    // The queue is created with the context (plan 099 — the system-event
    // emitter delivers into the same queue) and drained here. Its
    // directory was created by `DiskBackedEventQueue::new`.
    let debounce_queue: Arc<DiskBackedEventQueue> = Arc::clone(&ctx.event_queue);
    // Load persisted events from disk before starting the debounce engine.
    // This ensures any events left over from a previous run are re-queued
    // before new file-watcher events arrive.
    let loaded = debounce_queue.load_persisted();
    if loaded > 0 {
        eprintln!("[startup] loaded {} persisted event(s) from disk", loaded);
        // Plan 089 (D9): a restored entry is a run that never finished. Say
        // so once, at restart, instead of letting the next `KnotProcessing`
        // look like a mysterious re-run of old work.
        for event in abandoned_runs(&*debounce_queue) {
            crate::adapters::service_log::log_loom_event_line(&event);
        }
    }

    let debounce_queue = application::debounce::DebounceEngine::spawn_with_receiver_with_window_and_queue(
        event_rx, join_set, debounce_window, check_interval, debounce_queue,
    );

    // Store the queue Arc in AppContext so WriteState can snapshot it.
    {
        let mut guard = ctx.strand_queue.lock().unwrap();
        *guard = Some(Arc::clone(&debounce_queue) as Arc<dyn StrandEventQueue>);
    }

    debounce_queue
}

/// Spawn the process-strand loop as a background task.
///
/// Call this **after** `run_startup()` completes so that looms are
/// discovered before any persisted events are processed. If called
/// before discovery, persisted events referencing those looms will
/// fail with "loom not found".
///
/// Wires the process-strand loop to read from the disk-backed queue,
/// execute agent invocations, and log queue idle events.
/// Build the `ProcessStrand` use case from the app context.
///
/// Shared by the service loop (`spawn_process_strand_loop`) and the
/// single-event stepper (`step_knot`): both wire the real adapters
/// (content inspector, filesystem dispatcher) and the queue (for late
/// removal).
pub fn build_process_strand(
    ctx: &AppContext,
    debounce_queue: &Arc<DiskBackedEventQueue>,
) -> Arc<application::usecases::ProcessStrand> {
    Arc::new(
        application::usecases::ProcessStrand::new(
            ctx.store.clone(),
            Arc::clone(&ctx.loom_log_port),
            Arc::clone(&ctx.agent_runner),
            Arc::clone(&ctx.tie_off_sink),
            ctx.rig_config.clone(),
            ctx.rig_dir.clone(),
            Arc::clone(&ctx.profile_repo),
            Arc::clone(&ctx.model_registry),
            Arc::clone(&ctx.rig_log_port),
            Arc::clone(&ctx.git_versioning),
            Arc::new(crate::adapters::outbound::ContentInspectorChecker),
            // Plan 099: agent-event delivery is a direct queue write —
            // the emitted payload rides the entry, no dispatched file.
            Arc::new(crate::adapters::outbound::QueueEventDispatcher::new(
                Arc::clone(debounce_queue) as Arc<dyn application::ports::StrandEventQueue>,
            )),
            Some(Arc::clone(debounce_queue) as Arc<dyn domain::events::StrandQueueAccessor>),
        )
        .with_system_emitter(Arc::clone(&ctx.system_emitter))
        .with_instruction_source(Arc::clone(&ctx.instruction_source))
        .with_skill_source(Arc::clone(&ctx.skill_source))
        // Plan 105: knot/profile frontmatter `skills` links resolve
        // against the effective rig (plan 100) — the served side.
        .with_effective_rig_dir(ctx.effective_rig_dir.clone()),
    )
}

/// Fallback disk-poll interval for the pipeline loop's wait
/// (issue-004).
///
/// The queue is disk-backed and the `Notify` fast path only fires for
/// in-process pushes (`push` / `push_or_replace` / `push_shutdown`).
/// An event file written by another process — the documented manual
/// dispatch (hand-written `Event`-kind entry in
/// `tie-offs/<rig>/events/`) — notifies nothing, so the idle wait is
/// capped by this interval and the disk re-scanned on each fallback
/// wake. The disk remains the source of truth; the timer only
/// supplies the wake.
const IDLE_WAKE_POLL: Duration = Duration::from_secs(2);

/// Peek the next event without removing it, or `None` when the
/// shutdown was signalled and the queue has drained.
///
/// The `notified()` future is created (permit armed) **before** the
/// `front()` check, closing the lost-wake window: a push that lands
/// before the arm is visible to the fresh `front()` scan, and a push
/// that lands after the arm is captured by the armed permit. A front
/// hit drops the armed future — harmless, the event is already in
/// hand.
///
/// The wait is bounded by `wake_fallback` (issue-004): in-process
/// pushes wake through the `Notify` immediately; an event written
/// straight to the events dir by another process surfaces on the
/// next timed `front()` re-scan. A fallback timeout is not an error
/// — the loop simply re-arms and re-checks the disk.
async fn next_event(
    queue: &Arc<DiskBackedEventQueue>,
    wake_fallback: Duration,
) -> Option<domain::pending_event::PendingEvent> {
    loop {
        let wait = queue.notified(); // permit armed before check
        if let Some(item) = queue.front() {
            return Some(item); // armed future dropped — harmless
        }
        if queue.shutdown_signaled() {
            return None;
        }
        // Bounded wait: the timeout is the disk-poll fallback, not a
        // failure — loop round and re-scan the disk.
        let _ = tokio::time::timeout(wake_fallback, wait).await;
    }
}

pub fn spawn_process_strand_loop(
    ctx: &AppContext,
    debounce_queue: Arc<DiskBackedEventQueue>,
    join_set: &mut tokio::task::JoinSet<()>,
) {
    // Clone debounce_queue and the rig-log port before moving into
    // the closure.
    let debounce_queue_inner = Arc::clone(&debounce_queue);
    let rig_log_port = Arc::clone(&ctx.rig_log_port);
    let system_emitter = Arc::clone(&ctx.system_emitter);
    let use_case = build_process_strand(ctx, &debounce_queue_inner);
    join_set.spawn(async move {
        // Process strand events with queue idle detection.
        //
        // After each event, poll for 500ms — if no event arrives,
        // write QueueIdle to the rig-log and go back to blocking.
        //
        // `is_burst_active` controls whether the next read is blocking
        // (idle, wait for first event) or timed (drain check, detect end
        // of burst). This keeps a single flat loop with no nesting.
        //
        // Wake persistence: `next_event` arms the `notified()` permit
        // **before** its `front()` check, so a queued event always
        // wakes the loop — in the blocking (idle) wait and in the
        // timed (burst-drain) wait alike. A push before the arm is
        // visible to the fresh scan; a push after the arm is held by
        // the armed permit. The only idle state is a genuinely empty
        // queue — plus, since issue-004, the bounded wait: an event
        // file written straight to the events dir by another process
        // (the documented manual dispatch) never notifies, so the
        // wait is capped by `IDLE_WAKE_POLL` and the disk is re-
        // scanned on every fallback wake.
        //
        // Late-removal (at-least-once) loop: the queue is **peeked** via
        // `front()` — the event file survives while processing is in
        // flight, and `ProcessStrand::execute_with_pending` removes it
        // exactly once after processing (on success, before the git
        // commit; on failure, at the point of failure). The shutdown
        // sentinel is never surfaced through `front()`: the loop breaks
        // when `front()` is `None` **and** `shutdown_signaled()` —
        // drain-on-shutdown, events queued before the signal are still
        // processed.
        let poll_window = Duration::from_millis(500);
        let mut is_burst_active = false;

        loop {
            // Peek the next item from the StrandEventQueue:
            //   Some(event) → real event (still on disk — late removal)
            //   None        → shutdown signalled and queue drained
            let next_item: Option<domain::pending_event::PendingEvent> = if is_burst_active {
                match tokio::time::timeout(
                    poll_window,
                    next_event(&debounce_queue_inner, IDLE_WAKE_POLL),
                ).await {
                    Ok(item) => item,
                    Err(_) => {
                        // Timeout: burst has ended — queue is idle. The
                        // `[EVENT] QueueIdle` line is emitted by the rig-log
                        // adapter on append (plan 083).
                        let ts = application::usecases::format_timestamp();
                        if let Err(e) = rig_log_port.append(
                            domain::events::RigLogEvent::QueueIdle {
                                timestamp: ts,
                            },
                        ) {
                            eprintln!("[pipeline] QueueIdle WRITE FAILED: {e}");
                        }
                        // System event (plan 082) — rig-scoped QueueIdle.
                        // No loom-log EventsDispatched record (rig scope
                        // has no loom); dispatch is best-effort.
                        if let Err(e) = system_emitter.emit(
                            &application::usecases::EventScope::Rig,
                            "QueueIdle",
                            std::collections::HashMap::new(),
                            Some(
                                "Strand queue is idle — all pending events \
                                 processed"
                                    .to_string(),
                            ),
                        ) {
                            eprintln!("[pipeline] QueueIdle dispatch failed: {e}");
                        }
                        is_burst_active = false;
                        continue;
                    }
                }
            } else {
                // Queue is idle; block until a fresh event arrives or
                // the shutdown drains the queue. The block is bounded
                // by the disk-poll fallback (issue-004): out-of-
                // process writes to the events dir have no `Notify`
                // to fire, so they surface on the next fallback
                // re-scan instead of waiting for a restart.
                next_event(&debounce_queue_inner, IDLE_WAKE_POLL).await
            };

            // Shutdown signalled and queue drained — exit.
            let Some(pending) = next_item else { break };
            is_burst_active = true;

            // Late removal: hand the pending event to ProcessStrand,
            // which removes the event file exactly once — on success
            // before the git commit, on failure at the point of failure.
            // An unconvertible event (unknown kind) is consumed inside
            // `execute_with_pending`, so it can never poison the loop.
            //
            // Run agent execution on a blocking thread so the tokio
            // task yields. This allows the task to be aborted during
            // shutdown — without this, the synchronous execute() call
            // blocks the tokio thread with no yield point, preventing
            // graceful shutdown (process hangs on Ctrl+C).
            let pending_for_run = pending.clone();
            let use_case = Arc::clone(&use_case);
            let result = tokio::task::spawn_blocking(
                move || use_case.execute_with_pending(&pending_for_run),
            ).await;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    eprintln!("[pipeline] ProcessStrand error: {e}");
                }
                Err(e) => {
                    eprintln!("[pipeline] ProcessStrand blocking task failed: {e}");
                }
            }
            // Loop continues — next poll will use timeout (drain check).
        }
    });
}

/// Move one legacy runtime path to the runtime root.
///
/// No-op when `src` does not exist. When `dst` already exists, the
/// destination is kept and the source is left in place for manual
/// resolution (no data loss) — a warning is logged in either
/// failure case, never an error: startup continues with whatever
/// layout is on disk.
fn move_legacy_path(src: &StdPath, dst: &StdPath, label: &str, moved: &mut Vec<String>) {
    if !src.exists() {
        return;
    }
    if dst.exists() {
        eprintln!(
            "WARNING: [startup] migration conflict: {label} — {} already exists; legacy {} kept for manual resolution",
            dst.display(),
            src.display(),
        );
        return;
    }
    match std::fs::rename(src, dst) {
        Ok(()) => moved.push(label.to_string()),
        Err(e) => eprintln!(
            "WARNING: [startup] migration: failed to move {label} ({} → {}): {e}",
            src.display(),
            dst.display(),
        ),
    }
}

/// Migrate a rig from the legacy layout — runtime artifacts inside the
/// rig directory — to the project-level runtime root.
///
/// Moves (subtree preserved):
/// - `rig/tie-offs/` → the runtime root itself (its `{loom-id}/` tree
///   becomes the runtime root's `{loom-id}/` tree)
/// - `rig/state.json` → `<runtime-root>/state.json`
/// - `rig/.rig-log` → `<runtime-root>/.rig-log`
/// - `rig/events/` → `<runtime-root>/events/`
///
/// Idempotent: a rig already on the new layout is a no-op (and no
/// empty runtime root is created). Destination-exists conflicts keep
/// the destination and warn; the source stays for manual resolution.
/// All failures are non-fatal warnings — the rig directory is left
/// source-only whenever a move succeeds.

/// Plan 088 (D1): the project root that hosts `.pi/settings.json`: the
/// rig dir's parent (plan 068 layout), falling back to CWD for a bare
/// relative rig dir, then to the rig dir itself (filesystem-root
/// degenerate case, mirroring `derive_runtime_root`).
fn derive_project_root(rig_dir: &StdPath) -> PathBuf {
    rig_dir
        .parent()
        .map(StdPath::to_path_buf)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| rig_dir.to_path_buf())
}

/// Plan 088: the two pi settings files the startup self-heal and the
/// plan 080 warning read: the project-level `.pi/settings.json` (Knot's
/// own file) and the global `~/.pi/agent/settings.json` (the
/// operator's — never written). `None` when `HOME` is unset (the global
/// file's location is unknown — treated as absent, as before).
fn pi_settings_paths(rig_dir: &StdPath) -> Option<(PathBuf, PathBuf)> {
    let project_settings =
        derive_project_root(rig_dir).join(".pi").join("settings.json");
    let Some(home) = std::env::var_os("HOME") else {
        return None;
    };
    let global_settings =
        std::path::Path::new(&home).join(".pi/agent/settings.json");
    Some((project_settings, global_settings))
}

/// Plan 088 (D1): self-heal the project's `.pi/settings.json` so pi's
/// auto-compaction is enabled for rig sessions.
///
/// The project file is Knot's own file (knot-init seeds it); the service
/// maintains it at startup. The global `~/.pi/agent/settings.json` is
/// the operator's and is **never** written.
///
/// - an **explicit** project `compaction.enabled` (true or false) →
///   untouched: an explicit `false` is an operator opt-out, honoured
///   (the plan 080 warning still fires);
/// - project file **absent, or without an explicit**
///   `compaction.enabled`, and the effective setting resolves to
///   disabled (the global file explicitly says `false` — the legacy-rig
///   case the 080 warning used to cover) → **merge**
///   `{"compaction": {"enabled": true}}` into the project file,
///   preserving every existing key;
/// - project file **unparseable** (or with a non-object root / a
///   non-object `compaction`) → do **not** clobber unknown content;
/// - any **write failure** (permissions, missing `.pi/` parent that
///   cannot be created) → non-fatal.
///
/// Every "did not / could not enable" branch falls back to the plan 080
/// startup warning, which names the reason.
fn ensure_pi_compaction_enabled(
    project_settings: &StdPath,
    global_settings: &StdPath,
) {
    // An explicit project-level `compaction.enabled` (true or false) is
    // the operator's decision — do nothing.
    if PiJsonAgentRunner::read_pi_compaction_enabled(project_settings)
        .is_some()
    {
        return;
    }
    // No explicit project setting — the effective state is pi's default
    // (`true`) unless the global file explicitly disables it.
    if PiJsonAgentRunner::effective_pi_compaction_enabled(
        project_settings,
        global_settings,
    ) {
        return;
    }
    // The effective setting resolves to disabled (global
    // `compaction.enabled: false`, no project override). Merge
    // `{"compaction": {"enabled": true}}` into the project file,
    // preserving every existing key.
    let mut value = serde_json::Value::Object(serde_json::Map::new());
    if let Ok(raw) = std::fs::read_to_string(project_settings) {
        match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(existing) => value = existing,
            Err(_) => {
                // Unparseable project file — do not clobber unknown
                // content; the 080 warning names the reason.
                return;
            }
        }
    }
    let Some(root) = value.as_object_mut() else {
        // A non-object JSON root is not a settings file — do not
        // clobber it; the 080 warning names the reason.
        return;
    };
    let compaction = root
        .entry("compaction")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    let Some(compaction) = compaction.as_object_mut() else {
        // `compaction` exists but is not an object — do not clobber
        // it; the 080 warning names the reason.
        return;
    };
    compaction.insert("enabled".to_string(), serde_json::Value::Bool(true));
    if let Some(parent) = project_settings.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            // Missing `.pi/` parent that cannot be created — non-fatal;
            // the 080 warning fires.
            return;
        }
    }
    let pretty = match serde_json::to_string_pretty(&value) {
        Ok(pretty) => pretty,
        Err(e) => {
            eprintln!(
                "WARNING: [startup] could not serialize pi settings for {}: {e}",
                project_settings.display()
            );
            return;
        }
    };
    if let Err(e) = std::fs::write(project_settings, pretty) {
        eprintln!(
            "WARNING: [startup] could not enable pi auto-compaction in {}: {e}",
            project_settings.display()
        );
        return;
    }
    eprintln!(
        "[KNOT] enabled pi auto-compaction for this project (merged \"compaction\": {{\"enabled\": true}} into {})",
        project_settings.display()
    );
}

/// Plan 088 (D1): run the project-settings self-heal for a rig (the
/// paths are derived from the rig dir). The plan 080 warning still runs
/// afterwards and fires for every "did not enable" branch.
fn ensure_pi_compaction_enabled_for_rig(rig_dir: &StdPath) {
    let Some((project_settings, global_settings)) =
        pi_settings_paths(rig_dir)
    else {
        return;
    };
    ensure_pi_compaction_enabled(&project_settings, &global_settings);
}

/// Plan 080 (088: reason-annotated): warn at startup when pi's
/// auto-compaction is disabled for this project.
///
/// Knot's context-overflow recovery relies on pi's built-in
/// compact-and-continue (plan 079), which pi settings alone control —
/// there is no CLI flag. When the effective setting resolves to
/// disabled, an overflow fails the strand with `ContextLimitReached`
/// instead of recovering. The warning names why the startup self-heal
/// (plan 088, D1) did not enable it: an explicit project-level
/// opt-out, an unparseable project settings file, or a write failure.
/// Non-fatal: the settings are the operator's to change.
fn warn_if_pi_compaction_disabled(rig_dir: &StdPath) {
    let Some((project_settings, global_settings)) = pi_settings_paths(rig_dir)
    else {
        return;
    };
    if PiJsonAgentRunner::effective_pi_compaction_enabled(
        &project_settings,
        &global_settings,
    ) {
        return;
    }
    eprintln!(
        "WARNING: pi auto-compaction is disabled for this project — \
         context overflow cannot auto-recover in rig sessions (plan 079); \
         strands fail with ContextLimitReached instead. Reason: {} (to \
         enable compaction, write \
         {{\"compaction\": {{\"enabled\": true}}}} to {})",
        pi_compaction_disabled_reason(&project_settings),
        project_settings.display(),
    );
}

/// Plan 088: classify why the effective pi compaction setting is
/// disabled even after the startup self-heal, for the plan 080
/// warning's reason clause.
fn pi_compaction_disabled_reason(project_settings: &StdPath) -> String {
    match PiJsonAgentRunner::read_pi_compaction_enabled(project_settings) {
        Some(false) => format!(
            "explicit opt-out — compaction.enabled is false in {}",
            project_settings.display()
        ),
        Some(true) => "project settings enable compaction".to_string(),
        None => {
            // No explicit project boolean: either the file is absent
            // (global `false` with no override — the self-heal write
            // failed) or the file exists but does not carry a boolean
            // `compaction.enabled` (unparseable / non-object).
            match std::fs::read_to_string(project_settings) {
                Ok(_) => format!(
                    "project settings file {} does not carry a boolean compaction.enabled — left untouched by the self-heal",
                    project_settings.display()
                ),
                Err(_) => format!(
                    "no project-level override — compaction.enabled is false in the global pi settings (the self-heal write failed or was not applicable)"
                ),
            }
        }
    }
}

/// Must run before discovery and watcher registration so that moved
/// dispatch directories, loom-logs, and the event queue are used at
/// their new paths immediately (loom-log appends and watch
/// registrations derive their paths at call time).
fn migrate_legacy_rig_layout(rig_dir: &StdPath) {
    let runtime_root = derive_runtime_root(rig_dir);
    let mut moved: Vec<String> = Vec::new();

    // 1. The legacy tie-off tree becomes the runtime root itself. The
    //    parent (`tie-offs/`) must exist for the rename target.
    let legacy_tieoffs = rig_dir.join("tie-offs");
    if legacy_tieoffs.exists() {
        if let Some(parent) = runtime_root.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            eprintln!(
                "WARNING: [startup] migration: failed to create {}: {e}",
                parent.display(),
            );
            return;
        }
        move_legacy_path(
            &legacy_tieoffs,
            &runtime_root,
            "tie-offs/",
            &mut moved,
        );
    }

    // 2. Remaining runtime artifacts — create the runtime root when
    //    needed (it may not exist if there was no legacy tie-offs
    //    tree). A fresh rig gets no empty runtime root.
    let remaining = [
        ("state.json", "state.json"),
        (".rig-log", ".rig-log"),
        ("events", "events/"),
    ];
    if remaining
        .iter()
        .any(|(name, _)| rig_dir.join(name).exists())
    {
        if let Err(e) = std::fs::create_dir_all(&runtime_root) {
            eprintln!(
                "WARNING: [startup] migration: failed to create runtime root {}: {e}",
                runtime_root.display(),
            );
            return;
        }
        for (name, label) in remaining {
            move_legacy_path(
                &rig_dir.join(name),
                &runtime_root.join(name),
                label,
                &mut moved,
            );
        }
    }

    if !moved.is_empty() {
        eprintln!(
            "[startup] migrated legacy layout: {} → {}",
            moved.join(", "),
            runtime_root.display(),
        );
    }
}

/// Plan 099: startup detection of the retired tie-off/dispatch layout.
///
/// Before the unified log, tie-offs lived in per-knot files
/// (`<runtime-root>/<loom-id>/tie-off-<knot>.md`) and event delivery
/// wrote dispatched `event-*.md` files into per-`EventId` directories
/// (`<runtime-root>/<loom-id>/<EventId>/`). Both are retired: the
/// unified `tie-offs.log` and payload-bearing queue entries replaced
/// them. This function logs one `[KNOT][CONFIG]` deprecation line per
/// artefact found — no backfill, no read of the content; the old files
/// stay where they are and git history owns them. Returns the narrated
/// detail lines (in discovery order) so tests can assert on them
/// without capturing stderr.
fn detect_retired_layout_artifacts(
    runtime_root: &StdPath,
) -> Vec<String> {
    let mut details = Vec::new();
    let Ok(entries) = std::fs::read_dir(runtime_root) else {
        return details; // No runtime root — nothing was ever written here.
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy().into_owned();
        if path.is_file() {
            if name.starts_with("tie-off-") && name.ends_with(".md") {
                let detail = format!(
                    "per-knot tie-off file {} is no longer written \
                     or read — the unified log is {}",
                    path.display(),
                    runtime_root.join("tie-offs.log").display(),
                );
                crate::adapters::logging::log_config_event(
                    "retired-layout",
                    &detail,
                );
                details.push(detail);
            }
            continue;
        }
        if !path.is_dir() || name == "events" {
            continue;
        }
        // Plan 107: pre-0.69.0 per-session frozen system-prompt
        // artifacts were written to `system-prompts/` under the runtime
        // root. They are now opt-in via the rig config's
        // `system-prompt-artifact-dir` — one deprecation line, and the
        // existing directory (and its per-session files) can be
        // deleted: Knot no longer writes or reads it.
        if name == "system-prompts" {
            let detail = format!(
                "per-session system-prompt artifacts in {} are no \
                 longer written — they are opt-in via the rig \
                 config's system-prompt-artifact-dir (Knot 0.69.0); \
                 the existing directory can be deleted",
                path.display(),
            );
            crate::adapters::logging::log_config_event(
                "retired-layout",
                &detail,
            );
            details.push(detail);
            continue;
        }
        // A loom-named directory under the runtime root: per-knot
        // tie-off files inside it, and per-EventId dispatch
        // directories (subdirs holding event-*.md).
        let Ok(sub) = std::fs::read_dir(&path) else {
            continue;
        };
        for s in sub.flatten() {
            let sp = s.path();
            let sn = s.file_name();
            let sn = sn.to_string_lossy().into_owned();
            if sp.is_file() && sn.starts_with("tie-off-") && sn.ends_with(".md") {
                let detail = format!(
                    "per-knot tie-off file {} is no longer written \
                     or read — the unified log is {}",
                    sp.display(),
                    runtime_root.join("tie-offs.log").display(),
                );
                crate::adapters::logging::log_config_event(
                    "retired-layout",
                    &detail,
                );
                details.push(detail);
            } else if sp.is_dir() {
                let has_dispatched = std::fs::read_dir(&sp)
                    .map(|rd| {
                        rd.flatten().any(|e| {
                            let n = e.file_name();
                            let n = n.to_string_lossy();
                            n.starts_with("event-") && n.ends_with(".md")
                        })
                    })
                    .unwrap_or(false);
                if has_dispatched {
                    let detail = format!(
                        "dispatch directory {} is no longer written \
                         or read — delivery is a direct queue write",
                        sp.display(),
                    );
                    crate::adapters::logging::log_config_event(
                        "retired-layout",
                        &detail,
                    );
                    details.push(detail);
                }
            }
        }
    }
    details
}

/// Run the startup discovery and registration sequence.
///
/// After building the AppContext, this:
/// 1. Migrates the legacy layout (runtime artifacts out of the rig)
/// 2. Ensures the rig has its own git repository
/// 3. Runs DiscoverLooms to scan rig and register looms
/// 4. DiscoverLooms handles log events, storage, and watchers internally
/// 5. Returns list of discovered looms
///
/// Migration precedes discovery so fresh `KnotRegistered`/
/// `LoomStarted` events are the first recorded activity of the run.
///
/// Returns the list of discovered looms.
pub fn run_startup(
    ctx: &AppContext,
    rig_dir: &StdPath,
) -> std::io::Result<Vec<Loom>> {
    let created = seed_rig_dir(rig_dir)?;
    if created {
        // Plan 106 safety net: launch paths validate rig names, so a
        // rig-dir creation at startup is unexpected — always narrate.
        eprintln!(
            "WARNING: created new rig '{}' — creation is normally `knot init`'s act",
            rig_dir.display()
        );
    }

    // Ensure the rig has its own git repository and the parent project
    // repo (if any) excludes it. Idempotent and non-fatal — runs after
    // rig-dir creation and before any watcher registration.
    if let Err(e) = ctx.git_versioning.ensure_rig_repo(rig_dir) {
        eprintln!("WARNING: rig git init: {e}");
    }

    startup_discovery(ctx, rig_dir)
}

/// `knot init` — the single creation act (plan 106). Seeds the rig
/// directory (see [`seed_rig_dir`]) and ensures it has its own git
/// repository with parent-exclusion, then returns without starting a
/// service. Idempotent. Returns `true` when the directory itself was
/// created by this call.
pub fn init_rig(rig_dir: &StdPath) -> std::io::Result<bool> {
    let created = seed_rig_dir(rig_dir)?;
    let git = crate::adapters::outbound::FileSystemGitVersioner::new(
        derive_project_root(rig_dir),
        rig_dir.to_path_buf(),
    );
    if let Err(e) = git.ensure_rig_repo(rig_dir) {
        eprintln!("WARNING: rig git init: {e}");
    }
    Ok(created)
}

/// The shared creation path for `knot init` and the `run_startup`
/// safety net: the rig directory, `.workspace-agent-config.yaml` and
/// `models.yml` (existing files never clobbered), the pi compaction
/// self-heal and warning, the legacy-layout migration, and the
/// retired-layout diagnostics. Idempotent. Returns `true` when the
/// directory itself was created by this call.
fn seed_rig_dir(rig_dir: &StdPath) -> std::io::Result<bool> {
    let created = !rig_dir.exists();
    std::fs::create_dir_all(rig_dir).map_err(|e| {
        eprintln!("WARNING: failed to create rig dir {}: {e}", rig_dir.display());
        e
    })?;

    // Auto-create agent config file if missing so the rig has an explicit
    // config rather than relying on implicit defaults.
    let config_path = rig_dir.join(".workspace-agent-config.yaml");
    if !config_path.exists() {
        let config = r#"# Rig-level agent configuration.
#
# agent-adapter: which adapter to use for Pi invocations.
#   pi-json  — JSON-L stream with session ID + token usage capture (default)
#   pi-stdio — plain text stdout
#   pi-rpc   — JSON command/response (RPC); the only adapter that samples
#              session context and can steer mid-session (required for the
#              per-model `ctx-wrap-up-limit` wrap-up feature)
#
# Instruction links (optional): full replacement for the two
# overridable instruction documents injected into knot prompts. The
# hard-coded cores (the universal tie-off contract sentence; the event
# acknowledgement, format, and rules) are compiled into the Knot
# binary and cannot be overridden per rig.
#
# tie-off-instruction-file: full replacement for the default tie-off
#   instruction (the `## Tie-Off Content` section — the tie-off's
#   header/narrative content). Injected into EVERY knot, every new
#   session.
#   e.g. tie-off-instruction-file: knot-template/knot-tie-off-content.md
#
# event-content-instruction-file: full replacement for the default
#   event-content guide (the `## Event Content Guide` section — how to
#   fill in the event blocks). Injected only when the knot has
#   subscriber events.
#   e.g. event-content-instruction-file: knot-template/knot-event-content.md
#
# Each key names a file (absolute path, relative to this rig directory,
# ~/..., or a file:// URL — http(s) is refused) whose full content
# replaces the default section, pulled fresh on every new session.
# A missing/unreadable link falls back to the embedded default for
# that section only. The `knot-template` skill (the Knot skills
# library) is the procedure for creating these files from the shipped
# templates.
#
# (tie-off-content-instruction-file: the 0.60.0–0.64.x combined key —
# retired in Knot 0.65.0. Existing files keep parsing; the key is no
# longer honoured and produces a service-log warning. Split the linked
# file at the `## Event Content Guide` heading and re-link the halves
# under the two keys above — see the `knot-update` skill.)
#
# Debugging surface (disabled by default):
#
# system-prompt-artifact-dir: directory for the frozen per-session
#   system-prompt artifacts (<session-id>.md), served to the adapter
#   via --append-system-prompt <artifact>. A local directory (absolute
#   path, relative to this rig directory, or ~/...). ABSENT (the
#   default) → no artifacts are written at all — the adapters compose
#   the identical prompt inline. Enabling it is opt-in; Knot no longer
#   writes tie-offs/<rig>/system-prompts/ (Knot 0.69.0).
#   e.g. system-prompt-artifact-dir: ~/.cache/knot/<rig>/system-prompts
#
agent-adapter: pi-json
"#;
        std::fs::write(&config_path, config).map_err(|e| {
            eprintln!("WARNING: failed to write {}: {e}", config_path.display());
            e
        })?;
    }

    // Auto-create the model registry file if missing so the rig has an
    // explicit (empty) registry rather than an absent file. Idempotent:
    // an existing models.yml is never overwritten.
    let models_path = rig_dir.join("models.yml");
    if !models_path.exists() {
        let models_template = r#"# Rig-level model registry.
#
# Maps model aliases to {provider, model} pairs. Profiles reference an
# alias via `model-ref:` in their frontmatter; the alias is resolved
# fresh on every strand, so swapping the model behind an alias is a
# single edit here — picked up live, without a restart.
#
# Both `provider` and `model` are required per alias. `thinking-level`
# is optional: a default reasoning effort for every profile that
# resolves the alias. A profile's own `thinking-level` (in its
# frontmatter) overrides the alias default. Allowed values:
# `off | minimal | low | medium | high | xhigh`. Omitting it lets pi's
# own settings default apply (omission is NOT the same as `off`).
# `ctx-wrap-up-limit` is optional (tokens): with the `pi-rpc` adapter,
# when a run's session context crosses this value the agent is steered
# to wrap up gracefully instead of running into the hard window limit.
# Set it to `0` (or omit) to disable. e.g.:
#
# models:
#   default:
#     provider: openai
#     model: gpt-4o
#     thinking-level: low
#     ctx-wrap-up-limit: 150000
#
# While `models:` is absent (or empty), the registry is empty: profiles
# with `model-ref` fail to resolve (ModelRefNotFound); profiles with a
# direct provider/model spec are unaffected.
"#;
        std::fs::write(&models_path, models_template).map_err(|e| {
            eprintln!("WARNING: failed to write {}: {e}", models_path.display());
            e
        })?;
    }

    // Plan 088 (D1): self-heal the project's .pi/settings.json so pi's
    // auto-compaction is enabled for rig sessions (merge, never
    // clobber; the global file is never written). Runs before watcher
    // registration, next to the plan 080 check.
    ensure_pi_compaction_enabled_for_rig(rig_dir);

    // Plan 080: warn when pi compaction is still disabled for this
    // project after the self-heal (explicit opt-out, unparseable
    // file, or write failure) — rig sessions cannot then recover from a
    // context overflow in-process (plan 079), and the strand fails
    // fast with ContextLimitReached instead of continuing. The check
    // reads the same settings files pi resolves (project
    // .pi/settings.json over global ~/.pi/agent/settings.json; pi's
    // default is enabled).
    warn_if_pi_compaction_disabled(rig_dir);

    // Migrate the legacy layout (runtime artifacts inside the rig dir)
    // to the project-level runtime root. Idempotent and non-fatal —
    // runs after rig-dir creation and before any watcher registration.
    migrate_legacy_rig_layout(rig_dir);

    // Plan 099: name the retired-layout artefacts once, at startup.
    // The per-knot tie-off files and the per-EventId dispatch
    // directories no longer have a writer or a reader — the service
    // owns the new format (`tie-offs.log` + queue entries). The old
    // files are left in place (git history owns them); this is a
    // diagnostic, not a migration.
    detect_retired_layout_artifacts(&derive_runtime_root(rig_dir));

    Ok(created)
}

/// Loom discovery and rig-watch registration — the tail of
/// `run_startup`, running after creation/seeding and git init.
fn startup_discovery(
    ctx: &AppContext,
    rig_dir: &StdPath,
) -> std::io::Result<Vec<Loom>> {
    let discover = application::usecases::DiscoverLooms::new(
        Arc::clone(&ctx.loom_repo),
        Arc::clone(&ctx.loom_log_port),
        ctx.store.clone(),
        Arc::clone(&ctx.event_source),
    )
    .with_system_emitter(Arc::clone(&ctx.system_emitter));

    // Shim rig (plan 100): the workflow (looms, knot files,
    // profiles) is served from the effective (external) rig
    // directory. Local looms and profiles are ignored — each is
    // listed at startup so the operator sees exactly what the shim
    // is not running.
    let is_shim = ctx.effective_rig_dir != rig_dir;
    if is_shim {
        eprintln!(
            "[KNOT][CONFIG] shim rig active — workflow served from external rig '{}'",
            ctx.effective_rig_dir.display()
        );
        if let Ok(entries) = std::fs::read_dir(rig_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if path.is_dir() && name.ends_with("-loom") {
                    eprintln!(
                        "[KNOT][CONFIG] WARNING: shim rig ignores local loom '{name}' (external rig is active)"
                    );
                }
            }
        }
        let local_profiles = rig_dir.join("profiles");
        if local_profiles.is_dir()
            && let Ok(entries) = std::fs::read_dir(&local_profiles)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && path.extension().and_then(|e| e.to_str()) == Some("md")
                {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "?".to_string());
                    eprintln!(
                        "[KNOT][CONFIG] WARNING: shim rig ignores local profile '{name}' (external rig is active)"
                    );
                }
            }
        }
    }

    let looms = discover
        .execute(&ctx.effective_rig_dir)
        .map_err(|e| {
            std::io::Error::other(e.to_string())
        })?;

    // Register rig directory watch — auto-discover new `*-loom` directories
    // and knot changes within existing looms. Also present in step mode
    // so in-cycle writes (dispatched events, tie-offs) are captured into
    // the queue. Shim rig: the watch follows the effective (external)
    // rig directory, so external edits hot-reload live.
    ctx.event_source
        .register_watch(ctx.effective_rig_dir.clone(), WatchType::Rig);
    if let Err(e) = ctx.event_source.watch(&ctx.effective_rig_dir) {
        eprintln!("WARNING: failed to watch rig dir: {e}");
    }

    Ok(looms)
}

/// Start the config event processing pipeline.
///
/// Wires:
/// NotifyEventSource → config_sender → config_rx → ConfigEventHandler
///
/// The `config_rx` parameter is the receiver from the channel that
/// `NotifyEventSource` sends config events (new looms, knot changes)
/// into. The handler updates `LoomStore`, manages watchers, and writes
/// loom-log entries.
///
/// Spawns the config handler into the provided `JoinSet` and returns
/// its handle.
///
/// `step_knot` aborts this task as part of its shutdown cascade: the
/// handler holds an `event_source` clone (and with it the strand
/// channel senders), so aborting it closes the strand channel and the
/// debounce engine flushes in-cycle events to the queue.
pub fn start_config_pipeline(
    ctx: &AppContext,
    mut config_rx: mpsc::Receiver<ConfigEvent>,
    join_set: &mut tokio::task::JoinSet<()>,
) -> tokio::task::AbortHandle {
    let repository = Arc::clone(&ctx.loom_repo);
    let log_port = Arc::clone(&ctx.loom_log_port);
    let store = ctx.store.clone();
    let event_source = Arc::clone(&ctx.event_source);
    let rig_path = ctx.rig_dir.clone();
    let system_emitter = Arc::clone(&ctx.system_emitter);

    join_set.spawn(async move {
        let use_case = application::usecases::ConfigEventHandler::new(
            repository,
            log_port,
            store,
            event_source,
            rig_path,
        )
        .with_system_emitter(system_emitter);
        while let Some(event) = config_rx.recv().await {
            if let Err(e) = use_case.execute(event) {
                eprintln!("ConfigEventHandler error: {e}");
            }
        }
    })
}

/// Start the state writer background task.
///
/// Spawns a `tokio::task` that polls every 5 seconds, builds a
/// `RigState` snapshot from the current in-memory state, and writes
/// it atomically to `{runtime-root}/state.json`. Includes the current
/// strand event queue contents in the snapshot.
///
/// The task writes immediately on start (so `state.json` exists right
/// away), then enters the 5-second poll cycle.
///
/// Spawns into the provided `JoinSet` so it is a child of the server
/// task and is aborted when the server stops.
pub fn start_state_writer(
    ctx: &AppContext,
    join_set: &mut tokio::task::JoinSet<()>,
) {
    let store = ctx.store.clone();
    let log_port = Arc::clone(&ctx.loom_log_port);
    let profile_repo = Arc::clone(&ctx.profile_repo);
    let model_registry = Arc::clone(&ctx.model_registry);
    let state_writer = Arc::clone(&ctx.state_writer);
    let rig_dir = ctx.rig_dir.clone();
    // Shim rig provenance (plan 100): Some(external) when the
    // effective rig differs from the local rig dir.
    let external_rig = if ctx.effective_rig_dir != ctx.rig_dir {
        Some(ctx.effective_rig_dir.clone())
    } else {
        None
    };
    let strand_queue = Arc::clone(&ctx.strand_queue);

    join_set.spawn(async move {
        let mut use_case = application::usecases::WriteState::new(
            store,
            log_port,
            profile_repo,
            model_registry,
            state_writer,
            rig_dir,
            strand_queue,
        )
        .with_external_rig(external_rig);

        // Write immediately on start so state.json exists right away
        if let Err(e) = use_case.execute() {
            eprintln!("[state-writer] initial write failed: {e}");
        }

        let poll_interval =
            std::env::var("KNOT_STATE_WRITE_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .map(Duration::from_millis)
                .unwrap_or(Duration::from_secs(5));
        let mut interval = tokio::time::interval(poll_interval);

        loop {
            interval.tick().await;
            if let Err(e) = use_case.execute() {
                eprintln!("[state-writer] write failed: {e}");
            }
        }
    });
}

// ── Server Lifecycle ───────────────────────────────────────────────────────

/// Start the Knot service.
///
/// Builds the `AppContext`, runs startup (legacy-layout migration, rig
/// git init, loom discovery, watcher registration), then starts the
/// background pipelines (event, config, state writer) and blocks until
/// Ctrl+C is received.
///
/// Startup completes before any pipeline task is spawned: the
/// migration must precede the first state write (state writer) and the
/// event queue's load of `tie-offs/<rig>/events/` (event pipeline), or
/// those tasks create the runtime root first and the migration skips
/// the conflicting moves. Looms must also be discovered before
/// persisted events referencing them are loaded.
///
/// Graceful shutdown sequence:
/// 1. Awaits Ctrl+C
/// 2. Drains pipeline tasks with timeout safety net
/// 3. Writes `LoomStopped` to each loom's activity log
/// 4. Returns
pub async fn start_knot(mut config: AppConfig) -> std::io::Result<()> {
    // Shim rig (plan 100): resolve the effective rig directory
    // before anything is wired. An unresolvable `external-rig` is a
    // hard startup error — nothing starts, the diagnostic names the
    // path and the declaring config file, and the exit is non-zero.
    config.effective_rig_dir = match resolve_shim_rig_dir(
        &config.rig_dir,
        &config.rig_config,
    ) {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!(
                "[KNOT][CONFIG] ERROR: {e} — declared in 'external-rig' in '{}'",
                config.rig_dir
                    .join(".workspace-agent-config.yaml")
                    .display()
            );
            return Err(std::io::Error::other(e.to_string()));
        }
    };

    let (mut ctx, strand_rx, config_rx) = build_app_context(&config);

    // JoinSet ties the pipeline task lifetimes to the server task.
    let mut join_set = tokio::task::JoinSet::new();

    // Startup first: migrate the legacy layout, ensure the rig git
    // repo, discover looms, register watchers. This must complete
    // before any pipeline task is spawned — on a multi-threaded
    // runtime a spawned task runs immediately: the state writer's
    // first write and the event queue's events-dir creation would
    // create the runtime root before the migration runs, turning
    // legacy `rig/tie-offs/` and `rig/events/` into false conflicts
    // that are never moved.
    let looms = run_startup(&ctx, &config.rig_dir)
        .unwrap_or_else(|e| {
            eprintln!("WARNING: startup discovery failed: {e}");
            Vec::new()
        });

    // Start the config event pipeline: ConfigEventHandler (child of
    // this task). The handle is unused here — the service shutdown
    // drains/aborts the whole JoinSet.
    let _config_task = start_config_pipeline(&ctx, config_rx, &mut join_set);

    // Start the strand event pipeline: creates the queue, loads persisted
    // events, and spawns the debounce engine. Looms are already
    // discovered (run_startup), so persisted events referencing them
    // resolve.
    let debounce_queue = start_event_pipeline(&ctx, strand_rx, &mut join_set);

    // Start the state writer: writes state.json (runtime root) every 5 seconds
    start_state_writer(&ctx, &mut join_set);

    // Spawn the process-strand loop. Persisted events loaded during
    // start_event_pipeline can be processed safely since their target
    // looms are registered.
    spawn_process_strand_loop(&ctx, debounce_queue, &mut join_set);

    // Store loom IDs in context for graceful shutdown logging.
    {
        let loom_ids: Vec<_> = looms.iter().map(|l| l.id.clone()).collect();
        ctx.loom_ids = loom_ids;
    }

    // Preserve references needed after AppContext is consumed.
    let shutdown_log_port: Arc<dyn application::ports::LoomLogPort> =
        Arc::clone(&ctx.loom_log_port);
    let shutdown_emitter = Arc::clone(&ctx.system_emitter);
    let shutdown_loom_ids: Vec<_> = looms.iter().map(|l| l.id.clone()).collect();

    // Wait for Ctrl+C
    let _ = tokio::signal::ctrl_c().await;

    // ── Graceful Cascade Shutdown ─────────────────────────────────────
    //
    // The shutdown sequence is a cooperative cascade, not forced abort:
    //
    // 1. Ctrl+C received — AppContext is still alive but no new events
    //    will be triggered.
    //
    // 2. The event_sender clone held by AppContext will be dropped when
    //    ctx goes out of scope (after this function returns).
    //
    // 3. We abort the JoinSet tasks — they are background workers that
    //    will be reaped on next startup. The notify watcher thread
    //    holds its own Arc references and will be cleaned up by the
    //    OS when the process exits.
    //
    // 4. LoomStopped written to each loom-log.

    // Drain all pipeline tasks with a timeout safety net.
    //
    // The cooperative cascade (channel closure → recv()→None → exit) is
    // the primary shutdown mechanism. But the notify background thread
    // holds an Arc reference to the event senders, which can delay channel
    // closure by tens of milliseconds. If the drain doesn't complete within
    // the timeout, abort remaining tasks as a last resort.
    let drain_timeout = Duration::from_secs(5);
    let drain_result = tokio::time::timeout(drain_timeout, async {
        while let Some(res) = join_set.join_next().await {
            if let Err(e) = res {
                eprintln!("Background task failed: {e}");
            }
        }
    })
    .await;

    if drain_result.is_err() {
        eprintln!(
            "WARNING: pipeline tasks did not drain within {:?}, aborting",
            drain_timeout
        );
        join_set.abort_all();
    }

    // Write LoomStopped to each loom's activity log.
    for loom_id in &shutdown_loom_ids {
        let _ = shutdown_log_port.append(
            domain::events::LoomEvent::LoomStopped {
                loom_id: loom_id.clone(),
                timestamp: application::usecases::format_timestamp(),
            },
        );
        // System event (plan 082) — loom-scoped LoomStopped.
        let _ = shutdown_emitter.emit(
            &application::usecases::EventScope::Loom {
                loom_id: loom_id.clone(),
            },
            "LoomStopped",
            std::collections::HashMap::new(),
            Some(format!("Loom '{}' stopped", loom_id.0)),
        );
    }

    Ok(())
}

// ── Step: single-event stepping ─────────────────────────────────────────────

/// Process exactly one queued event, then exit — the `knot step`
/// lifecycle.
///
/// Full startup, single execution: legacy-layout migration, config
/// seeding, rig git init, loom discovery, watcher registration, the
/// debounce engine, the config pipeline, and the 5-second state writer
/// all run. Differences from the service:
///
/// - the process-strand loop is **not** spawned — exactly one
///   `execute_with_pending` runs.
///
/// Events that occur *during* the step (dispatched agent events,
/// tie-off writes) are captured into the queue (watchers are
/// registered, a bounded in-cycle settle gives the watcher time to
/// deliver them to the debounce buffer, and the buffer is flushed to
/// disk at shutdown) but **not** executed.
///
/// `event_spec` (`--event`) targets a specific queued event: exact
/// event id (`.json` optional), unique id prefix, or strand filename.
/// No match → the queued events are printed and `Err` is returned
/// (exit 1). When omitted, the FIFO head is processed; an empty queue
/// waits up to 5× the debounce window (so a just-touched strand can
/// clear its debounce window) and, still empty, prints "queue empty"
/// and returns `Ok` (exit 0).
///
/// Graceful shutdown uses the same cascade as the service: the
/// context is dropped (this task's channel senders go away), the
/// config handler is aborted (it holds the last `event_source` Arc —
/// dropping it closes the strand channel so the debounce engine
/// flushes remaining in-cycle events to disk and pushes the shutdown
/// sentinel), the `JoinSet` is drained with the 5-second timeout, and
/// `LoomStopped` is written to each loom-log.
pub async fn step_knot(
    mut config: AppConfig,
    event_spec: Option<String>,
) -> std::io::Result<()> {
    // Shim rig (plan 100): same hard-fail resolution as the
    // service — `knot step` runs against the effective rig.
    config.effective_rig_dir = match resolve_shim_rig_dir(
        &config.rig_dir,
        &config.rig_config,
    ) {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!(
                "[KNOT][CONFIG] ERROR: {e} — declared in 'external-rig' in '{}'",
                config.rig_dir
                    .join(".workspace-agent-config.yaml")
                    .display()
            );
            return Err(std::io::Error::other(e.to_string()));
        }
    };

    let (mut ctx, strand_rx, config_rx) = build_app_context(&config);
    let mut join_set = tokio::task::JoinSet::new();

    // Full startup: same discovery + watcher registration as the
    // service (in-cycle writes are captured into the queue).
    let looms = run_startup(&ctx, &config.rig_dir)
        .unwrap_or_else(|e| {
            eprintln!("WARNING: startup discovery failed: {e}");
            Vec::new()
        });

    // Config pipeline — the handle is kept so shutdown can abort this
    // task specifically (it holds the last strand-channel sender).
    let config_task = start_config_pipeline(&ctx, config_rx, &mut join_set);

    // Event pipeline: queue + debounce engine (in-cycle events are
    // flushed to disk at shutdown).
    let debounce_queue = start_event_pipeline(&ctx, strand_rx, &mut join_set);

    // State writer — state.json reflects the post-step queue.
    start_state_writer(&ctx, &mut join_set);

    // No process-strand loop — step executes exactly one event itself.

    // Preserve references needed after AppContext is dropped.
    let shutdown_loom_ids: Vec<_> = looms.iter().map(|l| l.id.clone()).collect();
    {
        ctx.loom_ids = shutdown_loom_ids.clone();
    }
    let shutdown_log_port: Arc<dyn application::ports::LoomLogPort> =
        Arc::clone(&ctx.loom_log_port);

    let use_case = build_process_strand(&ctx, &debounce_queue);

    // Resolve the target event and execute it exactly once.
    if let Err(e) =
        step_execute_one(&ctx, &debounce_queue, &use_case, event_spec).await
    {
        return Err(std::io::Error::other(e));
    }

    // ── Graceful shutdown (same cascade as the service) ─────────────
    //
    // 1. Drop the context — this task's channel senders and
    //    event_source Arc go away.
    // 2. Abort the config handler — it holds the last event_source
    //    Arc; dropping it closes the strand channel, and the debounce
    //    engine flushes remaining in-cycle events to disk + pushes the
    //    shutdown sentinel.
    // 3. Drain the JoinSet with the 5-second timeout safety net (the
    //    state writer runs forever and is aborted by the timeout).
    // 4. LoomStopped to each loom-log.
    drop(ctx);
    config_task.abort();

    let drain_timeout = Duration::from_secs(5);
    let drain_result = tokio::time::timeout(drain_timeout, async {
        while let Some(res) = join_set.join_next().await {
            if let Err(e) = res {
                if e.is_cancelled() {
                    continue;
                }
                eprintln!("Background task failed: {e}");
            }
        }
    })
    .await;

    if drain_result.is_err() {
        eprintln!(
            "WARNING: pipeline tasks did not drain within {:?}, aborting",
            drain_timeout
        );
        join_set.abort_all();
    }

    for loom_id in &shutdown_loom_ids {
        let _ = shutdown_log_port.append(
            domain::events::LoomEvent::LoomStopped {
                loom_id: loom_id.clone(),
                timestamp: application::usecases::format_timestamp(),
            },
        );
    }

    Ok(())
}

/// Resolve the step's target event and execute it exactly once.
///
/// `Ok(())` means an event was processed **or** the queue was empty
/// (both are exit 0). `Err(String)` is a user-facing error message
/// (exit 1): unknown/ambiguous event, or processing failure.
async fn step_execute_one(
    ctx: &AppContext,
    queue: &Arc<DiskBackedEventQueue>,
    use_case: &Arc<application::usecases::ProcessStrand>,
    event_spec: Option<String>,
) -> Result<(), String> {
    let pending = match event_spec {
        Some(spec) => match resolve_step_event(queue, &spec) {
            Ok(Some(ev)) => ev,
            Ok(None) => {
                print_queued_events(queue);
                return Err(format!("no queued event matches '{spec}'"));
            }
            Err(e) => return Err(e),
        },
        None => match step_head_event(queue).await {
            Some(ev) => ev,
            None => {
                println!("queue empty");
                return Ok(());
            }
        },
    };

    println!(
        "[step] processing event {} (loom={}, knot={}): {}",
        pending.id.0, pending.loom_id, pending.knot_id, pending.strand_path
    );

    // Run on a blocking thread so the tokio task yields (same reason
    // as the service loop — graceful shutdown stays possible).
    let use_case = Arc::clone(use_case);
    let pending_for_run = pending.clone();
    let result = tokio::task::spawn_blocking(move || {
        use_case.execute_with_pending(&pending_for_run)
    })
    .await
    .map_err(|e| format!("processing task failed: {e}"))?;

    // In-cycle settle (see below) — the watcher delivers in-cycle file
    // events to the debounce engine with a delay; this bounded wait
    // gives them time to reach the debounce buffer before the shutdown
    // cascade closes the strand channel (the buffer is then flushed to
    // the queue at channel close).
    step_settle().await;

    match result {
        Ok(()) => {
            println!("[step] event {} processed", pending.id.0);
            Ok(())
        }
        Err(e) => {
            eprintln!("[step] event {} failed: {e}", pending.id.0);
            Err(format!("processing failed for event {}: {e}", pending.id.0))
        }
    }
}

/// Match `spec` against the queued events:
///
/// 1. **Exact id** (`.json` optional) — always wins.
/// 2. **Unique id prefix** — exactly one id must start with it.
/// 3. **Strand filename** — the file name of `strand_path`.
///
/// Returns `Ok(None)` when nothing matches (the caller prints the
/// queue and fails), `Err` when a match is ambiguous.
fn resolve_step_event(
    queue: &Arc<DiskBackedEventQueue>,
    spec: &str,
) -> Result<Option<domain::pending_event::PendingEvent>, String> {
    let snapshot = queue.snapshot();
    let trimmed = spec.trim_end_matches(".json");

    // 1. Exact id (`.json` optional).
    if let Some(ev) = snapshot
        .iter()
        .find(|e| e.id.0 == spec || e.id.0 == trimmed)
    {
        return Ok(Some(ev.clone()));
    }

    // 2. Unique id prefix.
    let prefix_matches: Vec<_> = snapshot
        .iter()
        .filter(|e| e.id.0.starts_with(trimmed))
        .collect();
    match prefix_matches.len() {
        1 => return Ok(Some(prefix_matches[0].clone())),
        n if n > 1 => {
            print_queued_events(queue);
            return Err(format!(
                "'{}' matches {} queued event ids (ambiguous)",
                spec, n
            ));
        }
        _ => {}
    }

    // 3. Strand filename.
    let file_matches: Vec<_> = snapshot
        .iter()
        .filter(|e| {
            std::path::Path::new(&e.strand_path)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == spec)
        })
        .collect();
    match file_matches.len() {
        1 => Ok(Some(file_matches[0].clone())),
        0 => Ok(None),
        n => {
            print_queued_events(queue);
            Err(format!(
                "'{}' matches {} queued events (ambiguous)",
                spec, n
            ))
        }
    }
}

/// Print the queued events (one per line: id, kind, loom, strand).
///
/// Goes to **stderr** — this is user-facing output on the error path
/// (unknown or ambiguous `--event`), not a success message.
fn print_queued_events(queue: &Arc<DiskBackedEventQueue>) {
    let snapshot = queue.snapshot();
    if snapshot.is_empty() {
        eprintln!("queue is empty");
        return;
    }
    eprintln!("queued events:");
    for ev in &snapshot {
        eprintln!(
            "  {}  {}  {}  {}",
            ev.id.0, ev.kind, ev.loom_id, ev.strand_path
        );
    }
}

/// Bounded in-cycle settle after the step's single execution.
///
/// In-cycle file writes — a dispatched consumer event, the agent
/// modifying its own strand — reach the debounce engine only after the
/// watcher's poll interval (50 ms) plus delivery. Without this wait,
/// the shutdown cascade closes the strand channel before the event is
/// delivered and the event is lost. The settle is 5× the debounce
/// window (the same internal constant as the empty-queue wait),
/// floored at 250 ms — on fast test timings the watcher's poll
/// interval, not the debounce window, dominates.
async fn step_settle() {
    let debounce_window = std::env::var("KNOT_TEST_DEBOUNCE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(application::debounce::DEFAULT_DEBOUNCE_WINDOW);
    let settle = (debounce_window * 5).max(Duration::from_millis(250));
    tokio::time::sleep(settle).await;
}

/// Return the FIFO head, waiting up to 5× the debounce window so a
/// just-touched strand can clear its debounce window before step
/// declares the queue empty. `None` when still empty after the wait.
///
/// The wait is an internal constant (5× the debounce window —
/// production 100 ms → 500 ms). Tests shorten the debounce window via
/// `KNOT_TEST_DEBOUNCE_MS`.
async fn step_head_event(
    queue: &Arc<DiskBackedEventQueue>,
) -> Option<domain::pending_event::PendingEvent> {
    if let Some(ev) = queue.front() {
        return Some(ev);
    }

    let debounce_window = std::env::var("KNOT_TEST_DEBOUNCE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(application::debounce::DEFAULT_DEBOUNCE_WINDOW);
    let deadline = std::time::Instant::now() + debounce_window * 5;

    loop {
        // Arm the wait before the check: a push that lands between
        // iterations is caught by the next `front()` scan, and a push
        // after the arm is captured by the armed permit — no gap. A
        // front hit or a timeout drops the armed future; the next
        // iteration re-arms before its check.
        let wait = queue.notified();
        if let Some(ev) = queue.front() {
            return Some(ev); // armed future dropped — harmless
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let _ = tokio::time::timeout(remaining, wait).await;
    }
}

// ── Abandoned runs at restart (plan 089 D9) ────────────────────────────────

/// Plan 089 (D9): one [`LoomEvent::RunAbandoned`] per restored queue entry.
///
/// A queued event is deleted only once its knot finishes, so anything
/// `load_persisted` brings back belongs to a run that stopped mid-strand —
/// Knot stopped, a crash, an OOM kill. The event is *not* a pause: Knot never
/// re-enters a dead agent session, so the strand is processed from scratch on
/// a new session and the earlier work is repeated, not resumed. Reporting it
/// at restart is what makes the (19:08 → 22:16) gaps in a service log
/// readable: the `RunAbandoned` names the gap, the `KnotProcessing` after it
/// is a re-run.
///
/// `session_id` is always `None` here — the id lived in the process that
/// died. The signature returns events rather than logging them so the shape
/// is testable; callers log.
fn abandoned_runs(queue: &dyn StrandEventQueue) -> Vec<domain::events::LoomEvent> {
    queue
        .snapshot()
        .into_iter()
        .map(|event| domain::events::LoomEvent::RunAbandoned {
            loom_id: domain::entities::LoomId(event.loom_id),
            knot_id: domain::entities::KnotId(event.knot_id),
            strand_path: domain::entities::StrandPath(std::path::PathBuf::from(
                event.strand_path,
            )),
            session_id: None,
            timestamp: crate::adapters::logging::format_timestamp(),
        })
        .collect()
}

#[cfg(test)]
mod abandoned_run_tests {
    use super::*;
    use crate::domain::events::LoomEvent;
    use crate::domain::pending_event::{PendingEvent, PendingEventId};

    fn pending(loom: &str, knot: &str, path: &str) -> PendingEvent {
        PendingEvent {
            id: PendingEventId(format!("1700000000000-{knot}")),
            kind: "Created".to_string(),
            loom_id: loom.to_string(),
            knot_id: knot.to_string(),
            strand_path: format!("/rig/looms/{loom}-loom/strands/{path}"),
            queued_at: "2026-09-11T19:08:00+08:00".to_string(),
            delivery: None,
        }
    }

    /// Plan 089 (D9): the restored entries of a restarted service are
    /// reported as abandoned runs — one event each, naming the loom, the
    /// knot and the strand, with no session id (it died with the process).
    #[test]
    fn restored_queue_entries_are_reported_as_abandoned_runs() {
        let dir = tempfile::tempdir().unwrap();
        let events_dir = dir.path().join("events");

        // First service: two runs queued and never finished.
        {
            let queue = DiskBackedEventQueue::new(events_dir.clone());
            queue.push(pending("review", "review", "prd.md"));
            queue.push(pending("build", "build", "spec.md"));
        }

        // Restart: load, then report.
        let queue = DiskBackedEventQueue::new(events_dir);
        assert_eq!(queue.load_persisted(), 2);
        let events = abandoned_runs(&queue);

        assert_eq!(events.len(), 2, "{events:?}");
        for event in &events {
            match event {
                LoomEvent::RunAbandoned {
                    loom_id,
                    knot_id,
                    strand_path,
                    session_id,
                    ..
                } => {
                    assert_eq!(loom_id.0, knot_id.0, "fixture pairs them");
                    assert!(
                        strand_path.0.display().to_string().ends_with(".md"),
                        "{strand_path:?}"
                    );
                    assert_eq!(session_id, &None, "the id died with the run");
                }
                other => panic!("Expected RunAbandoned, got {other:?}"),
            }
        }
        // The service-log line is the operator's only copy of this.
        let line = crate::adapters::service_log::render_loom_event_line(&events[0]);
        assert!(
            line.starts_with("RunAbandoned loom="),
            "unexpected line: {line}"
        );
        assert!(!line.contains("session="), "omitted when unknown: {line}");
    }

    /// An empty queue (the normal restart) reports nothing.
    #[test]
    fn empty_queue_reports_no_abandoned_runs() {
        let dir = tempfile::tempdir().unwrap();
        let queue = DiskBackedEventQueue::new(dir.path().join("events"));
        assert_eq!(queue.load_persisted(), 0);
        assert!(abandoned_runs(&queue).is_empty());
    }
}

#[cfg(test)]
mod wake_path_tests {
    use super::*;
    use crate::adapters::outbound::event_store::FileSystemEventStore;
    use crate::domain::pending_event::{PendingEvent, PendingEventId};

    fn pending(knot: &str) -> PendingEvent {
        PendingEvent {
            id: PendingEventId(format!("1700000000000-{knot}")),
            kind: "Created".to_string(),
            loom_id: "review".to_string(),
            knot_id: knot.to_string(),
            strand_path: format!("/rig/looms/review-loom/strands/{knot}.md"),
            queued_at: "2026-11-30T15:09:41+11:00".to_string(),
            delivery: None,
        }
    }

    /// ISSUE-004 regression: an event file written to the events dir
    /// by *another process* (the documented manual dispatch) calls no
    /// `push` and therefore fires no `Notify` wake. The bounded idle
    /// wait must re-scan the disk on the fallback timer and surface
    /// the event — without a restart. (Fails on the pre-fix bare
    /// `wait.await`: the loop blocks forever on `notified()`.)
    #[tokio::test]
    async fn next_event_wakes_for_out_of_process_disk_write() {
        let dir = tempfile::tempdir().unwrap();
        let events_dir = dir.path().join("events");
        let queue = Arc::new(DiskBackedEventQueue::new(events_dir.clone()));

        // The consumer loop, blocked in the idle wait.
        let q = Arc::clone(&queue);
        let handle = tokio::spawn(async move {
            next_event(&q, Duration::from_millis(100)).await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Write an event file straight to disk through the store —
        // bypassing the queue's push API, so no notify fires.
        let store = FileSystemEventStore::new(events_dir);
        store.write_event(&pending("manual")).unwrap();

        let item = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect(
                "idle loop must wake for an out-of-process events-dir \
                 write (disk-poll fallback)",
            )
            .expect("consumer task joined")
            .expect("the written event is surfaced");
        assert_eq!(item.knot_id, "manual");
    }

    /// The fast path is unchanged: an in-process `push` still wakes
    /// the blocked wait immediately, far inside the fallback window.
    #[tokio::test]
    async fn next_event_wakes_immediately_on_in_process_push() {
        let dir = tempfile::tempdir().unwrap();
        let queue = Arc::new(DiskBackedEventQueue::new(dir.path().join("events")));

        let q = Arc::clone(&queue);
        let handle = tokio::spawn(async move {
            next_event(&q, Duration::from_secs(30)).await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        queue.push(pending("organic"));

        let item = tokio::time::timeout(Duration::from_millis(500), handle)
            .await
            .expect("in-process push must wake the Notify immediately")
            .expect("consumer task joined")
            .expect("the pushed event is surfaced");
        assert_eq!(item.knot_id, "organic");
    }

    /// Burst-semantics pin (plan 108 Phase 1): the burst branch caps
    /// `next_event` with the outer `poll_window` (500 ms) timeout, so
    /// burst-end `QueueIdle` detection still resolves **first** —
    /// the longer idle-wake fallback can never pre-empt it. On an
    /// empty queue the outer timeout fires (the loop's burst-end
    /// path), well inside the fallback window.
    #[tokio::test]
    async fn burst_poll_window_resolves_before_wake_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let queue = Arc::new(DiskBackedEventQueue::new(dir.path().join("events")));

        let poll_window = Duration::from_millis(500); // the loop's burst window
        let q = Arc::clone(&queue);
        let started = std::time::Instant::now();
        let outcome =
            tokio::time::timeout(poll_window, next_event(&q, IDLE_WAKE_POLL)).await;

        assert!(
            outcome.is_err(),
            "empty queue: the outer poll_window must elapse (burst-end path), \
             got a wake after {:?}",
            started.elapsed()
        );
        assert!(
            started.elapsed() < IDLE_WAKE_POLL,
            "burst-end detection must resolve inside the idle-wake fallback \
             window, took {:?}",
            started.elapsed()
        );
    }
}

#[cfg(test)]
mod composition_tests {
    use super::*;
    use crate::application::ports::AgentRunner;
    use std::fs;
    use tempfile::TempDir;

    /// With `agent_adapter: pi-json`, composition wires `PiJsonAgentRunner`.
    #[test]
    fn test_composition_uses_json_runner() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        fs::create_dir_all(&rig_dir).unwrap();

        // Write rig config selecting pi-json adapter
        let config_path = rig_dir.join(".workspace-agent-config.yaml");
        fs::write(&config_path, "agent-adapter: pi-json\n").unwrap();

        let config = AppConfig::with_rig_dir(rig_dir.clone());
        let (ctx, _strand_rx, _config_rx) = build_app_context(&config);

        assert_eq!(
            ctx.agent_runner.runner_type(),
            "pi-json",
            "expected PiJsonAgentRunner for agent_adapter: pi-json",
        );
    }

    /// With no config file, composition defaults to `PiJsonAgentRunner`
    /// (default flip, plan 081).
    #[test]
    fn test_composition_defaults_to_json_runner() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        fs::create_dir_all(&rig_dir).unwrap();

        // No config file — defaults to pi-json
        let config = AppConfig::with_rig_dir(rig_dir.clone());
        let (ctx, _strand_rx, _config_rx) = build_app_context(&config);

        assert_eq!(
            ctx.agent_runner.runner_type(),
            "pi-json",
            "expected PiJsonAgentRunner for default adapter",
        );
    }

    /// Explicit `agent_adapter: pi-stdio` also wires `PiStdioAgentRunner`.
    #[test]
    fn test_composition_uses_stdio_runner_explicit() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        fs::create_dir_all(&rig_dir).unwrap();

        let config_path = rig_dir.join(".workspace-agent-config.yaml");
        fs::write(&config_path, "agent-adapter: pi-stdio\n").unwrap();

        let config = AppConfig::with_rig_dir(rig_dir.clone());
        let (ctx, _strand_rx, _config_rx) = build_app_context(&config);

        assert_eq!(
            ctx.agent_runner.runner_type(),
            "pi-stdio",
            "expected PiStdioAgentRunner for agent_adapter: pi-stdio",
        );
    }

    /// Plan 081: the rig config's inactivity window flows through the
    /// composition root into the adapter — a silent mock CLI is killed
    /// by the inactivity watchdog (not by the 30s per-context budget
    /// below), and the composed runner reports `AgentInactivity` with
    /// the configured window. Exercises the non-`cli_path` branch (the
    /// runner resolves the mock via `KNOT_TEST_CLI_PATH` at
    /// construction).
    #[test]
    fn test_composition_wires_inactivity_timeout() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        fs::create_dir_all(&rig_dir).unwrap();

        // Mock CLI: emit one session line, then stay silent.
        let cli = dir.path().join("mock-pi.sh");
        fs::write(
            &cli,
            "#!/usr/bin/env bash\necho '{\"type\":\"session\",\"id\":\"sess-wire\"}'\nsleep 300\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();

        // Rig config: 1s inactivity window — far below the 30s
        // per-context budget, so only the watchdog can account for the
        // kill (the total timeout is preserved but never reached).
        let config_path = rig_dir.join(".workspace-agent-config.yaml");
        fs::write(
            &config_path,
            "agent-adapter: pi-json\ninactivity-timeout-seconds: 1\n",
        )
        .unwrap();

        unsafe {
            std::env::set_var(
                "KNOT_TEST_CLI_PATH",
                cli.to_string_lossy().to_string(),
            );
        }
        let config = AppConfig::with_rig_dir(rig_dir);
        let (ctx, _strand_rx, _config_rx) = build_app_context(&config);
        unsafe { std::env::remove_var("KNOT_TEST_CLI_PATH"); }

        let exec_ctx = application::ports::ExecutionContext {
            agent_config: crate::domain::value_objects::AgentConfig {
                goal: "test".to_string(),
                provider: "openai".to_string(),
                model: "gpt-4o".to_string(),
                tools: vec![],
                extra_args: vec![],
                thinking_level: None,
                ctx_wrap_up_limit: None,
            },
            prompt: "do nothing".to_string(),
            system_prompt: String::new(),
            profile_prompt: String::new(),
            strand_path: domain::entities::StrandPath(PathBuf::from("strand.md")),
            event_type: "Created".to_string(),
            knot_name: Some("k1".to_string()),
            timeout: Some(Duration::from_secs(30)),
        };

        let result = ctx.agent_runner.execute(exec_ctx);
        match result {
            Err(application::ports::PortError::AgentInactivity {
                window_secs,
                ..
            }) => assert_eq!(
                window_secs, 1,
                "composed runner should carry the rig config's inactivity window"
            ),
            other => panic!(
                "expected AgentInactivity from the composed runner, got: {other:?}"
            ),
        }
    }

    /// `run_startup()` creates `.workspace-agent-config.yaml` if missing.
    #[test]
    fn test_startup_creates_config_file() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");

        // Rig dir does not exist yet — run_startup creates it
        assert!(!rig_dir.exists());

        let config = AppConfig::with_rig_dir(rig_dir.clone());
        let (ctx, _strand_rx, _config_rx) = build_app_context(&config);
        let _looms = run_startup(&ctx, rig_dir.to_path_buf().as_ref()).unwrap();

        // Rig directory created
        assert!(rig_dir.is_dir());

        // Config file created with default adapter
        let config_path = rig_dir.join(".workspace-agent-config.yaml");
        assert!(config_path.exists(), "config file should be created");
        let content = fs::read_to_string(&config_path).unwrap();
        assert!(
            content.contains("agent-adapter: pi-json"),
            "config should default to pi-json"
        );
        assert!(
            content.contains("pi-stdio"),
            "config should document pi-stdio as available adapter"
        );
    }

    /// `run_startup()` does NOT overwrite existing config file.
    #[test]
    fn test_startup_preserves_existing_config() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        fs::create_dir_all(&rig_dir).unwrap();

        // Pre-existing config selecting pi-json
        let config_path = rig_dir.join(".workspace-agent-config.yaml");
        fs::write(&config_path, "agent-adapter: pi-json\n").unwrap();

        let config = AppConfig::with_rig_dir(rig_dir.clone());
        let (ctx, _strand_rx, _config_rx) = build_app_context(&config);
        let _looms = run_startup(&ctx, rig_dir.to_path_buf().as_ref()).unwrap();

        // Config file should still be pi-json, not overwritten
        let content = fs::read_to_string(&config_path).unwrap();
        assert!(
            content.contains("agent-adapter: pi-json"),
            "existing config should be preserved"
        );
    }

    /// `run_startup()` initialises the rig git repository — verifies the
    /// `GitVersioningPort::ensure_rig_repo` wiring (idempotent, non-fatal,
    /// and no `.gitignore` written into the source-only rig dir).
    #[test]
    fn test_startup_ensures_rig_git_repository() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");

        let config = AppConfig::with_rig_dir(rig_dir.clone());
        let (ctx, _strand_rx, _config_rx) = build_app_context(&config);
        let _looms = run_startup(&ctx, rig_dir.to_path_buf().as_ref()).unwrap();

        assert!(
            rig_dir.join(".git").exists(),
            "run_startup should git init the rig dir"
        );
        assert!(
            !rig_dir.join(".gitignore").exists(),
            "no .gitignore should be written into the rig dir"
        );

        // Idempotent — a second startup does not fail or re-write.
        let _looms = run_startup(&ctx, rig_dir.to_path_buf().as_ref()).unwrap();
        assert!(rig_dir.join(".git").exists());
    }

    // ── Legacy layout migration ─────────────────────────────────────────

    /// Helper: create a rig in the legacy layout — reusable source plus
    /// runtime artifacts inside the rig directory.
    fn setup_legacy_rig(base: &std::path::Path, rig_name: &str) -> PathBuf {
        let rig_dir = base.join(rig_name);
        // Rig source (stays in place)
        let loom_src = rig_dir.join("review-loom");
        fs::create_dir_all(&loom_src).unwrap();
        fs::write(loom_src.join("k.md"), "knot source").unwrap();
        let profiles = rig_dir.join("profiles");
        fs::create_dir_all(&profiles).unwrap();
        fs::write(profiles.join("fast.md"), "profile").unwrap();

        // Legacy runtime artifacts (must move to the runtime root)
        let tieoffs = rig_dir.join("tie-offs");
        fs::create_dir_all(tieoffs.join("review-loom")).unwrap();
        fs::create_dir_all(tieoffs.join("other-loom").join("Ev1")).unwrap();
        fs::write(
            tieoffs.join("review-loom").join("tie-off-k.md"),
            "tie-off",
        )
        .unwrap();
        fs::write(
            tieoffs.join("review-loom").join(".loom-log"),
            "log-line\n",
        )
        .unwrap();
        fs::write(
            tieoffs.join("other-loom").join("Ev1").join("event-1.md"),
            "event",
        )
        .unwrap();
        fs::write(rig_dir.join("state.json"), "{}\n").unwrap();
        fs::write(rig_dir.join(".rig-log"), "rig-log\n").unwrap();
        fs::create_dir_all(rig_dir.join("events")).unwrap();
        fs::write(rig_dir.join("events").join("e1.json"), "{}\n").unwrap();
        rig_dir
    }

    /// The full legacy layout moves to the runtime root: the tie-offs
    /// subtree (loom-logs, dispatch dirs included) becomes the runtime
    /// root's `{loom-id}/` tree, and state.json / .rig-log / events/
    /// move beside it. The rig is left source-only.
    #[test]
    fn test_migrate_moves_full_legacy_layout() {
        let dir = TempDir::new().unwrap();
        let rig_dir = setup_legacy_rig(dir.path(), "rig");
        let runtime_root = dir.path().join("tie-offs").join("rig");

        migrate_legacy_rig_layout(&rig_dir);

        // Tie-off subtree preserved at the runtime root
        assert_eq!(
            fs::read_to_string(
                runtime_root.join("review-loom").join("tie-off-k.md")
            )
            .unwrap(),
            "tie-off"
        );
        assert_eq!(
            fs::read_to_string(
                runtime_root.join("review-loom").join(".loom-log")
            )
            .unwrap(),
            "log-line\n"
        );
        assert_eq!(
            fs::read_to_string(
                runtime_root
                    .join("other-loom")
                    .join("Ev1")
                    .join("event-1.md")
            )
            .unwrap(),
            "event"
        );
        // Runtime files at the runtime root
        assert_eq!(
            fs::read_to_string(runtime_root.join("state.json")).unwrap(),
            "{}\n"
        );
        assert_eq!(
            fs::read_to_string(runtime_root.join(".rig-log")).unwrap(),
            "rig-log\n"
        );
        assert_eq!(
            fs::read_to_string(runtime_root.join("events").join("e1.json"))
                .unwrap(),
            "{}\n"
        );
        // Legacy sources gone
        assert!(!rig_dir.join("tie-offs").exists());
        assert!(!rig_dir.join("state.json").exists());
        assert!(!rig_dir.join(".rig-log").exists());
        assert!(!rig_dir.join("events").exists());
        // Rig source intact
        assert_eq!(
            fs::read_to_string(rig_dir.join("review-loom").join("k.md"))
                .unwrap(),
            "knot source"
        );
        assert_eq!(
            fs::read_to_string(rig_dir.join("profiles").join("fast.md"))
                .unwrap(),
            "profile"
        );
    }

    /// A second migration is a no-op — content is unchanged and nothing
    /// is re-moved or clobbered.
    #[test]
    fn test_migrate_is_idempotent() {
        let dir = TempDir::new().unwrap();
        let rig_dir = setup_legacy_rig(dir.path(), "rig");
        let runtime_root = dir.path().join("tie-offs").join("rig");

        migrate_legacy_rig_layout(&rig_dir);
        migrate_legacy_rig_layout(&rig_dir);

        assert_eq!(
            fs::read_to_string(runtime_root.join("state.json")).unwrap(),
            "{}\n"
        );
        assert_eq!(
            fs::read_to_string(
                runtime_root.join("review-loom").join("tie-off-k.md")
            )
            .unwrap(),
            "tie-off"
        );
        assert!(!rig_dir.join("tie-offs").exists());
        assert!(!rig_dir.join("state.json").exists());
    }

    /// Destination-exists conflict: the destination is kept and the
    /// legacy source stays in place for manual resolution (no data
    /// loss). Non-conflicting items still move.
    #[test]
    fn test_migrate_keeps_destination_on_conflict() {
        let dir = TempDir::new().unwrap();
        let rig_dir = setup_legacy_rig(dir.path(), "rig");
        // The runtime root already exists with its own state.json (the
        // rig already ran on the new layout).
        let runtime_root = dir.path().join("tie-offs").join("rig");
        fs::create_dir_all(&runtime_root).unwrap();
        fs::write(runtime_root.join("state.json"), "new\n").unwrap();

        migrate_legacy_rig_layout(&rig_dir);

        // Destination kept
        assert_eq!(
            fs::read_to_string(runtime_root.join("state.json")).unwrap(),
            "new\n"
        );
        // Legacy source kept for manual resolution — no data loss
        assert!(
            rig_dir.join("state.json").exists(),
            "conflicting legacy source must not be deleted"
        );
        assert!(
            rig_dir.join("tie-offs").exists(),
            "conflicting legacy tie-offs dir must not be deleted"
        );
        // Non-conflicting items still move
        assert_eq!(
            fs::read_to_string(runtime_root.join(".rig-log")).unwrap(),
            "rig-log\n"
        );
        assert!(!rig_dir.join(".rig-log").exists());
        assert!(
            runtime_root.join("events").join("e1.json").exists()
        );
        assert!(!rig_dir.join("events").exists());
    }

    /// A rig already on the new layout is a no-op — no empty runtime
    /// root is created.
    #[test]
    fn test_migrate_noop_when_new_layout() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        fs::create_dir_all(rig_dir.join("review-loom")).unwrap();
        fs::write(rig_dir.join("review-loom").join("k.md"), "knot")
            .unwrap();

        migrate_legacy_rig_layout(&rig_dir);

        assert!(
            !dir.path().join("tie-offs").exists(),
            "no runtime root should be created for a fresh rig"
        );
        assert_eq!(
            fs::read_to_string(rig_dir.join("review-loom").join("k.md"))
                .unwrap(),
            "knot"
        );
    }

    /// A named rig migrates to its own namespaced runtime root
    /// (`tie-offs/dev-rig/`).
    #[test]
    fn test_migrate_named_rig() {
        let dir = TempDir::new().unwrap();
        let rig_dir = setup_legacy_rig(dir.path(), "dev-rig");
        let runtime_root = dir.path().join("tie-offs").join("dev-rig");

        migrate_legacy_rig_layout(&rig_dir);

        assert_eq!(
            fs::read_to_string(runtime_root.join("state.json")).unwrap(),
            "{}\n"
        );
        assert!(
            runtime_root
                .join("review-loom")
                .join("tie-off-k.md")
                .exists()
        );
        assert!(!rig_dir.join("tie-offs").exists());
    }

    /// A partial legacy layout (only some runtime artifacts present)
    /// moves exactly what exists.
    #[test]
    fn test_migrate_partial_legacy() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        fs::create_dir_all(rig_dir.join("events")).unwrap();
        fs::write(rig_dir.join("events").join("e1.json"), "{}\n").unwrap();

        migrate_legacy_rig_layout(&rig_dir);

        assert_eq!(
            fs::read_to_string(
                dir.path()
                    .join("tie-offs")
                    .join("rig")
                    .join("events")
                    .join("e1.json")
            )
            .unwrap(),
            "{}\n"
        );
        assert!(!rig_dir.join("events").exists());
    }

    /// Plan 083: startup no longer clears (or creates) the log files.
    /// Prior-run `.loom-log` / `.rig-log` content is untouched and
    /// inert — nothing is appended to it in the current run — the only
    /// persistent observability artifact is `state.json`. Durable
    /// artifacts (tie-offs, dispatch files) survive byte-identical and
    /// knot-state derivation still works (now from in-memory events).
    #[test]
    fn test_startup_does_not_touch_log_files() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        // Valid loom with one knot so discovery registers it
        let loom_src = rig_dir.join("review-loom");
        fs::create_dir_all(&loom_src).unwrap();
        fs::write(
            loom_src.join("k.md"),
            "---\nname: k\nagent-profile-ref: fast\nstrand-dir: \"../external-source\"\n---\n\nDo the thing.\n",
        )
        .unwrap();

        // Pre-populate the runtime root (current layout — no migration)
        // with prior-run residue: the files must survive byte-identical
        // and stay inert (nothing appended).
        let runtime_root = dir.path().join("tie-offs").join("rig");
        let review_rt = runtime_root.join("review-loom");
        fs::create_dir_all(review_rt.join("KnotCompleted")).unwrap();
        let prior_rig_log = concat!(
            "{\"QueueIdle\":{\"timestamp\":\"2026-08-01T10:00:00Z\"}}\n",
            "corrupt prior-run line\n",
        );
        fs::write(runtime_root.join(".rig-log"), prior_rig_log).unwrap();
        let prior_loom_log =
            "{\"LoomStopped\":{\"loom_id\":\"review-loom\",\"timestamp\":\"2026-08-01T10:30:00Z\"}}\n";
        fs::write(review_rt.join(".loom-log"), prior_loom_log)
            .unwrap();
        // Durable files that must survive byte-identical
        let tie_off = review_rt.join("tie-off-k.md");
        fs::write(&tie_off, "durable tie-off\n").unwrap();
        let dispatch_file = review_rt.join("KnotCompleted").join("event-1.md");
        fs::write(&dispatch_file, "pending dispatch\n").unwrap();
        // Orphaned loom dir — no `old-loom` in the rig directory
        let orphan = runtime_root.join("old-loom");
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join(".loom-log"), "orphan prior-run line\n")
            .unwrap();

        let config = AppConfig::with_rig_dir(rig_dir.clone());
        let (ctx, _strand_rx, _config_rx) = build_app_context(&config);
        let looms = run_startup(&ctx, rig_dir.to_path_buf().as_ref()).unwrap();
        assert_eq!(looms.len(), 1, "the loom should be discovered");

        // Prior-run log files survive byte-identical and inert — no
        // current-run events appended to them.
        assert_eq!(
            fs::read_to_string(runtime_root.join(".rig-log")).unwrap(),
            prior_rig_log,
            "prior-run rig-log must be untouched by startup"
        );
        assert_eq!(
            fs::read_to_string(review_rt.join(".loom-log")).unwrap(),
            prior_loom_log,
            "prior-run loom-log must be untouched by startup"
        );
        assert_eq!(
            fs::read_to_string(orphan.join(".loom-log")).unwrap(),
            "orphan prior-run line\n",
            "orphaned loom-log must be untouched"
        );

        // Only log files aside — durable artifacts byte-identical
        assert_eq!(
            fs::read_to_string(&tie_off).unwrap(),
            "durable tie-off\n"
        );
        assert_eq!(
            fs::read_to_string(&dispatch_file).unwrap(),
            "pending dispatch\n"
        );

        // State derivation is not regressed: a state write derives the
        // knot as idle with last_event_at set from the fresh
        // in-memory KnotRegistered.
        let mut use_case = application::usecases::WriteState::new(
            ctx.store.clone(),
            std::sync::Arc::clone(&ctx.loom_log_port),
            std::sync::Arc::clone(&ctx.profile_repo),
            std::sync::Arc::clone(&ctx.model_registry),
            std::sync::Arc::clone(&ctx.state_writer),
            rig_dir.clone(),
            std::sync::Arc::clone(&ctx.strand_queue),
        );
        use_case.execute().unwrap();
        let state: crate::domain::entities::RigState = serde_json::from_str(
            &fs::read_to_string(runtime_root.join("state.json")).unwrap(),
        )
        .unwrap();
        let state_loom = state
            .looms
            .iter()
            .find(|l| l.id == "review-loom")
            .expect("review-loom in state");
        assert_eq!(state_loom.knots.len(), 1);
        let knot = &state_loom.knots[0];
        assert_eq!(knot.id, "k");
        assert_eq!(knot.status, "idle");
        assert!(
            knot.last_event_at.is_some(),
            "last_event_at must be set from the fresh KnotRegistered"
        );
    }

    /// `run_startup()` still migrates the legacy layout (runtime
    /// artifacts out of the rig dir), but the moved log files are now
    /// inert: the moved loom-log keeps its legacy content (no clear,
    /// no appends — current-run activity is in memory) and no new
    /// `.rig-log` is created. The rig is left source-only and
    /// `state.json` still lands at the runtime root.
    #[test]
    fn test_startup_migrates_legacy_layout() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        // Valid loom so discovery registers it (knot frontmatter is
        // parsed by the repository scan).
        let loom_src = rig_dir.join("review-loom");
        fs::create_dir_all(&loom_src).unwrap();
        fs::write(
            loom_src.join("k.md"),
            "---\nname: k\nagent-profile-ref: fast\nstrand-dir: \"../external-source\"\n---\n\nDo the thing.\n",
        )
        .unwrap();
        // Legacy runtime artifacts
        let tieoffs = rig_dir.join("tie-offs");
        fs::create_dir_all(tieoffs.join("review-loom")).unwrap();
        fs::write(
            tieoffs.join("review-loom").join(".loom-log"),
            "legacy-line\n",
        )
        .unwrap();
        fs::write(rig_dir.join("state.json"), "{}\n").unwrap();

        let config = AppConfig::with_rig_dir(rig_dir.clone());
        let (ctx, _strand_rx, _config_rx) = build_app_context(&config);
        let looms = run_startup(&ctx, rig_dir.to_path_buf().as_ref()).unwrap();

        // Loom discovered
        assert_eq!(looms.len(), 1, "the loom should be discovered");

        // Legacy artifacts moved to the runtime root
        let runtime_root = dir.path().join("tie-offs").join("rig");
        assert!(runtime_root.join("state.json").exists());
        assert!(!rig_dir.join("state.json").exists());
        assert!(!rig_dir.join("tie-offs").exists(), "rig left source-only");

        // The moved loom-log is inert: its legacy content survives and
        // no current-run events are appended to it (activity is
        // in-memory + the service log now). No .rig-log is created.
        let moved_loom_log = runtime_root.join("review-loom").join(".loom-log");
        assert_eq!(
            fs::read_to_string(&moved_loom_log).unwrap(),
            "legacy-line\n",
            "moved legacy loom-log must be untouched (inert)"
        );
        assert!(
            !runtime_root.join(".rig-log").exists(),
            "no rig-log file is created anymore"
        );

        // The state writer (change-driven, plan 083) writes a real
        // state snapshot at the runtime root — replacing the moved
        // legacy `{}` on the first write. Run one write here the way
        // the background state-writer task would.
        let mut write_state = application::usecases::WriteState::new(
            ctx.store.clone(),
            std::sync::Arc::clone(&ctx.loom_log_port),
            std::sync::Arc::clone(&ctx.profile_repo),
            std::sync::Arc::clone(&ctx.model_registry),
            std::sync::Arc::clone(&ctx.state_writer),
            rig_dir.clone(),
            std::sync::Arc::clone(&ctx.strand_queue),
        );
        write_state.execute().unwrap();

        let state: crate::domain::entities::RigState = serde_json::from_str(
            &fs::read_to_string(runtime_root.join("state.json")).unwrap(),
        )
        .unwrap();
        assert!(
            state.looms.iter().any(|l| l.id == "review-loom"),
            "state.json reflects the discovered loom"
        );
    }
}

// ── Plan 088 (D1): startup self-heal of the project pi settings ────────

#[cfg(test)]
mod self_heal_tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Fixture: a tempdir project root with a `rig/` subdir (the rig
    /// dir), optional project `.pi/settings.json`, and optional global
    /// `~/.pi/agent/settings.json` (stand-in — the core helper takes
    /// explicit paths, so the real HOME is never touched).
    fn fixture(
        project_settings: Option<&str>,
        global_settings: Option<&str>,
    ) -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = TempDir::new().unwrap();
        let project_settings_path =
            dir.path().join(".pi").join("settings.json");
        let global_settings_path = dir.path().join("global-settings.json");
        if let Some(content) = project_settings {
            fs::create_dir_all(project_settings_path.parent().unwrap())
                .unwrap();
            fs::write(&project_settings_path, content).unwrap();
        }
        if let Some(content) = global_settings {
            fs::write(&global_settings_path, content).unwrap();
        }
        (dir, project_settings_path, global_settings_path)
    }

    fn read_project(
        path: &std::path::Path,
    ) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    /// Global disabled, no project file → the project file is created
    /// with `compaction.enabled == true`.
    #[test]
    fn self_heal_creates_project_file_when_global_disabled() {
        let (_dir, project, global) = fixture(
            None,
            Some(r#"{"compaction":{"enabled":false}}"#),
        );
        ensure_pi_compaction_enabled(&project, &global);
        let value = read_project(&project);
        assert_eq!(
            value.pointer("/compaction/enabled"),
            Some(&serde_json::Value::Bool(true)),
            "project file created with compaction.enabled == true: {value}"
        );
    }

    /// Project file with unrelated keys, no `compaction` key, global
    /// disabled → the file gains `compaction.enabled` and keeps the
    /// existing keys.
    #[test]
    fn self_heal_merges_preserving_existing_keys() {
        let (_dir, project, global) = fixture(
            Some(r#"{"theme":"dark","other":{"x":1}}"#),
            Some(r#"{"compaction":{"enabled":false}}"#),
        );
        ensure_pi_compaction_enabled(&project, &global);
        let value = read_project(&project);
        assert_eq!(
            value.pointer("/compaction/enabled"),
            Some(&serde_json::Value::Bool(true))
        );
        assert_eq!(value.get("theme"), Some(&serde_json::json!("dark")),
            "existing keys preserved: {value}");
        assert_eq!(value.get("other"), Some(&serde_json::json!({"x": 1})));
    }

    /// Project file with other `compaction` keys → gains `enabled:
    /// true` and keeps them.
    #[test]
    fn self_heal_preserves_existing_compaction_keys() {
        let (_dir, project, global) = fixture(
            Some(r#"{"compaction":{"reserveTokens":8192}}"#),
            Some(r#"{"compaction":{"enabled":false}}"#),
        );
        ensure_pi_compaction_enabled(&project, &global);
        let value = read_project(&project);
        assert_eq!(
            value.pointer("/compaction/enabled"),
            Some(&serde_json::Value::Bool(true))
        );
        assert_eq!(
            value.pointer("/compaction/reserveTokens"),
            Some(&serde_json::json!(8192)),
            "reserveTokens preserved: {value}"
        );
    }

    /// Explicit project `compaction.enabled: false` → the file is
    /// untouched (an operator opt-out is honoured; the 080 warning is
    /// the loud part).
    #[test]
    fn self_heal_respects_explicit_project_false() {
        let original = r#"{"compaction":{"enabled":false},"theme":"dark"}"#;
        let (_dir, project, global) =
            fixture(Some(original), Some(r#"{"compaction":{"enabled":false}}"#));
        ensure_pi_compaction_enabled(&project, &global);
        assert_eq!(
            fs::read_to_string(&project).unwrap(),
            original,
            "explicit project-level opt-out leaves the file untouched"
        );
    }

    /// Effective setting already enabled → the file is untouched, both
    /// for a project-level explicit `true` (global disabled) and for
    /// the no-global case (pi's default is on).
    #[test]
    fn self_heal_noop_when_effective_enabled() {
        // (a) Project explicitly true, global disabled.
        let project_a = r#"{"compaction":{"enabled":true}}"#;
        let (_dir, project, global) =
            fixture(Some(project_a), Some(r#"{"compaction":{"enabled":false}}"#));
        ensure_pi_compaction_enabled(&project, &global);
        assert_eq!(
            fs::read_to_string(&project).unwrap(),
            project_a,
            "explicit project true leaves the file untouched"
        );

        // (b) No global file at all (pi's default is enabled), no
        // project file → nothing to do, no file created.
        let (_dir, project, global) = fixture(None, None);
        ensure_pi_compaction_enabled(&project, &global);
        assert!(
            !project.exists(),
            "no project file created when the effective setting is already enabled"
        );
    }

    /// Unparseable project file → the file is untouched (no clobber of
    /// unknown content); the 080 warning path is taken.
    #[test]
    fn self_heal_refuses_unparseable_project_file() {
        let broken = "{not json at all";
        let (_dir, project, global) =
            fixture(Some(broken), Some(r#"{"compaction":{"enabled":false}}"#));
        ensure_pi_compaction_enabled(&project, &global);
        assert_eq!(
            fs::read_to_string(&project).unwrap(),
            broken,
            "unparseable project file is left untouched"
        );
    }

    /// A non-object `compaction` value → the file is untouched (do not
    /// clobber unknown shapes).
    #[test]
    fn self_heal_refuses_non_object_compaction_key() {
        let weird = r#"{"compaction":"weird"}"#;
        let (_dir, project, global) =
            fixture(Some(weird), Some(r#"{"compaction":{"enabled":false}}"#));
        ensure_pi_compaction_enabled(&project, &global);
        assert_eq!(
            fs::read_to_string(&project).unwrap(),
            weird,
            "non-object compaction key leaves the file untouched"
        );
    }
}

// ── Plan 107: retired-layout notice for the legacy system-prompts dir ─

#[cfg(test)]
mod retired_system_prompts_tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Plan 107: a `system-prompts/` directory directly under the
    /// runtime root fires exactly one retired-layout notice (the
    /// pre-0.69.0 frozen per-session artifacts); other directories are
    /// unaffected.
    #[test]
    fn system_prompts_dir_fires_one_notice() {
        let dir = TempDir::new().unwrap();
        let runtime_root = dir.path().join("tie-offs").join("demo-rig");
        let sp = runtime_root.join("system-prompts");
        fs::create_dir_all(&sp).unwrap();
        // A per-session artifact inside (the legacy shape).
        fs::write(sp.join("knot-abc.md"), "frozen prompt").unwrap();
        // A loom directory with a live tie-off file (retired too —
        // one line per file, the existing behaviour).
        let loom = runtime_root.join("demo-loom");
        fs::create_dir_all(&loom).unwrap();
        fs::write(loom.join("tie-off-knot-a.md"), "tie-off").unwrap();

        let details = detect_retired_layout_artifacts(&runtime_root);

        let sp_notices: Vec<&String> = details
            .iter()
            .filter(|d| d.contains("system-prompts"))
            .collect();
        assert_eq!(
            sp_notices.len(),
            1,
            "exactly one notice for the legacy dir: {details:?}"
        );
        assert!(
            sp_notices[0]
                .contains("system-prompt-artifact-dir"),
            "the notice names the new opt-in key: {:?}",
            sp_notices[0]
        );
        assert!(
            sp_notices[0].contains("can be deleted"),
            "the notice says the dir can be deleted: {:?}",
            sp_notices[0]
        );
        // The existing loom tie-off notice still fires (unchanged).
        assert!(details.iter().any(|d| d.contains("tie-off-knot-a.md")));
        // Nothing is deleted — the legacy dir stays where it is.
        assert!(sp.join("knot-abc.md").exists());
    }

    /// No `system-prompts/` directory → no such notice (a fresh rig's
    /// runtime root stays silent).
    #[test]
    fn no_system_prompts_dir_no_notice() {
        let dir = TempDir::new().unwrap();
        let runtime_root = dir.path().join("tie-offs").join("demo-rig");
        fs::create_dir_all(&runtime_root).unwrap();
        let details = detect_retired_layout_artifacts(&runtime_root);
        assert!(
            details.is_empty(),
            "empty runtime root narrates nothing: {details:?}"
        );
    }

    /// A `system-prompts` entry that is a FILE is not the legacy
    /// directory — no notice for it.
    #[test]
    fn system_prompts_named_file_is_not_the_legacy_dir() {
        let dir = TempDir::new().unwrap();
        let runtime_root = dir.path().join("tie-offs").join("demo-rig");
        fs::create_dir_all(&runtime_root).unwrap();
        fs::write(runtime_root.join("system-prompts"), "a file").unwrap();
        let details = detect_retired_layout_artifacts(&runtime_root);
        assert!(
            !details
                .iter()
                .any(|d| d.contains("opt-in via the rig config")),
            "a file named system-prompts is not the legacy dir: {details:?}"
        );
    }
}

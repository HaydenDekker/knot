//! Use case: process a single strand event through the agent pipeline.

use std::path::PathBuf;
use std::sync::Arc;

use crate::adapters::logging;
use crate::application::ports::{
    AgentProfileRepository, AgentRunner, EventDispatcherPort, GitVersioningPort,
    KnotEventType, LoomLogPort, ModelRegistryPort, PortError, RigLogPort, TieOffSink,
};
use crate::application::store::LoomStore;
use crate::domain::entities::{
    Knot, KnotId, Loom, LoomId, StrandCheckResult,
    StrandFileChecker, StrandPath, TieOff, TieOffPath,
};
#[cfg(test)]
use crate::domain::entities::EventMetadata;
#[cfg(test)]
use crate::domain::value_objects::StrandSource;
use crate::domain::events::{
    AgentEvent, LoomEvent, PromptInstructionSource, StrandEvent, StrandQueueAccessor,
};
use crate::domain::pending_event::{PendingEvent, PendingEventId};
use crate::domain::value_objects::{
    AgentConfig, AgentProfile, AgentProfileError, RigAgentConfig,
};

use super::system_event_emitter::{
    dispatch_grouped, DispatchRequest, EventScope, SystemEventEmitter,
};

// Re-export shared types from types module
use super::types::format_timestamp;

// ── ProcessStrand ─────────────────────────────────────────────────────────

/// Use case: process a single strand event through the agent pipeline.
///
/// 1. Receive `StrandEvent` (Created / Modified / Deleted)
/// 2. Append `KnotProcessing` to the loom's run activity
/// 3. Resolve agent config (profile ref → load profile, merge, or inline)
/// 4. Build execution context from resolved config + `RigAgentConfig`
/// 5. Call `AgentRunner::execute()` (skipped for Deleted events)
/// 6. Call `TieOffSink::write()` with result
/// 7. Append `KnotCompleted` or `KnotFailed` to the loom's run activity
/// 8. Append `StrandProcessed` to the loom's run activity
pub struct ProcessStrand {
    pub(crate) store: LoomStore,
    pub(crate) log_port: Arc<dyn LoomLogPort>,
    pub(crate) agent_runner: Arc<dyn AgentRunner>,
    pub(crate) tie_off_sink: Arc<dyn TieOffSink>,
    pub(crate) rig_config: RigAgentConfig,
    /// Rig directory — used to derive static output paths.
    pub(crate) rig_dir: PathBuf,
    /// Profile repository for dynamic profile resolution at processing time.
    pub(crate) profile_repo: Arc<dyn AgentProfileRepository>,
    /// Model registry for resolving `model-ref` aliases at processing
    /// time. Read fresh per run (no caching) so registry edits are
    /// picked up live — the next strand uses the new model, no restart.
    pub(crate) model_registry: Arc<dyn ModelRegistryPort>,
    /// Rig-log port for recording operational events (timeouts, idle).
    pub(crate) rig_log: Arc<dyn RigLogPort>,
    /// Git versioning port for creating commits after successful runs.
    pub(crate) git_versioning_port: Arc<dyn GitVersioningPort>,
    /// Strand file checker for text/binary/temp detection.
    file_checker: Arc<dyn StrandFileChecker>,
    /// Event dispatcher for intent-based agent-to-agent routing.
    /// `pub(crate)` so the self-continuation helper can deliver an
    /// event-source knot's continuation as a queue entry (plan 099).
    pub(crate) event_dispatcher: Arc<dyn EventDispatcherPort>,
    /// Strand event queue — source of truth for pending events.
    pub(crate) strand_queue: Option<Arc<dyn StrandQueueAccessor>>,
    /// System event emitter (plan 082). `None` in unit tests that only
    /// assert loom-log entries; set in production via
    /// [`ProcessStrand::with_system_emitter`] so run outcomes and failure
    /// classes are also dispatched to subscribers.
    pub(crate) system_emitter: Option<Arc<SystemEventEmitter>>,
    /// Per-session instruction source (the tie-off **content section**
    /// — the `knot-tie-off-content` template). The hard-coded core (the
    /// tie-off contract, event format, rules) is never sourced. `None`
    /// in unit tests — the embedded default content section is used.
    /// Set in production via
    /// [`ProcessStrand::with_instruction_source`]. Fetched fresh on
    /// every context build: the content section is pulled each new
    /// session, never cached.
    pub(crate) instruction_source: Option<Arc<dyn PromptInstructionSource>>,
    /// Per-session skill-assignment source (plan 105 — the rig-config
    /// `skills` list + `skills-mode`). `None` in unit tests — no
    /// rig-level skill imports (knot/profile frontmatter lists still
    /// compose when an effective rig root is set). Set in production
    /// via [`ProcessStrand::with_skill_source`]. Read fresh on every
    /// session build — never cached.
    pub(crate) skill_source: Option<Arc<dyn crate::domain::skill_assignment::SkillAssignmentSource>>,
    /// Effective rig directory (shim rig — plan 100): the resolution
    /// root for knot/profile frontmatter `skills` links (plan 105).
    /// Equals `rig_dir` for a plain local rig.
    pub(crate) effective_rig_dir: PathBuf,
}

impl ProcessStrand {
    /// Create a new `ProcessStrand` use case.
    pub fn new(
        store: LoomStore,
        log_port: Arc<dyn LoomLogPort>,
        agent_runner: Arc<dyn AgentRunner>,
        tie_off_sink: Arc<dyn TieOffSink>,
        rig_config: RigAgentConfig,
        rig_dir: PathBuf,
        profile_repo: Arc<dyn AgentProfileRepository>,
        model_registry: Arc<dyn ModelRegistryPort>,
        rig_log: Arc<dyn RigLogPort>,
        git_versioning_port: Arc<dyn GitVersioningPort>,
        file_checker: Arc<dyn StrandFileChecker>,
        event_dispatcher: Arc<dyn EventDispatcherPort>,
        strand_queue: Option<Arc<dyn StrandQueueAccessor>>,
    ) -> Self {
        Self {
            store,
            log_port,
            agent_runner,
            tie_off_sink,
            rig_config,
            rig_dir: rig_dir.clone(),
            profile_repo,
            model_registry,
            rig_log,
            git_versioning_port,
            file_checker,
            event_dispatcher,
            strand_queue,
            system_emitter: None,
            instruction_source: None,
            skill_source: None,
            effective_rig_dir: rig_dir,
        }
    }

    /// Attach a system event emitter (plan 082). Returns `self` for
    /// chaining. When unset, all system-event emissions are skipped (the
    /// loom/rig-log records still happen).
    pub fn with_system_emitter(
        mut self,
        emitter: Arc<SystemEventEmitter>,
    ) -> Self {
        self.system_emitter = Some(emitter);
        self
    }

    /// Attach the per-session instruction source (the tie-off **content
    /// section** — the `knot-tie-off-content` template; the hard-coded
    /// core is never sourced). Returns `self` for chaining. When unset,
    /// the embedded default content section is used (unit tests). The
    /// source is consulted fresh on every context build — the content
    /// section is pulled each new session, never cached.
    pub fn with_instruction_source(
        mut self,
        source: Arc<dyn PromptInstructionSource>,
    ) -> Self {
        self.instruction_source = Some(source);
        self
    }

    /// Attach the per-session skill-assignment source (plan 105).
    /// Returns `self` for chaining. When unset, no rig-level skill
    /// imports apply (the knot/profile frontmatter lists still
    /// compose; the mode stays additive). Read fresh on every session
    /// build — never cached.
    pub fn with_skill_source(
        mut self,
        source: Arc<dyn crate::domain::skill_assignment::SkillAssignmentSource>,
    ) -> Self {
        self.skill_source = Some(source);
        self
    }

    /// Set the effective rig directory (shim rig — plan 100): the
    /// resolution root for knot/profile frontmatter `skills` links
    /// (plan 105). Defaults to the local `rig_dir`.
    pub fn with_effective_rig_dir(mut self, effective_rig_dir: PathBuf) -> Self {
        self.effective_rig_dir = effective_rig_dir;
        self
    }

    /// Emit a system event (plan 082), best-effort. A no-op when no emitter
    /// is wired; a dispatch failure is logged to the console and never
    /// affects the run outcome (parity with agent-event dispatch).
    pub(crate) fn emit_system(
        &self,
        scope: &EventScope,
        event_id: &str,
        payload: std::collections::HashMap<String, String>,
        body: Option<String>,
    ) {
        if let Some(emitter) = &self.system_emitter
            && let Err(e) = emitter.emit(scope, event_id, payload, body)
        {
            eprintln!(
                "[system-event] dispatch of '{event_id}' failed: {e}"
            );
        }
    }

    /// Build a knot-scoped system-event payload carrying the always-present
    /// `strand-path` key plus any present optional keys (a `None` value is
    /// omitted). Plan 082 payload table.
    pub(crate) fn run_payload(
        strand_path: &StrandPath,
        extra: &[(&str, Option<String>)],
    ) -> std::collections::HashMap<String, String> {
        let mut payload = std::collections::HashMap::new();
        payload.insert(
            "strand-path".to_string(),
            strand_path.0.display().to_string(),
        );
        for (key, value) in extra {
            if let Some(v) = value {
                payload.insert((*key).to_string(), v.clone());
            }
        }
        payload
    }

    /// Resolve the effective `AgentConfig` for a knot, the profile's
    /// session timeout, and the profile itself.
    ///
    /// Loads the profile from the repository, loads the model registry
    /// fresh (no caching), and delegates the profile→config mapping to
    /// `AgentProfile::resolve_for_knot()` — where a `model-ref` alias
    /// wins over direct `provider`/`model` values.
    /// The profile's `profile_prompt` is delivered via stdin
    /// (not `--system-prompt`), so it is not merged here.
    ///
    /// Returns a tuple of `(AgentConfig, Option<Duration>, AgentProfile)`
    /// where the `Option<Duration>` is the profile's timeout
    /// (or `None` to use the runner's default) and the `AgentProfile`
    /// is the loaded profile (avoiding a second repository lookup).
    ///
    /// An unknown `model-ref` alias fails with
    /// `PortError::ModelRefNotFound` — the knot run fails with a
    /// run-activity event and the error visible in state `last_error`
    /// (mirrors `ProfileNotFound`).
    pub fn resolve_agent_config(
        &self,
        knot: &Knot,
    ) -> Result<(AgentConfig, Option<std::time::Duration>, AgentProfile), PortError> {
        let profile = self
            .profile_repo
            .get(&knot.agent_profile_ref)
            .map_err(|e| PortError::ProfileNotFound(e.to_string()))?
            .ok_or_else(|| {
                PortError::ProfileNotFound(knot.agent_profile_ref.clone())
            })?;

        // Fresh registry read per run — live swap guarantee.
        let registry = self.model_registry.load()?;
        let config = profile.resolve_for_knot(knot, &registry).map_err(|e| {
            match e {
                AgentProfileError::ModelRefNotFound(alias) => {
                    PortError::ModelRefNotFound(alias)
                }
                other => PortError::ProfileNotFound(other.to_string()),
            }
        })?;
        let timeout = profile.session_timeout();

        Ok((config, timeout, profile))
    }

    /// Execute the strand processing pipeline (queue-less entry point).
    ///
    /// Delegates to [`execute_inner`](Self::execute_inner) with no event
    /// ID — no queue removal happens (used by callers and tests that do
    /// not manage an event file).
    ///
    /// Appends lifecycle events to the loom's run activity: KnotProcessing, then
    /// KnotCompleted or KnotFailed, then StrandProcessed.
    pub fn execute(&self, event: StrandEvent) -> Result<(), PortError> {
        self.execute_inner(event, None)
    }

    /// Execute a single queued event with late (at-least-once) removal.
    ///
    /// Converts the [`PendingEvent`] to a [`StrandEvent`] and executes it,
    /// threading the event ID through to the terminal points so the event
    /// file is removed exactly once on **every** return:
    ///
    /// - **Success** — as the last step before the git commit: dispatch,
    ///   `KnotCompleted`, `StrandProcessed`, and event enforcement all
    ///   happen first, and the commit captures everything, including the
    ///   removal.
    /// - **Failure / skip / early error** — at the point of failure
    ///   (consume-on-failure — no poison-pill retry loops).
    ///
    /// The only window in which the event survives a crash is "processing
    /// in flight" — a restart re-queues the event and the knot re-runs
    /// (safe by knot idempotency).
    pub fn execute_with_pending(
        &self,
        pending: &PendingEvent,
    ) -> Result<(), PortError> {
        let event: StrandEvent = match pending.clone().try_into() {
            Ok(event) => event,
            Err(e) => {
                // Unknown event kind — the file can never be processed;
                // consume it (poison-pill avoidance) and propagate.
                self.remove_pending_event(Some(&pending.id));
                return Err(PortError::EventStoreFailed(e.to_string()));
            }
        };
        self.execute_inner(event, Some(&pending.id))
    }

    /// Remove the queued event file for `event_id` (no-op when `None` or
    /// when no queue is wired).
    ///
    /// This is the explicit removal step of the late-removal semantics —
    /// every terminal point in [`execute_inner`](Self::execute_inner)
    /// calls it exactly once. `pub(crate)` so the success/failure helper
    /// functions (terminal points) can invoke it.
    pub(crate) fn remove_pending_event(
        &self,
        event_id: Option<&PendingEventId>,
    ) {
        if let Some(id) = event_id
            && let Some(queue) = &self.strand_queue
        {
            if !queue.delete(id) {
                eprintln!(
                    "[process] late removal: event file already gone (id={})",
                    id.0
                );
            }
        }
    }

    /// Remove the event file (if any) and propagate the error.
    ///
    /// Terminal-point helper that keeps the late-removal invariant
    /// explicit: every early error removes the event before returning.
    fn abort_with(
        &self,
        event_id: Option<&PendingEventId>,
        err: PortError,
    ) -> Result<(), PortError> {
        self.remove_pending_event(event_id);
        Err(err)
    }

    /// The strand processing pipeline itself.
    ///
    /// `event_id` is `Some` when the event arrived through
    /// [`execute_with_pending`](Self::execute_with_pending): in that case
    /// the event file is removed exactly once on every return (late
    /// removal — see that method for the ordering contract).
    fn execute_inner(
        &self,
        event: StrandEvent,
        event_id: Option<&PendingEventId>,
    ) -> Result<(), PortError> {
        // Single match: extract fields, event_type, and strand_kind.
        let (loom_id, knot_id, strand_path, event_type) = match &event {
            StrandEvent::Created {
                loom_id,
                knot_id,
                strand_path,
            } => (
                loom_id.clone(),
                knot_id.clone(),
                strand_path.clone(),
                KnotEventType::Created,
            ),
            StrandEvent::Modified {
                loom_id,
                knot_id,
                strand_path,
            } => (
                loom_id.clone(),
                knot_id.clone(),
                strand_path.clone(),
                KnotEventType::Modified,
            ),
            StrandEvent::Deleted {
                loom_id,
                knot_id,
                strand_path,
            } => (
                loom_id.clone(),
                knot_id.clone(),
                strand_path.clone(),
                KnotEventType::Deleted,
            ),
            // Plan 099: a delivered emission. The strand is the synthetic
            // `event:<producer>/<event-id>` descriptor, not a file — the
            // payload rides in `delivery` and reaches the agent through
            // the prompt. Treated as a `Created` arrival for the
            // lifecycle (a new thing landed for this knot to act on).
            StrandEvent::EventDelivered {
                loom_id,
                knot_id,
                strand_path,
                ..
            } => (
                loom_id.clone(),
                knot_id.clone(),
                strand_path.clone(),
                KnotEventType::Created,
            ),
        };
        let strand_kind = if event.is_event_delivery() {
            "Event"
        } else {
            match event_type {
                KnotEventType::Created => "Created",
                KnotEventType::Modified => "Modified",
                KnotEventType::Deleted => "Deleted",
            }
        };
        let event_label = strand_kind.to_string();

        logging::log_strand_event(
            &format!("{} processing start (knot={})", strand_kind, knot_id.0),
            &strand_path.0,
        );

        // Look up the loom and knot (early error — remove the event on
        // the way out: consume-on-failure, no poison-pill retry).
        let loom = match self
            .store
            .get(&loom_id)
            .ok_or_else(|| PortError::LoomNotFound(loom_id.clone()))
        {
            Ok(loom) => loom,
            Err(err) => return self.abort_with(event_id, err),
        };
        let knot = match loom
            .knots
            .iter()
            .find(|k| k.id == knot_id)
            .ok_or_else(|| PortError::KnotStatusDeriveFailed(format!(
                "knot '{}' not found in loom '{}'",
                knot_id.0, loom_id.0
            )))
        {
            Ok(knot) => knot,
            Err(err) => return self.abort_with(event_id, err),
        };

        // Determine tie-off path (statically derived from loom + knot)
        let tie_off_path = self.compute_tie_off_path(&loom, knot, &strand_path);

        // Strand file check: skip binary/temp/missing files. A skip
        // consumes the event (it will not be re-processed); a check
        // failure is an early error — both remove the event file.
        match self.validate_strand(&event, strand_kind, &loom_id, &knot_id, &strand_path) {
            Ok(true) => {}
            Ok(false) => {
                self.remove_pending_event(event_id);
                return Ok(());
            }
            Err(err) => return self.abort_with(event_id, err),
        }

        // 1. Append KnotProcessing to the loom's run activity.
        // Plan 099 (Phase 3): the run's trace origin rides the line —
        // from the delivery for a delivered emission, from the strand
        // file's front-matter otherwise. The session is not yet known
        // at start.
        let trace_origin =
            super::process_strand_helpers::trace_origin(
                event.delivery(),
                &strand_path,
            );
        if let Err(err) = self.log_port.append(LoomEvent::KnotProcessing {
            loom_id: loom_id.clone(),
            knot_id: knot_id.clone(),
            strand_path: strand_path.clone(),
            trace: Some(trace_origin.clone()),
            timestamp: format_timestamp(),
        }) {
            return self.abort_with(event_id, err);
        }
        // System event (plan 082) — knot-scoped.
        self.emit_system(
            &EventScope::knot(loom_id.clone(), knot_id.clone(), &strand_path),
            "KnotProcessing",
            Self::run_payload(&strand_path, &[]),
            Some(format!(
                "Knot '{}' processing {}",
                knot_id.0,
                strand_path.0.display()
            )),
        );

        // Plan 097 phase 4 — queue-busy baseline: the shared queue's
        // per-type counts at session start. Compared at tie-off dispatch
        // to observe queue growth during the session (passive note on
        // the EventsDispatched log line — no bounce-back, no re-ask).
        let queue_before: Option<std::collections::HashMap<String, usize>> =
            self.strand_queue
                .as_deref()
                .map(|q| {
                    crate::domain::pending_event::count_event_types(
                        &q.pending_strand_paths(),
                    )
                });

        // 2. Resolve config, build prompt, execute agent, derive outcome.
        let resolved = match super::process_strand_helpers::resolve_config_and_build(
            self, knot,
            event_type,
            event_label.clone(),
            &strand_path,
            &loom_id,
            &tie_off_path,
            event.delivery(),
        ) {
            Ok(resolved) => resolved,
            Err(err) => {
                let error_msg = err.to_string();
                // Capture any session ID the error carries (adapters
                // that parsed a session line before failing) before
                // the error is consumed by the return (plan 071).
                let session_id = err.session_id().cloned();
                // Write error tie-off
                let tie_off = TieOff {
                    content: format!("Processing failed: {}", error_msg),
                    path: tie_off_path.clone(),
                    status: crate::domain::entities::TieOffStatus::Failed,
                    knot_name: Some(knot.id.0.clone()),
                    event_type: Some(event_label.clone()),
                    strand_path: Some(strand_path.0.display().to_string()),
                    timestamp: None,
                    agent_events: Vec::new(),
                    event_metadata: crate::domain::entities::EventMetadata::default(),
                    session_id: session_id.clone(),
                };
                let _ = self.tie_off_sink.append(tie_off);
                // Append KnotFailed to the loom's run activity.
                // Plan 099: the trace origin plus the session the error
                // carried (plan 071) ride the line.
                let mut failed_trace = trace_origin.clone();
                failed_trace.session_id = session_id;
                let _ = self.log_port.append(LoomEvent::KnotFailed {
                    loom_id: loom_id.clone(),
                    knot_id: knot_id.clone(),
                    strand_path: strand_path.clone(),
                    error: error_msg.clone(),
                    trace: Some(failed_trace),
                    timestamp: format_timestamp(),
                });
                // Append StrandProcessed with error
                let _ = self.log_port.append(LoomEvent::StrandProcessed {
                    loom_id: loom_id.clone(),
                    strand_path: strand_path.clone(),
                    error: Some(error_msg.clone()),
                    timestamp: format_timestamp(),
                });
                // System events (plan 082) — config/profile resolution
                // failure (ProfileNotFound / ModelRefNotFound). KnotFailed
                // carries the error; StrandProcessed mirrors it. Self-
                // exclusion keeps the failing knot from re-triggering.
                let fail_scope = EventScope::knot(
                    loom_id.clone(),
                    knot_id.clone(),
                    &strand_path,
                );
                self.emit_system(
                    &fail_scope,
                    "KnotFailed",
                    Self::run_payload(&strand_path, &[
                        ("error", Some(error_msg.clone())),
                    ]),
                    Some(format!(
                        "Knot '{}' failed: {}",
                        knot_id.0, error_msg
                    )),
                );
                self.emit_system(
                    &fail_scope,
                    "StrandProcessed",
                    Self::run_payload(&strand_path, &[
                        ("error", Some(error_msg.clone())),
                    ]),
                    Some(format!(
                        "Knot '{}' processed (failed)",
                        knot_id.0
                    )),
                );
                logging::log_strand_event(
                    &format!("{} failed (knot={}): {}", strand_kind, knot_id.0, error_msg),
                    &strand_path.0,
                );
                // Config/profile resolution failed — consume the event
                // at the point of failure.
                self.remove_pending_event(event_id);
                return Err(err);
            }
        };
        let outcome = resolved.outcome.clone();

        // Plan 099 (Phase 3): the run's full trace — the origin plus
        // the session captured during execution. Rides the completion /
        // failure lines and the commit trailer block.
        let mut run_trace = trace_origin;
        run_trace.session_id = resolved.session_id.clone();

        // Write tie-off (skipped for timeout). The session ID captured
        // during execution (success metadata or PortError) is recorded
        // on the section (plan 071).
        super::process_strand_helpers::write_tie_off(
            self, &outcome, knot, &tie_off_path, &strand_path, &event_label,
            &resolved.session_id,
            event.delivery(),
        );

        // Record the timeout operational event (plan 083: `[EVENT]` line).
        if outcome.is_timeout() {
            let timeout_error = outcome
                .error_message()
                .map(|s| s.to_string())
                .unwrap_or_default();
            let _ = self.rig_log.append(
                crate::domain::events::RigLogEvent::TimeoutExceeded {
                    loom_id: loom_id.clone(),
                    knot_id: knot_id.clone(),
                    strand_path: strand_path.clone(),
                    error: timeout_error.clone(),
                    timestamp: format_timestamp(),
                },
            );
            // System event (plan 082) — TimeoutExceeded is knot-scoped
            // (carries loom/knot/strand), not rig-scoped, despite living
            // in the rig-log.
            self.emit_system(
                &EventScope::knot(
                    loom_id.clone(),
                    knot_id.clone(),
                    &strand_path,
                ),
                "TimeoutExceeded",
                Self::run_payload(&strand_path, &[
                    ("error", Some(timeout_error.clone())),
                    ("session-id", resolved.session_id.clone()),
                ]),
                Some(format!(
                    "Knot '{}' exceeded its timeout: {}",
                    knot_id.0, timeout_error
                )),
            );
        }

        // Write loom-log: KnotCompleted or KnotFailed. Both terminal
        // points remove the event file exactly once (on success, before
        // the git commit; on failure, at the point of failure).
        match outcome.tie_off_status() {
            Some(crate::domain::entities::TieOffStatus::Produced) => {
                super::process_strand_helpers::handle_success(
                    self, &outcome, &resolved, strand_kind,
                    knot, &tie_off_path,
                    &loom_id, &knot_id, &strand_path,
                    &event_label,
                    event_id,
                    &queue_before,
                    run_trace,
                    event.delivery(),
                )
            }
            _ => {
                super::process_strand_helpers::handle_failure(
                    self, &outcome, strand_kind,
                    &loom_id, &knot_id, &strand_path,
                    event_id,
                    run_trace,
                )
            }
        }?;

        Ok(())
    }

    /// Compute the tie-off output path.
    /// Plan 099 (Phase 4): the unified log — every tie-off section
    /// appends to the single `tie-offs/<rig>/tie-offs.log` under the
    /// rig's runtime root. The per-(loom, knot) files retire; the
    /// section header carries the knot/strand identity.
    fn compute_tie_off_path(
        &self,
        _loom: &Loom,
        _knot: &Knot,
        _strand_path: &StrandPath,
    ) -> TieOffPath {
        TieOffPath(
            crate::domain::knot_file::derive_runtime_root(&self.rig_dir)
                .join("tie-offs.log"),
        )
    }

    /// Validate the strand file before processing.
    ///
    /// Checks file existence, binary/temp detection via `StrandPath::should_process()`.
    /// Returns `Ok(true)` to continue processing, `Ok(false)` to skip
    /// (after logging the skip), or `Err` for check failures.
    fn validate_strand(
        &self,
        event: &StrandEvent,
        strand_kind: &str,
        loom_id: &LoomId,
        knot_id: &KnotId,
        strand_path: &StrandPath,
    ) -> Result<bool, PortError> {
        // Plan 099: an event delivery has no file to check — its strand
        // is the synthetic `event:<producer>/<event-id>` descriptor and
        // the message rides in the queue entry. Nothing to stat, nothing
        // to skip on binary/temp/missing grounds.
        if event.is_event_delivery() {
            return Ok(true);
        }

        // Domain rule lives in StrandPath::should_process().
        let is_deleted = matches!(event, StrandEvent::Deleted { .. });
        let check = strand_path
            .should_process(is_deleted, &*self.file_checker)
            .map_err(|e| PortError::StrandCheckFailed(e.message))?;

        match check {
            StrandCheckResult::Proceed | StrandCheckResult::ProceedWithWarning => {
                if matches!(check, StrandCheckResult::ProceedWithWarning) {
                    eprintln!(
                        "WARN: cannot determine if strand '{}' is text, \
                         proceeding with processing (knot={})",
                        strand_path.0.display(),
                        knot_id.0,
                    );
                }
                Ok(true)
            }
            StrandCheckResult::SkipBinary => {
                eprintln!(
                    "WARN: strand '{}' is a binary file, skipping \
                     processing (knot={})",
                    strand_path.0.display(),
                    knot_id.0,
                );
                self.log_port.append(LoomEvent::StrandIgnored {
                    loom_id: loom_id.clone(),
                    knot_id: knot_id.clone(),
                    strand_path: strand_path.clone(),
                    reason: "binary file".to_string(),
                    timestamp: format_timestamp(),
                })?;
                self.emit_system(
                    &EventScope::knot(loom_id.clone(), knot_id.clone(), strand_path),
                    "StrandIgnored",
                    Self::run_payload(strand_path, &[
                        ("reason", Some("binary file".to_string())),
                    ]),
                    Some(format!(
                        "Knot '{}' ignored strand {} (binary file)",
                        knot_id.0,
                        strand_path.0.display()
                    )),
                );
                Ok(false)
            }
            StrandCheckResult::SkipTemp => {
                // Known temp file pattern (e.g. sedXXXXXXX)
                // — skip with loom-log entry for completeness.
                logging::log_strand_event(
                    &format!(
                        "{} filtered temp file (knot={})",
                        strand_kind, knot_id.0,
                    ),
                    &strand_path.0,
                );
                self.log_port.append(LoomEvent::StrandSkipped {
                    loom_id: loom_id.clone(),
                    knot_id: knot_id.clone(),
                    strand_path: strand_path.clone(),
                    reason: "filtered temp file".to_string(),
                    timestamp: format_timestamp(),
                })?;
                self.emit_system(
                    &EventScope::knot(loom_id.clone(), knot_id.clone(), strand_path),
                    "StrandSkipped",
                    Self::run_payload(strand_path, &[
                        ("reason", Some("filtered temp file".to_string())),
                    ]),
                    Some(format!(
                        "Knot '{}' skipped strand {} (filtered temp file)",
                        knot_id.0,
                        strand_path.0.display()
                    )),
                );
                Ok(false)
            }
            StrandCheckResult::SkipMissing => {
                eprintln!(
                    "WARN: strand '{}' not found on disk (unknown \
                     pattern), skipping processing (knot={})",
                    strand_path.0.display(),
                    knot_id.0,
                );
                self.log_port.append(LoomEvent::StrandSkipped {
                    loom_id: loom_id.clone(),
                    knot_id: knot_id.clone(),
                    strand_path: strand_path.clone(),
                    reason: "missing file (unknown pattern)"
                        .to_string(),
                    timestamp: format_timestamp(),
                })?;
                self.emit_system(
                    &EventScope::knot(loom_id.clone(), knot_id.clone(), strand_path),
                    "StrandSkipped",
                    Self::run_payload(strand_path, &[
                        ("reason", Some("missing file (unknown pattern)".to_string())),
                    ]),
                    Some(format!(
                        "Knot '{}' skipped strand {} (missing file)",
                        knot_id.0,
                        strand_path.0.display()
                    )),
                );
                Ok(false)
            }
        }
    }

    /// Match and dispatch a set of agent events to consumer knots.
    ///
    /// For each event, scans all looms' knots for `strand_source` subscriptions
    /// that target this producer knot and match the event ID. Dispatches event
    /// files to each matching consumer.
    ///
    /// Sequencing: dispatches are grouped by target directory
    /// (`(consumer_loom_id, event_id)` — exactly the `{loom}/{EventId}/`
    /// directory). A group with a single member dispatches with `seq = 0`
    /// (plain filename); a group with N > 1 members dispatches with
    /// `seq = 1..N` in match order (tie-off block order for the events,
    /// loom-store order for the consumers), so the filename suffixes
    /// follow the producer's emission order.
    ///
    /// Events with `occurred: false` are acknowledgements — they are never
    /// dispatched to consumers. The filter is applied here so every caller
    /// (main dispatch path and event-enforcement follow-up) is covered.
    ///
    /// Returns the list of `(event_id, consumer_knot_id, consumer_loom_id,
    /// created_file_path)` dispatches performed — the path is the file the
    /// dispatcher created for that dispatch (delivery traceability).
    pub(crate) fn dispatch_events_to_consumers(
        &self,
        events: &[AgentEvent],
        producer_knot: &Knot,
        loom_id: &LoomId,
        all_knot_ids: &[&str],
        original_strand: Option<&StrandPath>,
    ) -> Result<Vec<(String, String, String, String)>, PortError> {
        let all_looms = self.store.list();

        // Only dispatch events that actually occurred. Events with
        // `occurred: false` are acknowledgements — they count for
        // enforcement but must not be dispatched to consumers.
        let events: Vec<&AgentEvent> =
            events.iter().filter(|e| e.occurred).collect();

        // Pass 1 — collect all matches in scan order (events in tie-off
        // block order; consumers in loom-store order) as dispatch requests
        // for the shared grouping helper. The producer token is always the
        // producing knot's id for agent events.
        let producer_token = producer_knot.id.0.as_str();
        let mut requests: Vec<DispatchRequest<'_>> = Vec::new();
        for &event in &events {
            for loom in &all_looms {
                for consumer_knot in &loom.knots {
                    if let Some(sub) = consumer_knot
                        .strand_source
                        .resolve_for_producer(
                            producer_token,
                            &loom_id.0,
                            all_knot_ids,
                        )
                    {
                        // Event-ID matching is exact across every variant
                        // (knot, loom, wildcard, rig).
                        if sub.event_id() == event.event_id {
                            requests.push(DispatchRequest {
                                event,
                                consumer_knot,
                                consumer_loom: &loom.id,
                                producer: producer_token,
                                original_strand,
                            });
                        }
                    }
                }
            }
        }

        // Pass 2/3 — group by target directory and dispatch with per-group
        // sequences (shared with system-event dispatch, plan 082).
        dispatch_grouped(
            &*self.event_dispatcher,
            &self.rig_dir,
            &requests,
        )
    }

    /// Collect all knots from all registered looms in the store.
    ///
    /// Used to build listener context — scanning all knots' strand_source
    /// entries to find which ones target a specific knot.
    pub(crate) fn collect_all_knots(store: &LoomStore) -> Vec<Knot> {
        store.list().into_iter().flat_map(|loom| loom.knots).collect()
    }

    /// Dispatch agent events from a tie-off to matching consumer knots.
    ///
    /// After a knot completes successfully, this extracts any structured
    /// agent events from the tie-off content, matches them against consumer
    /// `strand_source` entries (EventUri), and dispatches event files to
    /// each matching consumer. Events with `occurred: false` are filtered
    /// out before dispatch. Multiple events in a single tie-off are each
    /// dispatched independently to their matching consumers.
    ///
    /// Returns a `LoomEvent::EventsDispatched` log entry if any events
    /// were dispatched, or `None` if no events were found.
    pub(crate) fn dispatch_agent_events(
        &self,
        tie_off_content: &str,
        knot: &Knot,
        loom_id: &LoomId,
        strand_path: &StrandPath,
        queue_before: Option<&std::collections::HashMap<String, usize>>,
    ) -> Result<Option<LoomEvent>, PortError> {
        // Parse tie-off for agent events.
        // Returns a Vec of all events found (may be empty).
        // The producing knot's ID is available from the `knot` parameter.
        let all_events =
            crate::domain::tieoff_parser::extract_agent_events(tie_off_content);

        let total_count = all_events.len();
        let summary: Vec<String> = all_events
            .iter()
            .map(|e| format!("{}={}", e.event_id, e.occurred))
            .collect();
        eprintln!(
            "event parse (knot={}): {} event(s) found — {}",
            knot.id.0, total_count, summary.join(", "),
        );

        // Only dispatch events that actually occurred.
        // Events with `occurred: false` are acknowledgements — they count
        // for enforcement but are not dispatched to consumers.
        let mut events: Vec<_> = all_events
            .into_iter()
            .filter(|e| e.occurred)
            .collect();

        if events.is_empty() {
            return Ok(None);
        }

        // Plan 099: name this knot's loom in every emitted payload so
        // the queue-backed delivery records the producer's origin
        // without the dispatcher having to look it up.
        for event in events.iter_mut() {
            event
                .payload
                .entry("producer-loom".to_string())
                .or_insert_with(|| loom_id.0.clone());
        }

        // Iterate by loom to track consumer_loom_id for dispatch.
        // Each event is dispatched independently to its matching consumers.
        let all_looms = self.store.list();
        // Collect all knot IDs for resolve_for_producer to disambiguate
        // knot-level vs loom-level targets.
        let all_knot_ids: Vec<&str> = all_looms
            .iter()
            .flat_map(|l| l.knots.iter())
            .map(|k| k.id.0.as_str())
            .collect();
        let dispatches = self.dispatch_events_to_consumers(
            &events,
            knot,
            loom_id,
            &all_knot_ids,
            Some(strand_path),
        )?;

        if dispatches.is_empty() {
            return Ok(None);
        }

        // Plan 097 phase 4 — queue-busy observation: for each dispatched
        // event type, did the shared queue net-gain same-type entries
        // during the session (session start → now)? The session's own
        // dispatched entries are not counted — they land in the queue
        // after the session (this is the after-moment); the debounced
        // watcher has normally not queued them yet. If it has, the note
        // over-counts by at most the session's own dispatch count — an
        // acceptable bias for a passive observation.
        let queue_busy: Vec<(String, u32)> =
            match (queue_before, &self.strand_queue) {
                (Some(before), Some(queue)) => {
                    let pending = queue.pending_strand_paths();
                    let current =
                        crate::domain::pending_event::count_event_types(&pending);
                    let mut busy: Vec<(String, u32)> = Vec::new();
                    let mut seen: std::collections::HashSet<String> =
                        std::collections::HashSet::new();
                    for (event_id, _, _, _) in &dispatches {
                        if !seen.insert(event_id.clone()) {
                            continue;
                        }
                        let after = current.get(event_id).copied().unwrap_or(0);
                        let before_n = before.get(event_id).copied().unwrap_or(0);
                        let gained = after.saturating_sub(before_n);
                        if gained > 0 {
                            busy
                                .push((event_id.clone(), gained.min(u32::MAX as usize) as u32));
                        }
                    }
                    busy.sort_by(|a, b| a.0.cmp(&b.0));
                    busy
                }
                _ => Vec::new(),
            };

        Ok(Some(LoomEvent::EventsDispatched {
            loom_id: loom_id.clone(),
            knot_id: knot.id.clone(),
            strand_path: strand_path.clone(),
            dispatches,
            queue_busy,
            timestamp: super::types::format_timestamp(),
        }))
    }

}



// ── Phase 3: Profile Resolution Tests ─────────────────────────────

#[cfg(test)]
mod profile_resolution_tests {
    use super::*;
    use crate::domain::entities::{Knot, KnotId};
    use crate::domain::value_objects::{AgentProfile, PromptTemplate};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use super::super::test_fixtures::{
        build_knot_with_profile, default_profile, MockAgentRunner,
        MockGitVersioningPort, MockLoomLogPort, MockModelRegistry,
        MockProfileRepository, MockRigLogPort, MockEventDispatcher,
        MockStrandFileChecker, MockTieOffSink,
    };

    /// Build a knot with the given profile ref.
    fn build_profile_knot(
        id: impl Into<String>,
        profile_name: &str,
    ) -> Knot {
        let mut knot = build_knot_with_profile(id, profile_name);
        knot.prompt_template = PromptTemplate {
            instructions: "check with profile".to_string(),
        };
        knot
    }

    // ── resolve_agent_config Tests ───────────────────────────────────

    /// Profile ref resolves to profile fields: provider, model, tools.
    /// Goal comes from the knot's prompt template instructions.
    /// Profile prompt is delivered via stdin (not --system-prompt).
    #[test]
    fn resolve_agent_config_from_profile() {
        let store = LoomStore::new();
        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                (
                    "fast".to_string(),
                    AgentProfile::with_tools(
                        "fast".to_string(),
                        "openai".to_string(),
                        "gpt-4o".to_string(),
                        vec!["fs".to_string(), "web".to_string()],
                        "You are fast.".to_string(),
                    )
                    .unwrap(),
                ),
            ]))),
        });

        let (rig_log, _rig_events) = MockRigLogPort::new();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(MockAgentRunner::default()),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo.clone(),
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        let profile_knot = build_profile_knot("k1", "fast");
        let (config, profile_timeout, _profile) =
            use_case.resolve_agent_config(&profile_knot).unwrap();

        // Resolved config should use profile values
        assert_eq!(config.provider, "openai");
        // Profile has no timeout set, so it resolves to None
        assert_eq!(profile_timeout, None);
        assert_eq!(config.model, "gpt-4o");
        assert_eq!(config.tools, vec!["fs", "web"]);
        // Goal comes from prompt template instructions
        assert_eq!(
            config.goal,
            profile_knot.prompt_template.instructions
        );
    }

    /// Profile not found returns PortError::ProfileNotFound.
    #[test]
    fn resolve_agent_config_profile_not_found() {
        let store = LoomStore::new();
        let profile_repo = Arc::new(MockProfileRepository::default());

        let (rig_log, _rig_events) = MockRigLogPort::new();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(MockAgentRunner::default()),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        let profile_knot = build_profile_knot("k1", "nonexistent");
        let result = use_case.resolve_agent_config(&profile_knot);

        assert!(result.is_err());
        match result.unwrap_err() {
            PortError::ProfileNotFound(name) => {
                assert_eq!(name, "nonexistent");
            }
            other => panic!("Expected ProfileNotFound, got {other:?}"),
        }
    }

    /// Multiple knots reference the same profile — each resolves
    /// to the same profile values independently.
    #[test]
    fn resolve_agent_config_same_profile_multiple_knots() {
        let store = LoomStore::new();
        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                (
                    "detailed".to_string(),
                    AgentProfile::with_tools(
                        "detailed".to_string(),
                        "anthropic".to_string(),
                        "claude-sonnet-4-20250514".to_string(),
                        vec!["fs".to_string(), "web".to_string()],
                        "Be thorough.".to_string(),
                    )
                    .unwrap(),
                ),
            ]))),
        });

        let (rig_log, _rig_events) = MockRigLogPort::new();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(MockAgentRunner::default()),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo.clone(),
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        let knot1 = build_profile_knot("k1", "detailed");
        let knot2 = build_profile_knot("k2", "detailed");

        let (config1, timeout1, _profile1) =
            use_case.resolve_agent_config(&knot1).unwrap();
        let (config2, timeout2, _profile2) =
            use_case.resolve_agent_config(&knot2).unwrap();

        // Both should resolve to the same profile values
        // Neither profile has a timeout set
        assert_eq!(timeout1, None);
        assert_eq!(timeout2, None);
        assert_eq!(config1.provider, "anthropic");
        assert_eq!(config1.model, "claude-sonnet-4-20250514");
        assert_eq!(config2.provider, "anthropic");
        assert_eq!(config2.model, "claude-sonnet-4-20250514");
        assert_eq!(config1.tools, vec!["fs", "web"]);
        assert_eq!(config2.tools, vec!["fs", "web"]);
    }

    /// Dynamic profile pickup: adding a profile to the repository
    /// mid-lifecycle makes it available to knots on next resolution.
    #[test]
    fn resolve_agent_config_dynamic_profile_pickup() {
        let store = LoomStore::new();
        let profile_repo = Arc::new(MockProfileRepository::default());

        let (rig_log, _rig_events) = MockRigLogPort::new();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(MockAgentRunner::default()),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo.clone(),
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        // Profile doesn't exist yet — should error
        let profile_knot = build_profile_knot("k1", "new-profile");
        let result = use_case.resolve_agent_config(&profile_knot);
        assert!(result.is_err());

        // Add the profile to the repository (simulates file created on disk)
        let profile = AgentProfile::with_tools(
            "new-profile".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            vec!["fs".to_string()],
            "You are new.".to_string(),
        )
        .unwrap();
        profile_repo
            .profiles
            .lock()
            .unwrap()
            .insert("new-profile".to_string(), profile);

        // Now the same knot should resolve successfully
        let (config, profile_timeout, _profile) =
            use_case.resolve_agent_config(&profile_knot).unwrap();
        assert_eq!(config.provider, "openai");
        // Profile has no timeout set
        assert_eq!(profile_timeout, None);
        assert_eq!(config.model, "gpt-4o");
        assert_eq!(config.tools, vec!["fs"]);
    }

/// Profile persona does NOT flow into `build_cli_args`.
    ///
    /// Plan 103 INVERTED CONTRACT: the profile persona is a standing
    /// instruction — it rides the SYSTEM prompt
    /// (`--append-system-prompt`, composed with the instruction blocks
    /// by the adapter at spawn; see the adapter flag-delivery tests),
    /// never the user-space stdin. `build_cli_args` itself carries
    /// neither the persona nor the replacing `--system-prompt` flag —
    /// the profile prompt is a separate `ExecutionContext` field
    /// resolved here, not CLI wiring.
    #[test]
    fn profile_ref_cli_args_no_system_prompt_flag() {
        let store = LoomStore::new();
        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([(
                "reviewer".to_string(),
                AgentProfile::new(
                    "reviewer".to_string(),
                    "openai".to_string(),
                    "gpt-4o".to_string(),
                    "You are a careful reviewer. Be precise and concise.".to_string(),
                )
                .unwrap(),
            )]))),
        });

        let (rig_log, _rig_events) = MockRigLogPort::new();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(MockAgentRunner::default()),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo.clone(),
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        let profile_knot = build_profile_knot("k1", "reviewer");
        let (config, _profile_timeout, _profile) =
            use_case.resolve_agent_config(&profile_knot).unwrap();
        let args = config.build_cli_args();

        // CLI args carry neither the replacing --system-prompt flag nor
        // the persona text itself (the persona is composed into the
        // system prompt by the adapter, plan 103).
        assert!(
            !args.contains(&"--system-prompt".to_string()),
            "CLI args should NOT contain --system-prompt"
        );
        assert!(
            !args.iter().any(|a| a.contains("careful reviewer")),
            "persona text must not ride build_cli_args"
        );
        // Should have the model arg
        let model_index = args.iter().position(|a| a == "--model").expect("--model flag missing");
        assert_eq!(args[model_index + 1], "gpt-4o");
    }

}

// ── Phase 6: Timeout Handling Tests ───────────────────────────────

#[cfg(test)]
mod execution_test_shared {
    use super::*;
    use crate::domain::events::RigLogEvent;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use super::super::test_fixtures::{
        build_knot_with_profile, build_loom, default_profile,
        MockAgentRunner, MockEventDispatcher, MockGitVersioningPort,
        MockLoomLogPort, MockModelRegistry, MockProfileRepository,
        MockRigLogPort, MockStrandFileChecker, TrackingTieOffSink,
    };

    /// Re-export build_knot with profile parameter for execution tests.
    pub fn build_knot(id: impl Into<String>, profile: &str) -> crate::domain::entities::Knot {
        build_knot_with_profile(id, profile)
    }

    /// Build the ProcessStrand use case with all mocks.
    #[allow(clippy::type_complexity)]
    pub fn build_process_strand(
        loom: Loom,
        agent_runner: Arc<MockAgentRunner>,
    ) -> (
        ProcessStrand,
        Arc<Mutex<Vec<LoomEvent>>>,
        Arc<Mutex<Vec<TieOff>>>,
        Arc<Mutex<Vec<RigLogEvent>>>,
        Arc<Mutex<HashMap<String, String>>>,
        Arc<MockAgentRunner>,
    ) {
        let store = LoomStore::new();
        store.register(loom);

        let (log_port, log_events) = MockLoomLogPort::new();
        let (tie_off_sink, tie_off_appends, tie_off_content) =
            TrackingTieOffSink::new();
        let (rig_log, rig_events) = MockRigLogPort::new();

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let runner_for_use_case = agent_runner.clone();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(log_port),
            runner_for_use_case as Arc<dyn AgentRunner>,
            Arc::new(tie_off_sink),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        (
            use_case,
            log_events,
            tie_off_appends,
            rig_events,
            tie_off_content,
            agent_runner,
        )
    }
}

// ── Execution: happy-path and error handling ──────────────────────────

#[cfg(test)]
mod execution_tests {
    use super::execution_test_shared::{build_knot, build_process_strand};
    use super::*;
    use crate::application::ports::{
        AgentInvocationMetadata, AgentOutput, CompactionRecord,
    };
    use crate::domain::entities::{KnotId, TieOffStatus};
    use crate::domain::events::RigLogEvent;
    use std::sync::Arc;
    use tempfile::TempDir;

    #[allow(unused_imports)]
    use super::super::test_fixtures::{
        build_loom, MockAgentRunner,
    };

    /// Plan 079: terminal context-overflow error (adapter fail-fast).
    fn err_context_limit(sid: &str) -> PortError {
        PortError::ContextLimitReached {
            message: "session context cannot fit the model window even after compaction".to_string(),
            session_id: Some(sid.to_string()),
        }
    }

    /// Plan 079: successful output carrying compaction records.
    fn ok_output_with_compactions(
        stdout: &str,
        sid: &str,
        compactions: Vec<CompactionRecord>,
    ) -> AgentOutput {
        AgentOutput {
            stdout: stdout.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some(sid.to_string()),
                token_usage: None,
                compactions,
                compaction_starts: vec![],
            wrap_up: None,
            }),
        }
    }

    /// On `PortError::Timeout`:
    /// - loom-log receives `KnotProcessing`, `KnotFailed`, `StrandProcessed`
    /// - rig-log receives `TimeoutExceeded`
    /// - tie-off is NOT appended (preserved unchanged)
    #[test]
    fn process_strand_timeout_skip_tieoff_write_rig_log() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let timeout_err = PortError::Timeout {
            message: "session exceeded 60s".to_string(),
            session_id: None,
        };
        let runner = Arc::new(MockAgentRunner::new(Err(timeout_err)));

        let (use_case, log_events, tie_off_appends, rig_events,
            _content, _runner) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);

        // execute() always returns Ok (errors are logged, not propagated)
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, KnotFailed, StrandProcessed
        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 3, "should have 3 loom-log events");
        match &events[0] {
            LoomEvent::KnotProcessing { knot_id, .. } => {
                assert_eq!(knot_id.0, "k1");
            }
            other => panic!("expected KnotProcessing, got {other:?}"),
        }
        match &events[1] {
            LoomEvent::KnotFailed { knot_id, error, .. } => {
                assert_eq!(knot_id.0, "k1");
                assert!(error.contains("timeout"));
            }
            other => panic!("expected KnotFailed, got {other:?}"),
        }
        match &events[2] {
            LoomEvent::StrandProcessed { error, .. } => {
                assert!(error.is_some(), "error should be present");
                assert!(error.as_ref().unwrap().contains("timeout"));
            }
            other => panic!("expected StrandProcessed, got {other:?}"),
        }

        // Rig-log: TimeoutExceeded
        let rig = rig_events.lock().unwrap();
        assert_eq!(rig.len(), 1, "should have 1 rig-log event");
        match &rig[0] {
            RigLogEvent::TimeoutExceeded {
                loom_id,
                knot_id,
                error,
                ..
            } => {
                assert_eq!(loom_id.0, "test-loom");
                assert_eq!(knot_id.0, "k1");
                assert!(error.contains("timeout"));
            }
            other => panic!("expected TimeoutExceeded, got {other:?}"),
        }

        // Tie-off: NO append (unchanged)
        let appends = tie_off_appends.lock().unwrap();
        assert!(
            appends.is_empty(),
            "tie-off should NOT be appended on timeout"
        );
    }

    /// On non-timeout error (e.g., AgentExecutionFailed):
    /// - loom-log receives `KnotProcessing`, `KnotFailed`, `StrandProcessed`
    /// - rig-log does NOT receive any event
    /// - tie-off IS appended with error content (existing behaviour preserved)
    #[test]
    fn process_strand_non_timeout_error_writes_tieoff() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let err = PortError::AgentExecutionFailed {
            message: "crash".to_string(),
            session_id: None,
        };
        let runner = Arc::new(MockAgentRunner::new(Err(err)));

        let (use_case, log_events, tie_off_appends, rig_events,
            _content, _runner) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, KnotFailed, StrandProcessed
        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 3);
        match &events[1] {
            LoomEvent::KnotFailed { error, .. } => {
                assert!(error.contains("crash"));
            }
            other => panic!("expected KnotFailed, got {other:?}"),
        }

        // Rig-log: NO event (only timeout writes to rig-log)
        let rig = rig_events.lock().unwrap();
        assert!(
            rig.is_empty(),
            "rig-log should NOT receive event for non-timeout errors"
        );

        // Tie-off: IS appended with error content
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "tie-off should be appended");
        let appended = &appends[0];
        assert_eq!(appended.status, TieOffStatus::Failed);
        assert!(
            appended.content.contains("Processing failed"),
            "tie-off content should contain error: {}", appended.content
        );
        assert!(
            appended.content.contains("crash"),
            "tie-off content should contain error detail: {}",
            appended.content,
        );
    }

    /// On successful execution:
    /// - loom-log receives `KnotProcessing`, `KnotCompleted`, `StrandProcessed`
    /// - rig-log receives NO events
    /// - tie-off IS appended with agent output
    #[test]
    fn process_strand_success_no_rig_log() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let output = Ok(AgentOutput {
            stdout: "agent output".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, log_events, tie_off_appends, rig_events,
            _content, _runner) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, KnotCompleted, StrandProcessed
        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 3);
        match &events[1] {
            LoomEvent::KnotCompleted { .. } => {}
            other => panic!("expected KnotCompleted, got {other:?}"),
        }

        // Rig-log: NO events
        let rig = rig_events.lock().unwrap();
        assert!(rig.is_empty(), "rig-log should be empty on success");

        // Tie-off: IS appended
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1);
        assert_eq!(appends[0].status, TieOffStatus::Produced);
        assert_eq!(appends[0].content, "agent output");
    }

    /// Plan 077: an abrupt turn-end — the agent exits 0 with an empty
    /// final response — is a *failure*, not a timeout:
    /// - loom-log receives `KnotProcessing`, `KnotEmptyResponse`,
    ///   `KnotFailed`, `StrandProcessed` (error carries "no final
    ///   response", not "timeout")
    /// - rig-log receives NO events (no `TimeoutExceeded`)
    /// - tie-off IS appended with `Failed` status and "no final
    ///   response" content
    ///
    /// Plan 078 update: with a session ID the call now retries (see
    /// `process_strand_empty_response_resumed_success`); this test is
    /// the no-session-ID reproduction where the 077 terminal failure
    /// stands (single attempt, no `SessionResumed`).
    #[test]
    fn process_strand_empty_response_writes_failed_tieoff_no_rig_log() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let output = Ok(AgentOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, log_events, tie_off_appends, rig_events,
            _content, _runner) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);

        // execute() always returns Ok (errors are logged, not propagated)
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, KnotEmptyResponse, KnotFailed,
        // StrandProcessed
        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 4, "should have 4 loom-log events");
        match &events[0] {
            LoomEvent::KnotProcessing { knot_id, .. } => {
                assert_eq!(knot_id.0, "k1");
            }
            other => panic!("expected KnotProcessing, got {other:?}"),
        }
        match &events[1] {
            LoomEvent::KnotEmptyResponse { attempt, .. } => {
                assert_eq!(*attempt, 1);
            }
            other => panic!("expected KnotEmptyResponse, got {other:?}"),
        }
        match &events[2] {
            LoomEvent::KnotFailed { knot_id, error, .. } => {
                assert_eq!(knot_id.0, "k1");
                assert!(
                    error.contains("no final response"),
                    "error should contain 'no final response', got: {error}"
                );
                assert!(
                    !error.contains("timeout"),
                    "error should not be classified as a timeout: {error}"
                );
            }
            other => panic!("expected KnotFailed, got {other:?}"),
        }
        match &events[3] {
            LoomEvent::StrandProcessed { error, .. } => {
                assert!(error.is_some(), "error should be present");
                let err = error.as_ref().unwrap();
                assert!(
                    err.contains("no final response"),
                    "error should contain 'no final response', got: {err}"
                );
                assert!(
                    !err.contains("timeout"),
                    "error should not be classified as a timeout: {err}"
                );
            }
            other => panic!("expected StrandProcessed, got {other:?}"),
        }

        // Rig-log: NO events (an empty response is not a timeout)
        let rig = rig_events.lock().unwrap();
        assert!(
            rig.is_empty(),
            "rig-log should be empty for an empty response (not a timeout)"
        );

        // Tie-off: IS appended with failed status
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "tie-off should be appended");
        assert_eq!(appends[0].status, TieOffStatus::Failed);
        assert!(
            appends[0].content.contains("no final response"),
            "tie-off content should contain 'no final response': {}",
            appends[0].content
        );
    }

    /// Plan 078: an abrupt turn-end (empty response, session ID
    /// captured) re-enters the session; the nudged response is the
    /// tie-off, transparent to the outer flow:
    /// - loom-log receives `KnotProcessing`, `KnotEmptyResponse`,
    ///   `SessionResumed`, `KnotCompleted`, `StrandProcessed` (no
    ///   `KnotFailed`)
    /// - rig-log receives NO events (not a timeout)
    /// - tie-off IS appended `Produced` with the resumed content
    #[test]
    fn process_strand_empty_response_resumed_success() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let empty_output = Ok(AgentOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-abc".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        });
        let final_output = Ok(AgentOutput {
            stdout: "final".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-abc".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        });
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![
            empty_output,
            final_output,
        ]));

        let (use_case, log_events, tie_off_appends, rig_events,
            _content, _runner) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        // Zero retry delay for fast test execution
        unsafe { std::env::set_var("KNOT_RETRY_DELAY_MS", "0"); }
        let result = use_case.execute(event);
        unsafe { std::env::remove_var("KNOT_RETRY_DELAY_MS"); }
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, KnotEmptyResponse, SessionResumed,
        // KnotCompleted, StrandProcessed
        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 5, "should have 5 loom-log events");
        match &events[0] {
            LoomEvent::KnotProcessing { knot_id, .. } => {
                assert_eq!(knot_id.0, "k1");
            }
            other => panic!("expected KnotProcessing, got {other:?}"),
        }
        match &events[1] {
            LoomEvent::KnotEmptyResponse { attempt, .. } => {
                assert_eq!(*attempt, 1);
            }
            other => panic!("expected KnotEmptyResponse, got {other:?}"),
        }
        match &events[2] {
            LoomEvent::SessionResumed { attempt, .. } => {
                assert_eq!(*attempt, 1);
            }
            other => panic!("expected SessionResumed, got {other:?}"),
        }
        match &events[3] {
            LoomEvent::KnotCompleted { .. } => {}
            other => panic!("expected KnotCompleted, got {other:?}"),
        }
        match &events[4] {
            LoomEvent::StrandProcessed { error, .. } => {
                assert!(error.is_none(), "no error on success");
            }
            other => panic!("expected StrandProcessed, got {other:?}"),
        }
        assert!(
            !events.iter().any(|e| matches!(e, LoomEvent::KnotFailed { .. })),
            "should NOT have KnotFailed after successful nudge"
        );

        // Rig-log: NO events (an empty response is not a timeout)
        let rig = rig_events.lock().unwrap();
        assert!(
            rig.is_empty(),
            "rig-log should be empty on successful nudge"
        );

        // Tie-off: appended with the resumed (final) content
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "tie-off should be appended");
        assert_eq!(appends[0].status, TieOffStatus::Produced);
        assert_eq!(appends[0].content, "final");
    }

    /// Plan 079: a terminal context overflow fails the strand
    /// **immediately** — no retry clock-up:
    /// - loom-log receives `KnotProcessing`, `KnotFailed` (error carries
    ///   "context limit reached"), `StrandProcessed` — no
    ///   `SessionResumed`, no `KnotEmptyResponse`
    /// - rig-log receives NO event (no deadline was exceeded — the same
    ///   class as plan 077)
    /// - tie-off IS appended with `Failed` status and the context-limit
    ///   error
    #[test]
    fn process_strand_terminal_overflow_failed_tieoff() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![
            Err(err_context_limit("sess-ctx")),
        ]));

        let (use_case, log_events, tie_off_appends, rig_events,
            _content, _runner) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        // Zero retry delay (defensive — the error must not trigger a
        // retry).
        unsafe { std::env::set_var("KNOT_RETRY_DELAY_MS", "0"); }
        let result = use_case.execute(event);
        unsafe { std::env::remove_var("KNOT_RETRY_DELAY_MS"); }
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, KnotFailed, StrandProcessed
        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 3, "should have 3 loom-log events");
        match &events[0] {
            LoomEvent::KnotProcessing { knot_id, .. } => {
                assert_eq!(knot_id.0, "k1");
            }
            other => panic!("expected KnotProcessing, got {other:?}"),
        }
        match &events[1] {
            LoomEvent::KnotFailed { knot_id, error, .. } => {
                assert_eq!(knot_id.0, "k1");
                assert!(
                    error.contains("context limit reached"),
                    "error should contain 'context limit reached', got: {error}"
                );
                assert!(
                    !error.contains("timeout"),
                    "a terminal overflow is not a timeout: {error}"
                );
            }
            other => panic!("expected KnotFailed, got {other:?}"),
        }
        match &events[2] {
            LoomEvent::StrandProcessed { error, .. } => {
                assert!(error.is_some(), "error should be present");
                assert!(
                    error
                        .as_ref()
                        .unwrap()
                        .contains("context limit reached"),
                    "StrandProcessed error should carry the context-limit failure, got: {:?}",
                    error
                );
            }
            other => panic!("expected StrandProcessed, got {other:?}"),
        }
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, LoomEvent::SessionResumed { .. })),
            "no SessionResumed for a non-resumable terminal overflow"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, LoomEvent::KnotEmptyResponse { .. })),
            "no KnotEmptyResponse for a terminal overflow"
        );

        // Rig-log: empty (no deadline was exceeded)
        let rig = rig_events.lock().unwrap();
        assert!(
            rig.is_empty(),
            "rig-log should be empty for a terminal overflow (not a timeout), got: {rig:?}"
        );

        // Tie-off: appended with Failed status
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "tie-off should be appended");
        assert_eq!(appends[0].status, TieOffStatus::Failed);
        assert!(
            appends[0].content.contains("context limit reached"),
            "tie-off content should contain the context-limit error: {}",
            appends[0].content
        );
    }

    /// Plan 079: a successful compaction observed during a successful
    /// strand is visible in the loom-log: `ContextCompacted { attempt: 1 }`
    /// alongside `KnotCompleted`; the tie-off is appended `Produced`.
    #[test]
    fn process_strand_compaction_visible_on_success() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let output = Ok(ok_output_with_compactions(
            "done",
            "sess-compact",
            vec![CompactionRecord {
                reason: "overflow".to_string(),
                tokens_before: Some(150000),
                will_retry: true,
                error: None,
                aborted: false,
            }],
        ));
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![output]));

        let (use_case, log_events, tie_off_appends, rig_events,
            _content, _runner) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, CompactionStarted, ContextCompacted,
        // KnotCompleted, StrandProcessed (plan 088: compaction events are
        // observed live — the span start precedes the end).
        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 5, "should have 5 loom-log events");
        assert!(
            events.iter().any(|e| matches!(
                e,
                LoomEvent::CompactionStarted { attempt, reason, .. } if *attempt == 1 && reason == "overflow"
            )),
            "loom-log should contain CompactionStarted {{ attempt: 1, reason: overflow }}: {events:?}"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                LoomEvent::ContextCompacted { attempt, .. } if *attempt == 1
            )),
            "loom-log should contain ContextCompacted {{ attempt: 1 }}: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, LoomEvent::KnotCompleted { .. })),
            "loom-log should contain KnotCompleted: {events:?}"
        );

        // Rig-log: empty
        let rig = rig_events.lock().unwrap();
        assert!(rig.is_empty(), "rig-log should be empty on success");

        // Tie-off: appended Produced with the agent output
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1);
        assert_eq!(appends[0].status, TieOffStatus::Produced);
        assert_eq!(appends[0].content, "done");
    }

    // ── Plan 081: inactivity kill + restart with the blocking-call note ──

    /// Plan 081: build an inactivity error with the given session ID.
    fn err_inactivity(sid: Option<&str>) -> PortError {
        PortError::AgentInactivity {
            message: "no output for 300s (inactivity window 300s) (mock, strand: strand.md)".to_string(),
            silent_secs: 300,
            window_secs: 300,
            blocked_call: None,
            session_id: sid.map(str::to_string),
        }
    }

    /// Plan 081: successful output with a session ID.
    fn ok_output_with_sid(stdout: &str, sid: &str) -> AgentOutput {
        AgentOutput {
            stdout: stdout.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some(sid.to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        }
    }

    /// Plan 081: an inactivity kill followed by a successful retry is
    /// transparent to the strand:
    /// - loom-log: `KnotProcessing`, `AgentInactivity { attempt: 1 }`,
    ///   `SessionResumed { attempt: 1 }`, `KnotCompleted`,
    ///   `StrandProcessed` (no error); no `KnotFailed`
    /// - rig-log: empty (the stall recovered)
    /// - tie-off: appended `Produced` with the retry's final output
    #[test]
    fn process_strand_inactivity_resumed_success() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![
            Err(err_inactivity(Some("sess-inact"))),
            Ok(ok_output_with_sid("final", "sess-inact")),
        ]));

        let (use_case, log_events, tie_off_appends, rig_events,
            _content, _runner) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        // Zero retry delay (one retry is expected in this test).
        unsafe { std::env::set_var("KNOT_RETRY_DELAY_MS", "0"); }
        let result = use_case.execute(event);
        unsafe { std::env::remove_var("KNOT_RETRY_DELAY_MS"); }
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, AgentInactivity, SessionResumed,
        // KnotCompleted, StrandProcessed
        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 5, "should have 5 loom-log events: {events:?}");
        match &events[0] {
            LoomEvent::KnotProcessing { knot_id, .. } => {
                assert_eq!(knot_id.0, "k1");
            }
            other => panic!("expected KnotProcessing, got {other:?}"),
        }
        match &events[1] {
            LoomEvent::AgentInactivity { attempt, session_id, .. } => {
                assert_eq!(*attempt, 1);
                assert_eq!(session_id, "sess-inact");
            }
            other => panic!("expected AgentInactivity, got {other:?}"),
        }
        match &events[2] {
            LoomEvent::SessionResumed { attempt, session_id, .. } => {
                assert_eq!(*attempt, 1);
                assert_eq!(session_id, "sess-inact");
            }
            other => panic!("expected SessionResumed, got {other:?}"),
        }
        match &events[3] {
            LoomEvent::KnotCompleted { .. } => {}
            other => panic!("expected KnotCompleted, got {other:?}"),
        }
        match &events[4] {
            LoomEvent::StrandProcessed { error, .. } => {
                assert!(error.is_none(), "error should be absent on success");
            }
            other => panic!("expected StrandProcessed, got {other:?}"),
        }

        // Rig-log: empty (the stall recovered — no deadline terminal)
        let rig = rig_events.lock().unwrap();
        assert!(
            rig.is_empty(),
            "rig-log should be empty when the retry succeeds: {rig:?}"
        );

        // Tie-off: appended Produced with the retry's final output
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "tie-off should be appended");
        assert_eq!(appends[0].status, TieOffStatus::Produced);
        assert!(
            appends[0].content.contains("final"),
            "tie-off should contain the final output: {}",
            appends[0].content
        );
    }

    /// Plan 081: when every attempt is an inactivity kill, the retries
    /// exhaust and a deadline DID fire (`TimeoutSkipped`):
    /// - **no** tie-off write (the tie-off is agent output; a stalled
    ///   session produced no final response) — prior content intact
    /// - rig-log: `TimeoutExceeded` whose error carries the inactivity
    ///   cause
    /// - loom-log: 11 × `AgentInactivity` + 10 × `SessionResumed`,
    ///   `KnotFailed`, `StrandProcessed { error: Some(..) }`
    #[test]
    fn process_strand_inactivity_exhausted_preserves_tieoff() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        // 11 inactivity kills: 1 initial + 10 retries (MAX_RETRIES).
        let responses: Vec<Result<AgentOutput, PortError>> = (0..11)
            .map(|_| Err(err_inactivity(Some("sess-inact"))))
            .collect();
        let runner = Arc::new(MockAgentRunner::new_sequence(responses));

        let (use_case, log_events, tie_off_appends, rig_events,
            _content, _runner) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        unsafe { std::env::set_var("KNOT_RETRY_DELAY_MS", "0"); }
        let result = use_case.execute(event);
        unsafe { std::env::remove_var("KNOT_RETRY_DELAY_MS"); }
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, 11 × AgentInactivity, 10 ×
        // SessionResumed, KnotFailed, StrandProcessed
        let events = log_events.lock().unwrap();
        let inactivity_count = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::AgentInactivity { .. }))
            .count();
        let resumed_count = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::SessionResumed { .. }))
            .count();
        assert_eq!(
            inactivity_count, 11,
            "expected 11 AgentInactivity events: {events:?}"
        );
        assert_eq!(
            resumed_count, 10,
            "expected 10 SessionResumed events: {events:?}"
        );
        let failed = events
            .iter()
            .find_map(|e| {
                if let LoomEvent::KnotFailed { error, .. } = e {
                    Some(error.clone())
                } else {
                    None
                }
            })
            .expect("KnotFailed should be logged on exhaustion");
        assert!(
            failed.contains("inactivity"),
            "KnotFailed should carry the inactivity cause: {failed}"
        );
        let processed_error = events
            .iter()
            .find_map(|e| {
                if let LoomEvent::StrandProcessed { error, .. } = e {
                    Some(error.clone())
                } else {
                    None
                }
            })
            .expect("StrandProcessed should be logged");
        assert!(
            processed_error.as_ref().is_some_and(|e| e.contains("inactivity")),
            "StrandProcessed error should carry the inactivity cause: {:?}",
            processed_error
        );

        // Rig-log: TimeoutExceeded carrying the inactivity cause
        let rig = rig_events.lock().unwrap();
        assert_eq!(rig.len(), 1, "should have 1 rig-log event: {rig:?}");
        match &rig[0] {
            RigLogEvent::TimeoutExceeded { error, .. } => {
                assert!(
                    error.contains("inactivity"),
                    "TimeoutExceeded should carry the inactivity cause: {error}"
                );
            }
            other => panic!("expected TimeoutExceeded, got {other:?}"),
        }

        // Tie-off: NO append (preserved unchanged — TimeoutSkipped)
        let appends = tie_off_appends.lock().unwrap();
        assert!(
            appends.is_empty(),
            "tie-off should NOT be appended on exhausted inactivity"
        );
    }
}

// ── Execution: deleted event context extraction ───────────────────────

#[cfg(test)]
mod execution_deleted_tests {
    use super::execution_test_shared::{build_knot, build_process_strand};
    use super::*;
    use crate::application::ports::AgentOutput;
    use crate::domain::entities::KnotId;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tempfile::TempDir;

    #[allow(unused_imports)]
    use super::super::test_fixtures::{
        build_loom, MockAgentRunner,
    };

    /// For Deleted events, `@{strand_path}` must NOT appear in CLI args
    /// because the file no longer exists.
    #[test]
    fn process_strand_deleted_skips_at_file_arg() {
        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _rig_events,
            _content, captured) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Deleted {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(PathBuf::from("input/strand.md")),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let ctx = captured.get_captured_ctx().expect("ctx should be captured");
        let has_at_ref = ctx.agent_config.extra_args.iter().any(|arg| arg.starts_with('@'));
        assert!(
            !has_at_ref,
            "Deleted events must NOT contain @file reference in cli_args: {:?}",
            ctx.agent_config.extra_args,
        );
    }

    /// For Deleted events, the prompt must contain the deletion notice.
    #[test]
    fn process_strand_deleted_injects_deletion_notice() {
        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _rig_events,
            _content, captured) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Deleted {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(PathBuf::from("input/strand.md")),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let ctx = captured.get_captured_ctx().expect("ctx should be captured");
        assert!(
            ctx.prompt.contains("This file was deleted"),
            "prompt should contain deletion notice: {}",
            ctx.prompt,
        );
        assert!(
            ctx.prompt
                .contains("git history to help understand the file scope"),
            "prompt should contain git history hint: {}",
            ctx.prompt,
        );
    }

    /// For Deleted events with previous tie-off entries, the prompt
    /// must include the scoped strand history.
    #[test]
    fn process_strand_deleted_includes_strand_history() {
        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, tie_off_appends, _rig_events,
            tie_off_content, captured) =
            build_process_strand(loom, runner);

        // Pre-populate the tie-off sink with history.
        // Plan 099: the history lives in the unified log — the same
        // path compute_tie_off_path now returns for every knot. The
        // sections carry the new structured header format.
        {
            let mut content = tie_off_content.lock().unwrap();
            content.insert(
                "/tie-offs/rig/tie-offs.log".to_string(),
                concat!(
                    "## knot=review event=Created strand=input/strand.md \
                     timestamp=2026-06-05T10:00:00Z\n",
                    "Initial review content\n",
                    "---\n",
                    "## knot=review event=Modified strand=input/strand.md \
                     timestamp=2026-06-05T11:00:00Z\n",
                    "Updated review content",
                )
                .to_string(),
            );
        }

        let event = StrandEvent::Deleted {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(PathBuf::from("input/strand.md")),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let ctx = captured.get_captured_ctx().expect("ctx should be captured");
        // Should contain deletion notice
        assert!(
            ctx.prompt.contains("This file was deleted"),
            "prompt should contain deletion notice",
        );
        // Should contain strand history
        assert!(
            ctx.prompt.contains("Previous processing history"),
            "prompt should contain history header",
        );
        assert!(
            ctx.prompt.contains("## review triggered by Created input/strand.md"),
            "prompt should contain first entry header",
        );
        assert!(
            ctx.prompt.contains("Initial review content"),
            "prompt should contain first entry body",
        );
        assert!(
            ctx.prompt.contains("## review triggered by Modified input/strand.md"),
            "prompt should contain second entry header",
        );
        assert!(
            ctx.prompt.contains("Updated review content"),
            "prompt should contain second entry body",
        );

        // Verify no @file reference
        let has_at_ref = ctx.agent_config.extra_args.iter().any(|arg| arg.starts_with('@'));
        assert!(
            !has_at_ref,
            "Deleted events must NOT contain @file reference",
        );

        // Verify tie-off was written
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "tie-off should be appended");
    }

    /// Regression guard: Created events must still use `@{strand_path}`
    /// in CLI args (unchanged behaviour).
    #[test]
    fn process_strand_created_still_uses_at_file() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _rig_events,
            _content, captured) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let ctx = captured.get_captured_ctx().expect("ctx should be captured");
        let has_at_ref = ctx.agent_config.extra_args.iter().any(|arg| {
            arg.starts_with('@') && arg.contains("strand.md")
        });
        assert!(
            has_at_ref,
            "Created events MUST contain @file reference in cli_args: {:?}",
            ctx.agent_config.extra_args,
        );
        // Prompt should NOT contain deletion notice for Created events
        assert!(
            !ctx.prompt.contains("This file was deleted"),
            "Created events must NOT contain deletion notice",
        );
    }

    /// When no previous tie-off entries exist for the strand, only the
    /// deletion notice is injected (no history section).
    #[test]
    fn process_strand_deleted_no_history_injects_notice_only() {
        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _rig_events,
            tie_off_content, captured) =
            build_process_strand(loom, runner);

        // Tie-off content is empty (no previous entries)
        {
            let content = tie_off_content.lock().unwrap();
            assert!(
                content.is_empty(),
                "tie-off content should be empty initially"
            );
        }

        let event = StrandEvent::Deleted {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(PathBuf::from("input/strand.md")),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let ctx = captured.get_captured_ctx().expect("ctx should be captured");
        // Should contain deletion notice
        assert!(
            ctx.prompt.contains("This file was deleted"),
            "prompt should contain deletion notice",
        );
        // Should NOT contain history section (no previous entries)
        assert!(
            !ctx.prompt.contains("Previous processing history"),
            "prompt should NOT contain history section when no entries exist",
        );
        // Should NOT contain @file reference
        let has_at_ref = ctx.agent_config.extra_args.iter().any(|arg| arg.starts_with('@'));
        assert!(
            !has_at_ref,
            "Deleted events must NOT contain @file reference",
        );
    }
}

// ── Execution: session resume (retry) ─────────────────────────────────

#[cfg(test)]
mod session_resume_tests {
    use super::execution_test_shared::{build_knot, build_process_strand};
    use super::*;
    use crate::application::ports::AgentOutput;
    use crate::domain::entities::{KnotId, TieOffStatus};
    use crate::domain::events::RigLogEvent;
    use std::sync::Arc;
    use tempfile::TempDir;

    #[allow(unused_imports)]
    use super::super::test_fixtures::{
        build_loom, MockAgentRunner,
    };

    /// ProcessStrand with mock runner that fails then succeeds:
    /// session-resume retry triggers, strand completes normally.
    /// Loom-log shows SessionResumed + KnotCompleted, no KnotFailed.
    #[test]
    fn process_strand_retry_transparent_success() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let timeout_err = PortError::Timeout {
            message: "timed out".to_string(),
            session_id: Some("sess-abc".to_string()),
        };
        let success_output = Ok(AgentOutput {
            stdout: "success after retry".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![
            Err(timeout_err),
            success_output,
        ]));

        let (use_case, log_events, tie_off_appends, rig_events,
            _content, _runner) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        // Zero retry delay for fast test execution
        unsafe { std::env::set_var("KNOT_RETRY_DELAY_MS", "0"); }
        let result = use_case.execute(event);
        unsafe { std::env::remove_var("KNOT_RETRY_DELAY_MS"); }
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, SessionResumed, KnotCompleted,
        // StrandProcessed
        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 4, "should have 4 loom-log events");
        match &events[0] {
            LoomEvent::KnotProcessing { .. } => {}
            other => panic!("expected KnotProcessing, got {other:?}"),
        }
        match &events[1] {
            LoomEvent::SessionResumed { attempt, .. } => {
                assert_eq!(*attempt, 1);
            }
            other => panic!("expected SessionResumed, got {other:?}"),
        }
        match &events[2] {
            LoomEvent::KnotCompleted { .. } => {}
            other => panic!("expected KnotCompleted, got {other:?}"),
        }
        // No KnotFailed in the log
        assert!(
            !events.iter().any(|e| matches!(e, LoomEvent::KnotFailed { .. })),
            "should NOT have KnotFailed after successful retry"
        );

        // Rig-log: empty (success, not a timeout)
        let rig = rig_events.lock().unwrap();
        assert!(
            rig.is_empty(),
            "rig-log should be empty on successful retry"
        );

        // Tie-off: appended with success content
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1);
        assert_eq!(appends[0].status, TieOffStatus::Produced);
        assert_eq!(appends[0].content, "success after retry");
    }

    /// ProcessStrand with mock runner that always fails:
    /// session-resume exhausts retries, strand marked failed.
    /// Loom-log shows multiple SessionResumed + KnotFailed.
    /// Rig-log shows TimeoutExceeded.
    #[test]
    fn process_strand_retry_exhausted_fails() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        // Enough failures for initial + 10 retries
        let responses: Vec<Result<AgentOutput, PortError>> = (0..20)
            .map(|_| {
                Err(PortError::Timeout {
                    message: "timed out".to_string(),
                    session_id: Some("sess-abc".to_string()),
                })
            })
            .collect();
        let runner = Arc::new(MockAgentRunner::new_sequence(responses));

        let (use_case, log_events, _tie_off_appends, rig_events,
            _content, _runner) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        // Zero retry delay for fast test execution (10 retries × 10s default = 100s)
        unsafe { std::env::set_var("KNOT_RETRY_DELAY_MS", "0"); }
        let result = use_case.execute(event);
        unsafe { std::env::remove_var("KNOT_RETRY_DELAY_MS"); }
        assert!(result.is_ok()); // execute() always returns Ok

        // Loom-log: KnotProcessing, 10x SessionResumed, KnotFailed,
        // StrandProcessed
        let events = log_events.lock().unwrap();
        // Count SessionResumed events
        let session_resumed_count = events.iter().filter(|e| {
            matches!(e, LoomEvent::SessionResumed { .. })
        }).count();
        assert_eq!(
            session_resumed_count,
            10,
            "should have 10 SessionResumed events (MAX_RETRIES)"
        );
        // KnotFailed present
        assert!(
            events.iter().any(|e| matches!(e, LoomEvent::KnotFailed { .. })),
            "should have KnotFailed after exhausted retries"
        );

        // Rig-log: TimeoutExceeded
        let rig = rig_events.lock().unwrap();
        assert_eq!(rig.len(), 1);
        match &rig[0] {
            RigLogEvent::TimeoutExceeded { .. } => {}
            other => panic!("expected TimeoutExceeded, got {other:?}"),
        }
    }

    /// ProcessStrand with stdio-style error (no session_id):
    /// session-resume does NOT retry, strand fails immediately.
    #[test]
    fn process_strand_no_retry_stdio() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        // Timeout with no session_id — simulates stdio adapter failure
        let timeout_err = PortError::Timeout {
            message: "timed out (no session)".to_string(),
            session_id: None,
        };
        let runner = Arc::new(MockAgentRunner::new(Err(timeout_err)));

        let (use_case, log_events, _tie_off_appends, rig_events,
            _content, _runner) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, KnotFailed, StrandProcessed
        // (NO SessionResumed since no session_id)
        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 3);
        assert!(
            !events.iter().any(|e| matches!(e, LoomEvent::SessionResumed { .. })),
            "should NOT have SessionResumed without session_id"
        );
        match &events[1] {
            LoomEvent::KnotFailed { error, .. } => {
                assert!(error.contains("no session"));
            }
            other => panic!("expected KnotFailed, got {other:?}"),
        }

        // Rig-log: TimeoutExceeded
        let rig = rig_events.lock().unwrap();
        assert_eq!(rig.len(), 1);
        match &rig[0] {
            RigLogEvent::TimeoutExceeded { .. } => {}
            other => panic!("expected TimeoutExceeded, got {other:?}"),
        }
    }
}

// ── Phase 7: Profile Timeout Resolution Tests ─────────────────────────

#[cfg(test)]
mod profile_timeout_tests {
    use super::*;
    use crate::domain::entities::KnotId;
    use crate::domain::value_objects::AgentProfile;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tempfile::TempDir;

    use super::super::test_fixtures::{
        build_knot_with_profile, build_loom, MockAgentRunner,
        MockGitVersioningPort, MockLoomLogPort, MockModelRegistry,
        MockProfileRepository, MockRigLogPort, MockEventDispatcher,
        MockStrandFileChecker, MockTieOffSink, TrackingAgentRunner,
    };

    fn build_knot(id: impl Into<String>, profile: &str) -> crate::domain::entities::Knot {
        build_knot_with_profile(id, profile)
    }

    // ── resolve_agent_config Timeout Tests ───────────────────────────

    /// `resolve_agent_config()` returns the profile's timeout
    /// converted to a Duration when the profile sets `timeout: Some(600)`.
    #[test]
    fn resolve_agent_config_returns_timeout_from_profile() {
        let store = LoomStore::new();
        let profile = AgentProfile::new(
            "slow".to_string(),
            "anthropic".to_string(),
            "claude-sonnet".to_string(),
            "You are thorough.".to_string(),
        )
        .unwrap()
        .with_timeout(Some(600));

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("slow".to_string(), profile),
            ]))),
        });

        let (rig_log, _rig_events) = MockRigLogPort::new();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(MockAgentRunner::default()),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo.clone(),
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        let knot = build_knot("k1", "slow");
        let (_config, timeout, _profile) =
            use_case.resolve_agent_config(&knot).unwrap();

        assert_eq!(timeout, Some(Duration::from_secs(600)));
    }

    /// `resolve_agent_config()` returns `None` timeout when the profile
    /// does not set a timeout (falls back to runner default).
    #[test]
    fn resolve_agent_config_returns_none_timeout_from_profile() {
        let store = LoomStore::new();
        let profile = AgentProfile::new(
            "fast".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "You are fast.".to_string(),
        )
        .unwrap();
        // No .with_timeout() — defaults to None

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), profile),
            ]))),
        });

        let (rig_log, _rig_events) = MockRigLogPort::new();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(MockAgentRunner::default()),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo.clone(),
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        let knot = build_knot("k1", "fast");
        let (_config, timeout, _profile) =
            use_case.resolve_agent_config(&knot).unwrap();

        assert_eq!(timeout, None);
    }

    // ── ProcessStrand execute() Timeout Tests ────────────────────────

    /// `ProcessStrand::execute` with a profile that has `timeout = Some(60)`
    /// passes `ExecutionContext.timeout = Some(Duration::from_secs(60))`.
    #[test]
    fn process_strand_execute_passes_profile_timeout_to_context() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let profile = AgentProfile::new(
            "timed".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "Timed review.".to_string(),
        )
        .unwrap()
        .with_timeout(Some(60));

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("timed".to_string(), profile),
            ]))),
        });

        let store = LoomStore::new();
        let loom = build_loom("test-loom", vec![build_knot("k1", "timed")]);
        store.register(loom);

        let (runner, captured_contexts) = TrackingAgentRunner::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();

        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(runner),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Verify the ExecutionContext received the profile's timeout
        let contexts = captured_contexts.lock().unwrap();
        assert_eq!(contexts.len(), 1, "should have called execute once");
        assert_eq!(
            contexts[0].timeout,
            Some(Duration::from_secs(60)),
            "ExecutionContext.timeout should be profile's timeout"
        );
    }

    /// `ProcessStrand::execute` with a profile that has `timeout = None`
    /// passes `ExecutionContext.timeout = None` (falls back to runner default).
    #[test]
    fn process_strand_execute_passes_none_timeout_to_context() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let profile = AgentProfile::new(
            "default".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "Default timeout.".to_string(),
        )
        .unwrap();
        // No .with_timeout() — defaults to None

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("default".to_string(), profile),
            ]))),
        });

        let store = LoomStore::new();
        let loom = build_loom("test-loom", vec![build_knot("k1", "default")]);
        store.register(loom);

        let (runner, captured_contexts) = TrackingAgentRunner::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();

        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(runner),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Verify the ExecutionContext received None timeout
        let contexts = captured_contexts.lock().unwrap();
        assert_eq!(contexts.len(), 1, "should have called execute once");
        assert_eq!(
            contexts[0].timeout,
            None,
            "ExecutionContext.timeout should be None (runner fallback)"
        );
    }
}

// ── Plan 087: Batch Total Execution Budget (Bound 2) Tests ──────
//
// The deque-timeout shape: a continuation's `budget-secs` is applied
// **directly** as the runner timeout (queue wait is exempt — it never
// erodes the budget), and a budget below `MIN_REMAINING_SECS` defers
// with a degenerate `Failed` tie-off + `BatchIncomplete (deadline)`
// instead of spawning a session. The compatibility shim keeps a
// pre-087 `batch-deadline-epoch`-only file working.

#[cfg(test)]
mod budget_tests {
    use super::*;
    use crate::application::usecases::test_fixtures::{
        build_knot_with_profile, build_loom, MockEventDispatcher,
        MockGitVersioningPort, MockLoomLogPort, MockModelRegistry,
        MockProfileRepository, MockRigLogPort, MockStrandFileChecker,
        TrackingAgentRunner, TrackingTieOffSink,
    };
    use crate::domain::entities::{KnotId, LoomId, TieOffStatus};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use tempfile::TempDir;

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    /// Build a `ProcessStrand` wired with a budgeted profile
    /// (`timeout: Some(1800)`), a tracking runner, and a tracking
    /// tie-off sink.
    #[allow(clippy::type_complexity)]
    fn build_budget_use_case() -> (
        ProcessStrand,
        Arc<Mutex<Vec<LoomEvent>>>,
        Arc<Mutex<Vec<TieOff>>>,
        Arc<Mutex<Vec<crate::application::ports::ExecutionContext>>>,
    ) {
        let profile = crate::domain::value_objects::AgentProfile::new(
            "budgeted".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "Budgeted.".to_string(),
        )
        .unwrap()
        .with_timeout(Some(1800));

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([(
                "budgeted".to_string(),
                profile,
            )]))),
        });

        let store = LoomStore::new();
        let loom = build_loom("test-loom", vec![build_knot_with_profile("k1", "budgeted")]);
        store.register(loom);

        let (log_port, log_events) = MockLoomLogPort::new();
        let (tie_off_sink, tie_off_appends, _tie_off_content) =
            TrackingTieOffSink::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();
        let (runner, captured_contexts) = TrackingAgentRunner::new();

        let use_case = ProcessStrand::new(
            store,
            Arc::new(log_port),
            Arc::new(runner) as Arc<dyn crate::application::ports::AgentRunner>,
            Arc::new(tie_off_sink),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );
        (use_case, log_events, tie_off_appends, captured_contexts)
    }

    fn continuation_strand(dir: &std::path::Path, front_matter: &str) -> std::path::PathBuf {
        let path = dir.join("event-20260101T000000-continuation.md");
        std::fs::write(
            &path,
            format!("---\n{front_matter}\n---\n\n## Handoff\nbody"),
        )
        .unwrap();
        path
    }

    fn created_event(path: std::path::PathBuf) -> StrandEvent {
        StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(path),
        }
    }

    /// A continuation with `budget-secs: 1200` gets a 1200s runner
    /// timeout **regardless of elapsed wall-clock** — the batch start is
    /// 24h stale and the queue wait was long, but the budget is applied
    /// in full (queue wait is exempt).
    #[test]
    fn continuation_budget_secs_applied_directly_as_runner_timeout() {
        let dir = TempDir::new().unwrap();
        let path = continuation_strand(
            dir.path(),
            &format!(
                "event-id: TasksIncomplete\ntarget-knot: k1\nbatch-start-epoch: {}\nbudget-secs: 1200\ncontinuations: 1",
                now_secs() - 86_400,
            ),
        );

        let (use_case, _log_events, _tie_offs, captured_contexts) =
            build_budget_use_case();

        let result = use_case.execute(created_event(path));
        assert!(result.is_ok(), "execution should succeed: {result:?}");

        let contexts = captured_contexts.lock().unwrap();
        assert_eq!(contexts.len(), 1, "exactly one session should be spawned");
        assert_eq!(
            contexts[0].timeout,
            Some(Duration::from_secs(1200)),
            "budget-secs must be applied directly as the runner timeout (queue wait exempt)"
        );
    }

    /// A continuation whose budget fell below `MIN_REMAINING_SECS` (5s)
    /// is a degenerate deferral: no session, a Knot-authored `Failed`
    /// tie-off, and `BatchIncomplete (reason: deadline)`.
    #[test]
    fn continuation_budget_below_min_remaining_defers() {
        let dir = TempDir::new().unwrap();
        let path = continuation_strand(
            dir.path(),
            &format!(
                "event-id: TasksIncomplete\ntarget-knot: k1\nbatch-start-epoch: {}\nbudget-secs: 3\ncontinuations: 1",
                now_secs() - 3600,
            ),
        );

        let (use_case, log_events, tie_off_appends, captured_contexts) =
            build_budget_use_case();

        let result = use_case.execute(created_event(path));
        assert!(result.is_ok(), "deferral should complete the strand: {result:?}");

        // No session spawned.
        assert!(
            captured_contexts.lock().unwrap().is_empty(),
            "a degenerate deferral must not spawn a session"
        );

        // BatchIncomplete (reason: deadline) recorded.
        let events = log_events.lock().unwrap();
        let batch_incomplete: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                LoomEvent::BatchIncomplete {
                    reason, continuations, ..
                } => Some((reason.clone(), *continuations)),
                _ => None,
            })
            .collect();
        assert_eq!(
            batch_incomplete,
            vec![("deadline".to_string(), 1)],
            "a degenerate deferral must record BatchIncomplete (deadline)"
        );

        // A Knot-authored Failed tie-off was written.
        let tie_offs = tie_off_appends.lock().unwrap();
        assert!(
            tie_offs
                .iter()
                .any(|t| t.status == TieOffStatus::Failed),
            "a degenerate deferral must write a Failed tie-off"
        );
    }

    /// Compatibility shim: a pre-087 continuation file carrying only
    /// `batch-deadline-epoch` still resolves a budget (deadline − now) and
    /// runs with a shrunken timeout — the 086 behaviour is preserved for
    /// one release.
    #[test]
    fn pre_087_deadline_only_file_still_resolves_budget() {
        let dir = TempDir::new().unwrap();
        let path = continuation_strand(
            dir.path(),
            &format!(
                "event-id: TasksIncomplete\ntarget-knot: k1\nbatch-deadline-epoch: {}\ncontinuations: 1",
                now_secs() + 1200,
            ),
        );

        let (use_case, _log_events, _tie_offs, captured_contexts) =
            build_budget_use_case();

        let result = use_case.execute(created_event(path));
        assert!(result.is_ok(), "execution should succeed: {result:?}");

        let contexts = captured_contexts.lock().unwrap();
        assert_eq!(contexts.len(), 1);
        let timeout = contexts[0].timeout;
        assert!(
            timeout.is_some() && timeout.unwrap().as_secs() >= 1195 && timeout.unwrap().as_secs() <= 1200,
            "the shim must derive the budget from deadline−now (got {timeout:?})"
        );
    }
}

// ── Plan 087: Suppression Ordering Tests (phase 2 / observability fix) ──
//
// When the max-continuations cap or an exhausted batch execution budget
// suppresses the self-continuation, `handle_success` records
// `BatchIncomplete` and **skips** the `LoomEvent::TasksIncomplete` +
// `[task-loop] handoff` line — so the log never claims a hop that did not
// happen (plan 087 phase 2). These are `execute()`-level tests mirroring
// the `budget_tests` seam.

#[cfg(test)]
mod suppression_ordering_tests {
    use super::*;
    use crate::application::ports::AgentOutput;
    use crate::application::usecases::test_fixtures::{
        build_knot_with_profile, build_loom, MockAgentRunner, MockEventDispatcher,
        MockGitVersioningPort, MockLoomLogPort, MockModelRegistry,
        MockProfileRepository, MockRigLogPort, MockStrandFileChecker, MockTieOffSink,
    };
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    /// Tie-off content declaring `TasksIncomplete occurred: true` (a
    /// handoff that would self-continue, were it not suppressed).
    const TI_TIE_OFF: &str = "Done 3 of 5 tasks.\n\n```markdown\n---\nevent: TasksIncomplete\noccurred: true\ntasks-done: 3\ntasks-remaining: 2\nnext-task-context: Resume at task 4.\n---\nChecklist at tasks/checklist.md.\n```\n";

    /// Build a `ProcessStrand` wired with a runner that returns the
    /// `TasksIncomplete occurred: true` tie-off, a profile with the given
    /// session timeout (seconds), and the given knot.
    fn build_use_case(
        profile: AgentProfile,
        knot: Knot,
        rig_dir: PathBuf,
    ) -> (ProcessStrand, Arc<Mutex<Vec<LoomEvent>>>) {
        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([("budgeted".to_string(), profile)]))),
        });
        let store = LoomStore::new();
        store.register(build_loom("test-loom", vec![knot]));

        let (log_port, log_events) = MockLoomLogPort::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();
        let runner = MockAgentRunner::new(Ok(AgentOutput {
            stdout: TI_TIE_OFF.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        }));

        let use_case = ProcessStrand::new(
            store,
            Arc::new(log_port),
            Arc::new(runner) as Arc<dyn AgentRunner>,
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            rig_dir,
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );
        (use_case, log_events)
    }

    fn created_event(path: PathBuf) -> StrandEvent {
        StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(path),
        }
    }

    fn budgeted_profile(timeout_secs: u64) -> AgentProfile {
        AgentProfile::new(
            "budgeted".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "Budgeted.".to_string(),
        )
        .unwrap()
        .with_timeout(Some(timeout_secs))
    }

    /// Cap suppression: a continuation already at `MAX_CONTINUATIONS`
    /// (next hop would exceed it) records `BatchIncomplete (caps)`, emits
    /// **no** `TasksIncomplete` loom event (no claimed hop), and writes
    /// **no continuation file** to the knot's inbox.
    #[test]
    fn cap_suppression_skips_tasks_incomplete_event() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        std::fs::create_dir_all(&rig_dir).unwrap();
        // An event-source knot so the continuation's inbox is a
        // deterministic absolute path we can assert is empty on
        // suppression (the "no continuation file" half of the check).
        let knot = Knot {
            id: KnotId("k1".to_string()),
            agent_profile_ref: "budgeted".to_string(),
            prompt_template: crate::domain::value_objects::PromptTemplate {
                instructions: "React to events.".to_string(),
            },
            git_versioned: true,
            strand_source: StrandSource::EventUri {
                producer_knot: "producer".to_string(),
                event_id: "SomeEvent".to_string(),
            },
            event_description: Some("When SomeEvent occurs.".to_string()),
            skills: Vec::new(),
        };
        let (use_case, log_events) =
            build_use_case(budgeted_profile(1800), knot, rig_dir.clone());

        // A continuation strand already at the cap (`continuations: 10`);
        // a generous budget so the cap — not the budget — is the reason.
        let path = dir.path().join("event-20260101T000000-continuation.md");
        std::fs::write(
            &path,
            "---\nevent-id: TasksIncomplete\ncontinuations: 10\nbudget-secs: 1200\n---\n\n## Handoff\nbody",
        )
        .unwrap();

        let result = use_case.execute(created_event(path));
        assert!(
            result.is_ok(),
            "a cap-suppressed hop should complete the strand: {result:?}"
        );

        let events = log_events.lock().unwrap();
        assert!(
            !events.iter().any(|e| matches!(e, LoomEvent::TasksIncomplete { .. })),
            "a cap-suppressed hop must not claim a TasksIncomplete handoff: {events:?}"
        );
        let caps: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                LoomEvent::BatchIncomplete { reason, continuations, .. }
                    if reason == "caps" =>
                {
                    Some(*continuations)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            caps,
            vec![10],
            "cap suppression must record BatchIncomplete (caps) with the incoming continuations"
        );

        // No continuation file was written to the event inbox — a
        // suppressed hop produces no durable continuation artifact.
        let inbox = crate::domain::knot_file::derive_runtime_root(&rig_dir)
            .join("test-loom")
            .join("SomeEvent");
        let has_continuation = std::fs::read_dir(&inbox)
            .map(|entries| {
                entries
                    .flatten()
                    .any(|e| e.file_name().to_string_lossy().ends_with("-continuation.md"))
            })
            .unwrap_or(false);
        assert!(
            !has_continuation,
            "a cap-suppressed hop must not write a continuation file to the inbox ({})",
            inbox.display()
        );
    }

    /// Budget-exhaustion suppression: a first handoff whose stamped
    /// remaining budget falls below `MIN_REMAINING_SECS` records
    /// `BatchIncomplete (deadline)` and emits **no** `TasksIncomplete`
    /// loom event.
    #[test]
    fn budget_exhaustion_suppression_skips_tasks_incomplete_event() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        std::fs::create_dir_all(&rig_dir).unwrap();
        let knot = build_knot_with_profile("k1", "budgeted");
        // A 3s profile timeout is below MIN_REMAINING_SECS (5s), so the
        // stamped budget (3 − execution_secs) is always < 5.
        let (use_case, log_events) =
            build_use_case(budgeted_profile(3), knot, rig_dir);

        // Fresh dispatch (no continuation stamps).
        let path = dir.path().join("strand.md");
        std::fs::write(&path, "plain strand").unwrap();

        let result = use_case.execute(created_event(path));
        assert!(
            result.is_ok(),
            "a budget-exhausted hop should complete the strand: {result:?}"
        );

        let events = log_events.lock().unwrap();
        assert!(
            !events.iter().any(|e| matches!(e, LoomEvent::TasksIncomplete { .. })),
            "a budget-exhausted hop must not claim a TasksIncomplete handoff: {events:?}"
        );
        let deadline: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                LoomEvent::BatchIncomplete { reason, .. } if reason == "deadline" => {
                    Some(())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            deadline.len(),
            1,
            "budget exhaustion must record BatchIncomplete (deadline)"
        );
    }
}

// ── Plan 087: Commit Capture Tests (phase 2 / D3) ─────────────────────────
//
// The continuation file is a durable, git-versioned artifact in the
// project's runtime tree: it is written to disk **before** the per-turn
// commit, so the project's `git_versioner` commit (`git add -A` +
// `git reset -q -- rig`) captures it — replay = navigate the project's
// commits. The rig's own dir (source-only) is excluded from the commit.

#[cfg(test)]
mod commit_capture_tests {
    use super::*;
    use crate::adapters::outbound::git_versioner::FileSystemGitVersioner;
    use crate::application::ports::AgentOutput;
    use crate::application::usecases::test_fixtures::{
        build_loom, MockAgentRunner, MockEventDispatcher, MockLoomLogPort,
        MockModelRegistry, MockProfileRepository, MockRigLogPort,
        MockStrandFileChecker, MockTieOffSink,
    };
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    /// Run a git command in `dir`, asserting success.
    fn run_git(dir: &std::path::Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git should be available on test system");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The `TasksIncomplete occurred: true` tie-off the agent returns (a
    /// handoff with a generous budget — not suppressed — so the
    /// continuation file is written and committed).
    const TI_TIE_OFF: &str = "Done 3 of 5 tasks.\n\n```markdown\n---\nevent: TasksIncomplete\noccurred: true\ntasks-done: 3\ntasks-remaining: 2\nnext-task-context: Resume at task 4.\n---\nChecklist at tasks/checklist.md.\n```\n";

    /// The continuation file is captured in the **project's** per-turn
    /// commit (replay-by-commit source), while the rig dir (source-only)
    /// is excluded from that commit.
    ///
    /// Plan 099 (Phase 5): retargeted to a **filesystem-source** knot.
    /// The event-source continuation is now a direct queue delivery
    /// (`tie-offs/<rig>/events/`, git-excluded) — the file-into-project
    /// property is carried by the filesystem strand dir, which still
    /// receives the continuation file.
    #[test]
    fn continuation_file_captured_in_project_commit() {
        let dir = TempDir::new().unwrap();
        let project_root = dir.path().to_path_buf();

        // 1. Project git repo with a user configured (commits must work).
        run_git(&project_root, &["init", "-b", "main"]);
        run_git(&project_root, &["config", "user.email", "test@test.com"]);
        run_git(&project_root, &["config", "user.name", "Test User"]);

        // 2. Clean baseline commit.
        std::fs::write(project_root.join("initial.txt"), "start").unwrap();
        run_git(&project_root, &["add", "-A"]);
        run_git(&project_root, &["commit", "-m", "initial"]);

        // 3. Rig dir with a source file, created **after** the baseline
        //    (a new untracked file the versioner's `git add -A` would
        //    stage, and `git reset -q -- rig` must unstage).
        let rig_dir = project_root.join("rig");
        std::fs::create_dir_all(rig_dir.join("test-loom")).unwrap();
        std::fs::write(rig_dir.join("test-loom/knot.md"), "# knot source\n").unwrap();

        // 4. A filesystem-source knot — the continuation lands in the
        //    knot's own strand dir, inside the project repo and outside
        //    the excluded rig dir.
        let strands_dir = project_root.join("strands");
        std::fs::create_dir_all(&strands_dir).unwrap();
        let knot = Knot {
            id: KnotId("k1".to_string()),
            agent_profile_ref: "budgeted".to_string(),
            prompt_template: crate::domain::value_objects::PromptTemplate {
                instructions: "React to events.".to_string(),
            },
            git_versioned: true,
            strand_source: crate::domain::value_objects::StrandSource::Filesystem(
                strands_dir.clone(),
            ),
            event_description: Some("When a strand changes.".to_string()),
            skills: Vec::new(),
        };

        let profile = crate::domain::value_objects::AgentProfile::new(
            "budgeted".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "Budgeted.".to_string(),
        )
        .unwrap()
        .with_timeout(Some(1800));

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([("budgeted".to_string(), profile)]))),
        });
        let store = LoomStore::new();
        store.register(build_loom("test-loom", vec![knot]));

        let (log_port, _log_events) = MockLoomLogPort::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();
        let runner = MockAgentRunner::new(Ok(AgentOutput {
            stdout: TI_TIE_OFF.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        }));

        let versioner = FileSystemGitVersioner::new(
            project_root.clone(),
            rig_dir.clone(),
        );
        let use_case = ProcessStrand::new(
            store,
            Arc::new(log_port),
            Arc::new(runner) as Arc<dyn AgentRunner>,
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            rig_dir.clone(),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(versioner) as Arc<dyn GitVersioningPort>,
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        // 5. The triggering strand file (a real file on disk).
        let strand_path = strands_dir.join("feature.md");
        std::fs::write(&strand_path, "event file body").unwrap();

        // 6. Run the turn.
        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path),
        };
        let result = use_case.execute(event);
        assert!(result.is_ok(), "the turn should succeed: {result:?}");

        // 7. The continuation file must be in the project's commit.
        assert!(
            strands_dir.exists(),
            "the strand dir must exist: {}",
            strands_dir.display()
        );
        let cont_file = std::fs::read_dir(&strands_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .find(|e| e.file_name().to_string_lossy().ends_with("-continuation.md"))
            .map(|e| e.path())
            .expect("a continuation file must have been written");

        let output = Command::new("git")
            .args(["log", "-1", "--name-only", "--format="])
            .current_dir(&project_root)
            .output()
            .unwrap();
        let names = String::from_utf8_lossy(&output.stdout).to_string();
        let rel = cont_file
            .strip_prefix(&project_root)
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(
            names.lines().any(|l| l == rel),
            "the continuation file ({rel}) must be in the project's commit:\n{names}"
        );

        // The rig source (source-only) must NOT be in the project's commit.
        assert!(
            !names.lines().any(|l| l == "rig" || l.starts_with("rig/")),
            "the rig dir must stay out of the project commit (source-only):\n{names}"
        );
    }
}

// ── Git Versioning Tests ────────────────────────────────

#[cfg(test)]
mod git_versioning_tests {
    use super::*;
    use crate::domain::entities::{Knot, KnotId};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    use super::super::test_fixtures::{
        build_knot, build_loom, default_profile, MockAgentRunner,
        MockGitVersioningPort, MockLoomLogPort, MockModelRegistry,
        MockProfileRepository, MockRigLogPort, MockEventDispatcher,
        MockStrandFileChecker, MockTieOffSink,
    };

    /// Build a knot with configurable git_versioned flag.
    fn build_knot_with_git(id: impl Into<String>, git_versioned: bool) -> Knot {
        let mut knot = build_knot(id);
        knot.git_versioned = git_versioned;
        knot
    }

    fn build_process_strand(
        loom: Loom,
        git_port: Arc<dyn GitVersioningPort>,
    ) -> ProcessStrand {
        let store = LoomStore::new();
        store.register(loom);

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(MockAgentRunner::default()),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(MockRigLogPort::default()),
            git_port,
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        )
    }

    // ── Tests ────────────────────────────────────────────────────────

    /// On successful processing with `git_versioned: true`, the git
    /// port receives a `commit()` call with loom, knot, strand,
    /// event type, and tie-off content.
    #[test]
    fn process_strand_calls_git_port_on_success() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom =
            build_loom("test-loom", vec![build_knot_with_git("k1", true)]);

        let (git_port, commits) = MockGitVersioningPort::new();
        let use_case = build_process_strand(loom, Arc::new(git_port));

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Git port received exactly one commit call
        let commits = commits.lock().unwrap();
        assert_eq!(commits.len(), 1);
        let (loom_id, knot_id, strand, et, content) = &commits[0];
        assert_eq!(loom_id.0, "test-loom");
        assert_eq!(knot_id.0, "k1");
        assert!(strand.ends_with("strand.md"));
        assert_eq!(et, "Created");
        assert_eq!(content, "mock");
    }

    /// When `git_versioned: false`, the git port is never called
    /// even on successful processing.
    #[test]
    fn process_strand_skips_git_when_disabled() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom =
            build_loom("test-loom", vec![build_knot_with_git("k1", false)]);

        let (git_port, commits) = MockGitVersioningPort::new();
        let use_case = build_process_strand(loom, Arc::new(git_port));

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Git port should NOT have been called
        let commits = commits.lock().unwrap();
        assert!(
            commits.is_empty(),
            "git port should not be called when git_versioned is false"
        );
    }

    /// When the git port returns an error, processing still succeeds
    /// (strand is marked completed, error is only logged as warning).
    #[test]
    fn process_strand_continues_on_git_error() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom =
            build_loom("test-loom", vec![build_knot_with_git("k1", true)]);

        let (git_port, commits) = MockGitVersioningPort::new();
        git_port.set_error(PortError::GitCommitFailed(
            "not a git repo".to_string(),
        ));

        let use_case = build_process_strand(loom, Arc::new(git_port));

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        // execute() should succeed despite git error
        let result = use_case.execute(event);
        assert!(
            result.is_ok(),
            "processing should succeed despite git commit failure"
        );

        // Git port was still called (the error is non-fatal)
        let commits = commits.lock().unwrap();
        assert_eq!(commits.len(), 1, "commit should still be attempted");
    }
}

// ── Session Title (--name) Tests ──────────────────────────

#[cfg(test)]
mod session_title_tests {
    use super::*;
    use crate::domain::entities::{Knot, KnotId};
    use crate::domain::value_objects::{AgentProfile, PromptTemplate};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    use super::super::test_fixtures::{
        build_knot_with_profile, build_loom, default_profile,
        MockGitVersioningPort, MockLoomLogPort, MockTieOffSink,
        MockModelRegistry, MockProfileRepository, MockRigLogPort,
        MockEventDispatcher, MockStrandFileChecker, TrackingAgentRunner,
    };

    fn build_knot(id: impl Into<String>, profile: &str) -> Knot {
        build_knot_with_profile(id, profile)
    }

    /// Find the value after `--name` in a CLI args list.
    fn find_name_value(args: &[String]) -> Option<String> {
        let pos = args.iter().position(|a| a == "--name")?;
        args.get(pos + 1).cloned()
    }

    // ── Tests ────────────────────────────────────────────────────────

    /// `ProcessStrand::execute` appends `--name <title>` to CLI args.
    /// Title format: `{knot-id} triggered by {event-type} on {strand-filename}`.
    #[test]
    fn process_strand_cli_args_contain_name_flag() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("004-manifest-resources.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let store = LoomStore::new();
        let loom = build_loom("test-loom", vec![build_knot("plan-architect", "fast")]);
        store.register(loom);

        let (runner, captured_contexts) = TrackingAgentRunner::new();

        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(runner),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(MockRigLogPort::default()),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        let event = StrandEvent::Modified {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("plan-architect".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Verify CLI args contain --name with correct title
        let contexts = captured_contexts.lock().unwrap();
        assert_eq!(contexts.len(), 1, "should have called execute once");
        let args = &contexts[0].agent_config.extra_args;
        assert!(
            args.contains(&"--name".to_string()),
            "CLI args should contain --name flag: {:?}",
            args
        );
        let name_value = find_name_value(args).expect("--name should have a value");
        assert_eq!(
            name_value,
            "plan-architect triggered by Modified on 004-manifest-resources.md",
        );
    }

    /// Title format matches trigger line for Created events.
    #[test]
    fn process_strand_title_format_created_event() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("new-file.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let store = LoomStore::new();
        let loom = build_loom("review-loom", vec![build_knot("reviewer", "fast")]);
        store.register(loom);

        let (runner, captured_contexts) = TrackingAgentRunner::new();

        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(runner),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(MockRigLogPort::default()),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        let event = StrandEvent::Created {
            loom_id: LoomId("review-loom".to_string()),
            knot_id: KnotId("reviewer".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        use_case.execute(event).unwrap();

        let contexts = captured_contexts.lock().unwrap();
        let args = &contexts[0].agent_config.extra_args;
        let name_value = find_name_value(args).expect("--name should have a value");
        assert_eq!(
            name_value,
            "reviewer triggered by Created on new-file.md",
        );
    }

    /// Title format matches trigger line for Deleted events.
    #[test]
    fn process_strand_title_format_deleted_event() {
        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let store = LoomStore::new();
        let loom = build_loom("test-loom", vec![build_knot("cleanup", "fast")]);
        store.register(loom);

        let (runner, captured_contexts) = TrackingAgentRunner::new();

        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(runner),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(MockRigLogPort::default()),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        let event = StrandEvent::Deleted {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("cleanup".to_string()),
            strand_path: StrandPath(PathBuf::from("input/old-file.md")),
        };

        use_case.execute(event).unwrap();

        let contexts = captured_contexts.lock().unwrap();
        let args = &contexts[0].agent_config.extra_args;
        let name_value = find_name_value(args).expect("--name should have a value");
        assert_eq!(
            name_value,
            "cleanup triggered by Deleted on old-file.md",
        );
    }

    /// Different strands produce different `--name` values,
    /// ensuring each session gets a unique title.
    #[test]
    fn process_strand_title_unique_per_strand() {
        let dir = TempDir::new().unwrap();
        let file_a = dir.path().join("file-a.md");
        let file_b = dir.path().join("file-b.md");
        std::fs::write(&file_a, "content a").unwrap();
        std::fs::write(&file_b, "content b").unwrap();

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let store = LoomStore::new();
        let loom = build_loom("test-loom", vec![build_knot("reviewer", "fast")]);
        store.register(loom);

        let (runner, captured_contexts) = TrackingAgentRunner::new();

        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(runner),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(MockRigLogPort::default()),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        // Process first strand
        let event1 = StrandEvent::Modified {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("reviewer".to_string()),
            strand_path: StrandPath(file_a.clone()),
        };
        use_case.execute(event1).unwrap();

        // Process second strand
        let event2 = StrandEvent::Modified {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("reviewer".to_string()),
            strand_path: StrandPath(file_b.clone()),
        };
        use_case.execute(event2).unwrap();

        let contexts = captured_contexts.lock().unwrap();
        assert_eq!(contexts.len(), 2);

        let name1 = find_name_value(&contexts[0].agent_config.extra_args)
            .expect("first call should have --name");
        let name2 = find_name_value(&contexts[1].agent_config.extra_args)
            .expect("second call should have --name");

        assert_eq!(name1, "reviewer triggered by Modified on file-a.md");
        assert_eq!(name2, "reviewer triggered by Modified on file-b.md");
        assert_ne!(name1, name2, "titles should differ per strand");
    }

    /// The existing `runner_passes_prompt_via_stdin` test pattern:
    /// prompt content (profile_prompt + instructions + trigger line)
    /// is delivered via stdin and is NOT affected by the `--name` flag.
    #[test]
    fn process_strand_prompt_content_unchanged_by_name_flag() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("doc.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let profile = AgentProfile::new(
            "reviewer".to_string(),
            "openai".to_string(),
            "gpt-4o".to_string(),
            "You are a reviewer.".to_string(),
        )
        .unwrap();

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("reviewer".to_string(), profile),
            ]))),
        });

        let store = LoomStore::new();
        let knot = Knot {
            id: KnotId("reviewer".to_string()),
            agent_profile_ref: "reviewer".to_string(),
            prompt_template: PromptTemplate {
                instructions: "Review this file.".to_string(),
            },
            git_versioned: true,
            strand_source: StrandSource::Filesystem(PathBuf::from("strands")),
            event_description: None,
            skills: Vec::new(),
        };
        let loom = build_loom("test-loom", vec![knot]);
        store.register(loom);

        let (runner, captured_contexts) = TrackingAgentRunner::new();

        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(MockLoomLogPort::default()),
            Arc::new(runner),
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(MockRigLogPort::default()),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        let event = StrandEvent::Modified {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("reviewer".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        use_case.execute(event).unwrap();

        let contexts = captured_contexts.lock().unwrap();
        let ctx = &contexts[0];

        // Profile prompt is in profile_prompt field (delivered via the
        // system prompt, plan 103).
        assert_eq!(ctx.profile_prompt, "You are a reviewer.");
        // Knot instructions are in the prompt field; the unconditional
        // `# Tie-Off` block (plan 102: every knot, including this leaf
        // knot) now rides the SYSTEM prompt (plan 103), not the user
        // prompt.
        assert!(
            ctx.system_prompt.starts_with("# Tie-Off\n"),
            "system prompt should start with the tie-off block: {}",
            ctx.system_prompt
        );
        assert!(
            !ctx.prompt.starts_with("# Tie-Off\n"),
            "the tie-off block must NOT ride the user prompt: {}",
            ctx.prompt
        );
        assert!(
            ctx.prompt.ends_with("Review this file."),
            "the knot's instructions must be present: {}",
            ctx.prompt
        );
        // Event metadata is present
        assert_eq!(ctx.event_type, "Modified");
        assert_eq!(ctx.knot_name.as_deref(), Some("reviewer"));
        // --name is in CLI args, not in prompt content
        assert!(ctx.agent_config.extra_args.contains(&"--name".to_string()));
        assert!(!ctx.prompt.contains("--name"),
            "--name should not appear in prompt content");
        assert!(!ctx.profile_prompt.contains("--name"),
            "--name should not appear in profile prompt");
    }
}

// ── Text Check Tests ───────────────────────────────────────

#[cfg(test)]
mod text_check_tests {
    use super::*;
    use crate::adapters::outbound::content_inspector::is_text_file;
    use crate::domain::entities::{Knot, KnotId, TieOffStatus};
    use std::collections::HashMap;
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    use super::super::test_fixtures::{
        build_knot, build_loom, default_profile, MockAgentRunner,
        MockGitVersioningPort, MockLoomLogPort, MockModelRegistry,
        MockProfileRepository, MockRigLogPort, MockEventDispatcher,
        MockStrandFileChecker, MockTieOffSink, TrackingTieOffSink,
    };

    /// Build a knot with git_versioned: false (not needed for text checks).
    fn build_knot_no_git(id: impl Into<String>) -> Knot {
        let mut knot = build_knot(id);
        knot.git_versioned = false;
        knot
    }

    #[allow(clippy::type_complexity)]
    fn build_process_strand(
        loom: Loom,
    ) -> (
        ProcessStrand,
        Arc<Mutex<Vec<LoomEvent>>>,
        Arc<Mutex<Vec<TieOff>>>,
    ) {
        let store = LoomStore::new();
        store.register(loom);

        let (log_port, log_events) = MockLoomLogPort::new();
        let (tie_off_sink, tie_off_appends, _content) =
            TrackingTieOffSink::new();

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(log_port),
            Arc::new(MockAgentRunner::default()),
            Arc::new(tie_off_sink),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(MockRigLogPort::default()),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(
                crate::adapters::outbound::ContentInspectorChecker,
            ),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        (use_case, log_events, tie_off_appends)
    }

    // ── Tests ────────────────────────────────────────────────────────

    /// Binary file on Created event: loom-log receives `StrandIgnored`,
    /// no agent execution (no KnotProcessing, no tie-off).
    #[test]
    fn binary_file_creates_strand_ignored_event() {
        let dir = TempDir::new().unwrap();
        let binary_path = dir.path().join("data.bin");
        // Write bytes with null bytes (detected as binary)
        std::fs::write(
            &binary_path,
            vec![0x00, 0x01, 0x02, 0xFF, 0xFE],
        )
        .unwrap();

        // Verify content_inspector detects it as binary
        assert!(
            !is_text_file(&binary_path).unwrap(),
            "test fixture should be binary"
        );

        let loom = build_loom("test-loom", vec![build_knot_no_git("k1")]);
        let (use_case, log_events, tie_off_appends) =
            build_process_strand(loom);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(binary_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Loom-log: only StrandIgnored (no KnotProcessing)
        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 1, "should have exactly 1 event");
        match &events[0] {
            LoomEvent::StrandIgnored {
                loom_id,
                knot_id,
                strand_path,
                reason,
                ..
            } => {
                assert_eq!(loom_id.0, "test-loom");
                assert_eq!(knot_id.0, "k1");
                assert_eq!(strand_path.0, binary_path);
                assert_eq!(reason, "binary file");
            }
            other => panic!(
                "expected StrandIgnored for binary file, got {:?}",
                other
            ),
        }

        // No tie-off appended
        let appends = tie_off_appends.lock().unwrap();
        assert!(
            appends.is_empty(),
            "tie-off should not be written for ignored files"
        );
    }

    /// Text file on Created event: normal processing path (KnotProcessing,
    /// KnotCompleted, StrandProcessed, tie-off appended).
    #[test]
    fn text_file_normal_processing_path() {
        let dir = TempDir::new().unwrap();
        let text_path = dir.path().join("hello.txt");
        let mut file =
            std::fs::File::create(&text_path).unwrap();
        writeln!(file, "Hello, world!").unwrap();
        drop(file);

        // Verify content_inspector detects it as text
        assert!(
            is_text_file(&text_path).unwrap(),
            "test fixture should be text"
        );

        let loom = build_loom("test-loom", vec![build_knot_no_git("k1")]);
        let (use_case, log_events, tie_off_appends) =
            build_process_strand(loom);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(text_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, KnotCompleted, StrandProcessed
        let events = log_events.lock().unwrap();
        assert_eq!(
            events.len(),
            3,
            "should have 3 loom-log events for normal processing"
        );
        match &events[0] {
            LoomEvent::KnotProcessing { .. } => {}
            other => panic!("expected KnotProcessing, got {:?}", other),
        }
        match &events[1] {
            LoomEvent::KnotCompleted { .. } => {}
            other => panic!("expected KnotCompleted, got {:?}", other),
        }
        match &events[2] {
            LoomEvent::StrandProcessed { error, .. } => {
                assert!(error.is_none(), "error should be None on success");
            }
            other => panic!("expected StrandProcessed, got {:?}", other),
        }

        // Tie-off IS appended
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "tie-off should be appended");
        assert_eq!(appends[0].status, TieOffStatus::Produced);
    }

    /// Deleted event: skips text check (file is gone), processes normally.
    /// Even with a non-existent path, the pipeline runs.
    #[test]
    fn deleted_event_skips_text_check() {
        // Path that doesn't exist — text check would fail if called
        let nonexistent = PathBuf::from("/nonexistent/path/file.txt");

        let loom = build_loom("test-loom", vec![build_knot_no_git("k1")]);
        let (use_case, log_events, tie_off_appends) =
            build_process_strand(loom);

        let event = StrandEvent::Deleted {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(nonexistent.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, KnotCompleted, StrandProcessed
        // (no StrandIgnored since Deleted skips text check)
        let events = log_events.lock().unwrap();
        assert_eq!(
            events.len(),
            3,
            "should have 3 loom-log events for Deleted (no text check)"
        );
        match &events[0] {
            LoomEvent::KnotProcessing { .. } => {}
            other => panic!("expected KnotProcessing, got {:?}", other),
        }

        // No StrandIgnored in events
        for event in &*events {
            assert!(
                !matches!(event, LoomEvent::StrandIgnored { .. }),
                "Deleted event should NOT produce StrandIgnored"
            );
        }

        // Tie-off IS appended (normal processing)
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "tie-off should be appended");
    }

    /// Binary file on Modified event: also produces StrandIgnored.
    #[test]
    fn binary_file_modified_event_strand_ignored() {
        let dir = TempDir::new().unwrap();
        let binary_path = dir.path().join("image.png");
        // PNG magic bytes
        std::fs::write(
            &binary_path,
            vec![
                0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
                0x00, 0x00, 0x00, 0x00,
            ],
        )
        .unwrap();

        assert!(
            !is_text_file(&binary_path).unwrap(),
            "test fixture should be binary"
        );

        let loom = build_loom("test-loom", vec![build_knot_no_git("k1")]);
        let (use_case, log_events, _tie_off_appends) =
            build_process_strand(loom);

        let event = StrandEvent::Modified {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(binary_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 1);
        match &events[0] {
            LoomEvent::StrandIgnored {
                strand_path, reason, ..
            } => {
                assert_eq!(strand_path.0, binary_path);
                assert_eq!(reason, "binary file");
            }
            other => panic!(
                "expected StrandIgnored for binary file on Modified, got {:?}",
                other
            ),
        }
    }

    /// Empty file (0 bytes) is treated as text — normal processing.
    #[test]
    fn empty_file_treated_as_text() {
        let dir = TempDir::new().unwrap();
        let empty_path = dir.path().join("empty.txt");
        std::fs::write(&empty_path, "").unwrap();

        assert!(
            is_text_file(&empty_path).unwrap(),
            "empty file should be treated as text"
        );

        let loom = build_loom("test-loom", vec![build_knot_no_git("k1")]);
        let (use_case, log_events, tie_off_appends) =
            build_process_strand(loom);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(empty_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 3, "should process empty files normally");
        match &events[0] {
            LoomEvent::KnotProcessing { .. } => {}
            other => panic!("expected KnotProcessing, got {:?}", other),
        }

        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "tie-off should be appended");
    }
}

// ── File Existence Check Tests ───────────────────────────────────

#[cfg(test)]
mod file_existence_tests {
    use super::*;
    use crate::domain::entities::{Knot, KnotId};
    use crate::domain::temp_file::is_known_temp_file;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    use super::super::test_fixtures::{
        build_knot, build_loom, default_profile, MockAgentRunner,
        MockGitVersioningPort, MockLoomLogPort, MockModelRegistry,
        MockProfileRepository, MockRigLogPort, MockEventDispatcher,
        MockStrandFileChecker, TrackingTieOffSink,
    };

    /// Build a knot with git_versioned: false.
    fn build_knot_no_git(id: impl Into<String>) -> Knot {
        let mut knot = build_knot(id);
        knot.git_versioned = false;
        knot
    }

    #[allow(clippy::type_complexity)]
    fn build_process_strand(
        loom: Loom,
        agent_runner: Arc<MockAgentRunner>,
    ) -> (
        ProcessStrand,
        Arc<Mutex<Vec<LoomEvent>>>,
        Arc<Mutex<Vec<TieOff>>>,
        Arc<MockAgentRunner>,
    ) {
        let store = LoomStore::new();
        store.register(loom);

        let (log_port, log_events) = MockLoomLogPort::new();
        let (tie_off_sink, tie_off_appends, _content) =
            TrackingTieOffSink::new();

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(log_port),
            agent_runner.clone() as Arc<dyn AgentRunner>,
            Arc::new(tie_off_sink),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(MockRigLogPort::default()),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        (use_case, log_events, tie_off_appends, agent_runner)
    }

    // ── Tests ────────────────────────────────────────────────────────

    /// Known temp file (sedXXXXXXX pattern) on Created event:
    /// - StrandSkipped loom-log entry with reason "filtered temp file"
    /// - Agent runner is NOT called
    /// - No tie-off written
    /// - Returns Ok(())
    #[test]
    fn known_temp_file_logs_filtered_on_created() {
        let dir = TempDir::new().unwrap();
        // Create a file with sed temp name, then delete it
        let temp_path = dir.path().join("sedXXXXXXX");
        std::fs::write(&temp_path, "temp content").unwrap();
        std::fs::remove_file(&temp_path).unwrap();

        assert!(
            !temp_path.exists(),
            "temp file should be deleted before test"
        );
        assert!(
            is_known_temp_file(&temp_path),
            "should be recognised as known temp file"
        );

        let runner = Arc::new(MockAgentRunner::default());
        let loom = build_loom("test-loom", vec![build_knot_no_git("k1")]);
        let (use_case, log_events, tie_off_appends, captured) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(temp_path.clone()),
        };

        let result = use_case.execute(event);

        // Should succeed
        assert!(result.is_ok());

        // StrandSkipped loom-log entry
        let events = log_events.lock().unwrap();
        assert_eq!(
            events.len(),
            1,
            "known temp file should produce one StrandSkipped entry"
        );
        match &events[0] {
            LoomEvent::StrandSkipped { reason, .. } => {
                assert_eq!(
                    reason.as_str(),
                    "filtered temp file",
                    "reason should be 'filtered temp file'"
                );
            }
            other => panic!("Expected StrandSkipped, got: {other:?}"),
        }

        // Agent runner NOT called
        let was_called = !captured.get_captured_contexts().is_empty();
        assert!(
            !was_called,
            "agent runner should NOT be called for known temp files"
        );

        // No tie-off written
        let appends = tie_off_appends.lock().unwrap();
        assert!(
            appends.is_empty(),
            "no tie-off should be written for known temp files"
        );
    }

    /// Known temp file on Modified event: logs StrandSkipped too.
    #[test]
    fn known_temp_file_logs_filtered_on_modified() {
        let dir = TempDir::new().unwrap();
        let temp_path = dir.path().join("sedAbCdEfG");
        std::fs::write(&temp_path, "temp").unwrap();
        std::fs::remove_file(&temp_path).unwrap();

        let runner = Arc::new(MockAgentRunner::default());
        let loom = build_loom("test-loom", vec![build_knot_no_git("k1")]);
        let (use_case, log_events, tie_off_appends, captured) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Modified {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(temp_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // StrandSkipped loom-log entry
        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 1);
        match &events[0] {
            LoomEvent::StrandSkipped { reason, .. } => {
                assert_eq!(reason.as_str(), "filtered temp file");
            }
            other => panic!("Expected StrandSkipped, got: {other:?}"),
        }

        // Agent runner NOT called
        let was_called = !captured.get_captured_contexts().is_empty();
        assert!(!was_called);

        // No tie-off written
        let appends = tie_off_appends.lock().unwrap();
        assert!(appends.is_empty());
    }

    /// Unknown missing file on Created event:
    /// - Loom-log receives StrandSkipped
    /// - Agent runner is NOT called
    /// - No tie-off written
    /// - Returns Ok(())
    #[test]
    fn unknown_missing_file_logs_strand_skipped() {
        let dir = TempDir::new().unwrap();
        let missing_path = dir.path().join("does_not_exist.md");
        // Don't create the file — it genuinely doesn't exist
        assert!(
            !missing_path.exists(),
            "file should not exist"
        );
        assert!(
            !is_known_temp_file(&missing_path),
            "should not be a known temp file"
        );

        let runner = Arc::new(MockAgentRunner::default());
        let loom = build_loom("test-loom", vec![build_knot_no_git("k1")]);
        let (use_case, log_events, tie_off_appends, captured) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(missing_path.clone()),
        };

        let result = use_case.execute(event);

        // Should succeed (missing files are handled gracefully)
        assert!(result.is_ok());

        // Loom-log: exactly one StrandSkipped event
        let events = log_events.lock().unwrap();
        assert_eq!(
            events.len(),
            1,
            "should have exactly one loom-log event"
        );
        match &events[0] {
            LoomEvent::StrandSkipped {
                strand_path, reason, ..
            } => {
                assert_eq!(strand_path.0, missing_path);
                assert_eq!(reason, "missing file (unknown pattern)");
            }
            other => panic!(
                "expected StrandSkipped for missing file, got {:?}",
                other
            ),
        }

        // Agent runner NOT called
        let was_called = !captured.get_captured_contexts().is_empty();
        assert!(
            !was_called,
            "agent runner should NOT be called for missing files"
        );

        // No tie-off written
        let appends = tie_off_appends.lock().unwrap();
        assert!(
            appends.is_empty(),
            "no tie-off should be written for missing files"
        );
    }

    /// Existing file on Created event: passes through to normal
    /// processing (regression guard — existence check must not
    /// interfere with normal operation).
    #[test]
    fn existing_file_passes_through_to_processing() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("real_file.md");
        std::fs::write(&file_path, "real content").unwrap();
        assert!(file_path.exists());

        let runner = Arc::new(MockAgentRunner::default());
        let loom = build_loom("test-loom", vec![build_knot_no_git("k1")]);
        let (use_case, log_events, tie_off_appends, captured) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(file_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, KnotCompleted, StrandProcessed
        let events = log_events.lock().unwrap();
        assert_eq!(
            events.len(),
            3,
            "should process existing file normally"
        );
        match &events[0] {
            LoomEvent::KnotProcessing { .. } => {}
            other => panic!(
                "expected KnotProcessing for existing file, got {:?}",
                other
            ),
        }

        // Agent runner IS called
        let was_called = !captured.get_captured_contexts().is_empty();
        assert!(
            was_called,
            "agent runner should be called for existing files"
        );

        // Tie-off IS written
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "tie-off should be appended");
    }

    /// Deleted events skip the existence check (file is expected to
    /// be gone). Regression guard — must not interfere with deleted
    /// event processing.
    #[test]
    fn deleted_events_skip_existence_check() {
        let dir = TempDir::new().unwrap();
        let deleted_path = dir.path().join("was_here.md");
        // Don't create the file — it's deleted
        assert!(!deleted_path.exists());

        let runner = Arc::new(MockAgentRunner::default());
        let loom = build_loom("test-loom", vec![build_knot_no_git("k1")]);
        let (use_case, log_events, tie_off_appends, captured) =
            build_process_strand(loom, runner);

        let event = StrandEvent::Deleted {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(deleted_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Loom-log: KnotProcessing, KnotCompleted, StrandProcessed
        let events = log_events.lock().unwrap();
        assert_eq!(
            events.len(),
            3,
            "should process deleted events normally"
        );
        match &events[0] {
            LoomEvent::KnotProcessing { .. } => {}
            other => panic!(
                "expected KnotProcessing for deleted event, got {:?}",
                other
            ),
        }

        // Agent runner IS called (deleted events invoke the agent
        // with deletion notice in prompt)
        let was_called = !captured.get_captured_contexts().is_empty();
        assert!(
            was_called,
            "agent runner should be called for deleted events"
        );

        // Tie-off IS written
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "tie-off should be appended");
    }
}

// ── Phase 5: Event Dispatch Integration Tests ──────────────────────────

#[cfg(test)]
mod event_dispatch_tests {
    use super::*;
    use crate::application::in_memory_event_queue::InMemoryEventQueue;
    use crate::application::ports::StrandEventQueue;
    use crate::domain::entities::{KnotId, LoomId, PromptTemplate};
    use crate::application::ports::AgentOutput;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    use super::super::test_fixtures::{
        build_knot, build_knot_with_profile, build_loom, default_profile,
        MockAgentRunner, MockEventDispatcher, MockGitVersioningPort,
        MockLoomLogPort, MockModelRegistry, MockProfileRepository,
        MockRigLogPort, MockStrandFileChecker, TrackingTieOffSink,
    };

    /// Build a knot that listens for events from another knot.
    fn build_consumer_knot(
        id: &str,
        target_knot: &str,
        event_id: &str,
        event_desc: &str,
    ) -> Knot {
        Knot {
            id: KnotId(id.to_string()),
            agent_profile_ref: "fast".to_string(),
            prompt_template: PromptTemplate {
                instructions: "React to events.".to_string(),
            },
            git_versioned: true,
            strand_source: StrandSource::EventUri {
                producer_knot: target_knot.to_string(),
                event_id: event_id.to_string(),
            },
            event_description: Some(event_desc.to_string()),
            skills: Vec::new(),
        }
    }

    /// Build a producer knot with no event subscriptions.
    fn build_producer_knot(id: &str) -> Knot {
        build_knot(id)
    }

    /// Build ProcessStrand with a tracking event dispatcher so we can
    /// inspect dispatch calls.
    #[allow(clippy::type_complexity)]
    fn build_process_strand_with_dispatcher(
        looms: Vec<Loom>,
        agent_runner: Arc<MockAgentRunner>,
    ) -> (
        ProcessStrand,
        Arc<Mutex<Vec<LoomEvent>>>,
        Arc<Mutex<Vec<TieOff>>>,
        Arc<Mutex<HashMap<String, String>>>,
        Arc<Mutex<Vec<(crate::domain::events::AgentEvent, String, String, String, u32)>>>,
        LoomStore,
    ) {
        let store = LoomStore::new();
        for loom in looms {
            store.register(loom);
        }

        let (log_port, log_events) = MockLoomLogPort::new();
        let (tie_off_sink, tie_off_appends, tie_off_content) =
            TrackingTieOffSink::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();
        let (event_dispatcher, dispatches) = MockEventDispatcher::new();

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let runner_for_use_case = agent_runner.clone();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(log_port),
            runner_for_use_case as Arc<dyn AgentRunner>,
            Arc::new(tie_off_sink),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(event_dispatcher),
            None,
        );

        (use_case, log_events, tie_off_appends, tie_off_content, dispatches, store)
    }

    /// Full flow: producer knot emits an event in tie-off, consumer knot
    /// has matching intent, event file is dispatched.
    #[test]
    fn event_dispatch_full_flow() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        // Producer loom with a producer knot
        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );

        // Consumer loom with a consumer knot that listens for PlanCreated
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        // Agent output contains a structured event in the tie-off body
        let event_content = concat!(
            "Plan created successfully.\n",
            "\n",
            "```markdown\n",
            "---\n",
            "event: PlanCreated\n",
            "plan: PLAN-001\n",
            "description: Test plan\n",
            "---\n",
            "```",
        );

        let output = Ok(AgentOutput {
            stdout: event_content.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Verify dispatch was called
        let dispatched = dispatches.lock().unwrap();
        assert_eq!(
            dispatched.len(),
            1,
            "should have dispatched exactly 1 event, got {}",
            dispatched.len()
        );
        let (evt, consumer_knot_name, consumer_loom, _rig_dir, seq) = &dispatched[0];
        assert_eq!(evt.event_id, "PlanCreated");
        assert_eq!(*consumer_knot_name, "plan-watcher");
        assert_eq!(*consumer_loom, "consumer-loom");
        // Single dispatch into its directory — plain name (seq 0)
        assert_eq!(*seq, 0, "singleton group should dispatch with seq 0");

        // Verify loom-log has EventsDispatched entry
        let events = log_events.lock().unwrap();
        let dispatch_log = events.iter().find(|e| {
            matches!(e, LoomEvent::EventsDispatched { .. })
        });
        assert!(
            dispatch_log.is_some(),
            "loom-log should contain EventsDispatched event"
        );
        if let LoomEvent::EventsDispatched { dispatches: d, .. } = dispatch_log.unwrap() {
            assert_eq!(d.len(), 1);
            assert_eq!(d[0].0, "PlanCreated");
            assert_eq!(d[0].1, "plan-watcher");
            assert_eq!(d[0].2, "consumer-loom");
            // 4th element = the file the dispatcher created (mock
            // returns its synthetic path)
            assert!(
                d[0].3.ends_with("/consumer-loom/PlanCreated/event-mock.md"),
                "dispatch entry must carry the created file path: {}",
                d[0].3
            );
        }
    }

    /// No events in tie-off: successful processing produces no dispatch.
    #[test]
    fn no_events_no_dispatch() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        let output = Ok(AgentOutput {
            stdout: "Just normal output, no events.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // No dispatch
        let dispatched = dispatches.lock().unwrap();
        assert!(dispatched.is_empty(), "should have no dispatches");

        // No EventsDispatched in loom-log
        let events = log_events.lock().unwrap();
        let dispatch_log = events.iter().any(|e| {
            matches!(e, LoomEvent::EventsDispatched { .. })
        });
        assert!(
            !dispatch_log,
            "loom-log should NOT contain EventsDispatched when no events"
        );
    }

    /// Fan-out: one event matches consumers in two different looms.
    #[test]
    fn event_dispatch_fan_out_two_looms() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );

        // Two consumer looms, each listening for the same event
        let consumer_loom_a = build_loom(
            "consumer-loom-a",
            vec![build_consumer_knot(
                "watcher-a",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );
        let consumer_loom_b = build_loom(
            "consumer-loom-b",
            vec![build_consumer_knot(
                "watcher-b",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        let event_content = concat!(
            "Plan created.\n",
            "```markdown\n",
            "---\n",
            "event: PlanCreated\n",
            "plan: PLAN-002\n",
            "---\n",
            "```",
        );
        let output = Ok(AgentOutput {
            stdout: event_content.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(
                vec![producer_loom, consumer_loom_a, consumer_loom_b],
                runner,
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Two dispatches — one per consumer loom
        let dispatched = dispatches.lock().unwrap();
        assert_eq!(
            dispatched.len(),
            2,
            "should have dispatched to 2 consumers"
        );

        // Collect the loom IDs
        let looms: Vec<String> = dispatched
            .iter()
            .map(|(_, _, loom, _, seq)| {
                assert_eq!(*seq, 0, "different directories — plain name (seq 0)");
                loom.clone()
            })
            .collect();
        assert!(looms.contains(&"consumer-loom-a".to_string()));
        assert!(looms.contains(&"consumer-loom-b".to_string()));
    }

    /// Four same-id events → one consumer: the incident shape
    /// (2026-08-22, `retest-validator` emitted four `ValidationFail`
    /// blocks dispatched to `uat-gap-assessment` in one pass). All four
    /// target the same `{loom}/{EventId}/` directory, so the use case
    /// must assign seq 1..4 — one distinct filename per event, none lost
    /// to a same-second collision.
    #[test]
    fn event_dispatch_same_id_multiple_events_same_consumer_gets_sequences() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("retest-validator")],
        );
        let consumer_loom = build_loom(
            "uat-gap-assessment-loom",
            vec![build_consumer_knot(
                "gap-assessor",
                "retest-validator",
                "ValidationFail",
                "When validation fails.",
            )],
        );

        // Four ValidationFail blocks — same event id, distinct payloads
        // (the incident: frontend, tauri-commands, tauri-desktop,
        // tauri-android).
        let event_content = concat!(
            "Validation complete.\n",
            "```markdown\n",
            "---\n",
            "event: ValidationFail\n",
            "ci: frontend\n",
            "description: frontend tests failed\n",
            "---\n",
            "```\n",
            "```markdown\n",
            "---\n",
            "event: ValidationFail\n",
            "ci: tauri-commands\n",
            "description: tauri-commands tests failed\n",
            "---\n",
            "```\n",
            "```markdown\n",
            "---\n",
            "event: ValidationFail\n",
            "ci: tauri-desktop\n",
            "description: tauri-desktop tests failed\n",
            "---\n",
            "```\n",
            "```markdown\n",
            "---\n",
            "event: ValidationFail\n",
            "ci: tauri-android\n",
            "description: tauri-android tests failed\n",
            "---\n",
            "```\n",
        );
        let output = Ok(AgentOutput {
            stdout: event_content.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("retest-validator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // All four events dispatched — none lost to a filename collision
        let dispatched = dispatches.lock().unwrap();
        assert_eq!(
            dispatched.len(),
            4,
            "all four same-id events should dispatch, got {}",
            dispatched.len()
        );

        // Same target directory for all four → seq 1..4 in emission order
        let seqs: Vec<u32> = dispatched.iter().map(|d| d.4).collect();
        assert_eq!(
            seqs,
            vec![1, 2, 3, 4],
            "same-directory fan-out must use seq 1..N, got {:?}",
            seqs
        );

        // Payloads survive in emission order
        let cis: Vec<&str> = dispatched
            .iter()
            .map(|d| d.0.payload.get("ci").map(|s| s.as_str()).unwrap_or_default())
            .collect();
        assert_eq!(
            cis,
            vec!["frontend", "tauri-commands", "tauri-desktop", "tauri-android"]
        );

        // Loom-log entry lists all four dispatches
        let events = log_events.lock().unwrap();
        let dispatch_log = events
            .iter()
            .find(|e| matches!(e, LoomEvent::EventsDispatched { .. }))
            .expect("EventsDispatched should be logged");
        if let LoomEvent::EventsDispatched { dispatches: d, .. } = dispatch_log {
            assert_eq!(d.len(), 4, "all four dispatches should be logged");
        }
    }

    /// Secondary collision path: two consumer knots in the SAME loom are
    /// both subscribed to the same event from the same producer — a
    /// single event then produces two writes to one `{loom}/{EventId}/`
    /// directory, so both dispatches get sequences (1, 2).
    #[test]
    fn event_dispatch_two_consumer_knots_same_loom_get_sequences() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![
                build_consumer_knot(
                    "watcher-a",
                    "plan-creator",
                    "PlanCreated",
                    "When a plan is created (A).",
                ),
                build_consumer_knot(
                    "watcher-b",
                    "plan-creator",
                    "PlanCreated",
                    "When a plan is created (B).",
                ),
            ],
        );

        let event_content = concat!(
            "Plan created.\n",
            "```markdown\n",
            "---\n",
            "event: PlanCreated\n",
            "plan: PLAN-003\n",
            "---\n",
            "```",
        );
        let output = Ok(AgentOutput {
            stdout: event_content.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let dispatched = dispatches.lock().unwrap();
        assert_eq!(
            dispatched.len(),
            2,
            "both consumer knots in the same loom should dispatch"
        );

        // Same target directory for both → seq 1, 2 in loom knot order
        let seqs: Vec<u32> = dispatched.iter().map(|d| d.4).collect();
        assert_eq!(seqs, vec![1, 2], "same-directory dispatches must use seq 1..N");
        let names: Vec<&str> = dispatched.iter().map(|d| d.1.as_str()).collect();
        assert_eq!(names, vec!["watcher-a", "watcher-b"]);
    }

    /// Different event ids to the same loom are different directories —
    /// each dispatch is a singleton group and keeps the plain name
    /// (seq 0), even though two writes happen in the same second.
    #[test]
    fn event_dispatch_different_event_ids_same_loom_stay_seq_zero() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![
                build_consumer_knot(
                    "watcher-created",
                    "plan-creator",
                    "PlanCreated",
                    "When a plan is created.",
                ),
                build_consumer_knot(
                    "watcher-approved",
                    "plan-creator",
                    "PlanApproved",
                    "When a plan is approved.",
                ),
            ],
        );

        let event_content = concat!(
            "Plan created and approved.\n",
            "```markdown\n",
            "---\n",
            "event: PlanCreated\n",
            "plan: PLAN-004\n",
            "---\n",
            "```\n",
            "```markdown\n",
            "---\n",
            "event: PlanApproved\n",
            "plan: PLAN-004\n",
            "---\n",
            "```",
        );
        let output = Ok(AgentOutput {
            stdout: event_content.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let dispatched = dispatches.lock().unwrap();
        assert_eq!(
            dispatched.len(),
            2,
            "one dispatch per event id"
        );

        // Different directories ({loom}/PlanCreated and {loom}/PlanApproved)
        // → each is a singleton group → plain names.
        let seqs: Vec<u32> = dispatched.iter().map(|d| d.4).collect();
        assert_eq!(seqs, vec![0, 0], "different directories stay seq 0");
    }

    /// Listener context is injected into the prompt when consumers exist.
    #[test]
    fn listener_context_injected_in_prompt() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "Emit when a plan is created.",
            )],
        );

        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, _dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner.clone());

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Inspect captured context for listener context
        let contexts = runner.get_captured_contexts();
        assert!(!contexts.is_empty(), "agent should have been called");
        // Plan 103: the agent's view = system prompt (standing
        // instructions) + user prompt (runtime + task).
        let prompt = format!("{}\n\n{}", contexts[0].system_prompt, contexts[0].prompt);

        // Prompt should contain the tie-off block (unconditional) and
        // the listener context heading
        assert!(
            prompt.contains("# Tie-Off"),
            "prompt should contain the tie-off block: {}",
            prompt
        );
        assert!(
            prompt.contains("# Subscriber Events"),
            "prompt should contain Agent Events heading: {}",
            prompt
        );
        assert!(
            prompt.contains("`PlanCreated`"),
            "prompt should contain event-id: {}",
            prompt
        );
        assert!(
            prompt.contains("Emit when a plan is created."),
            "prompt should contain event description: {}",
            prompt
        );
        assert!(
            prompt.contains("occurred:"),
            "prompt should instruct to use occurred field: {}",
            prompt
        );
        // Listener context is at the beginning, before the knot's instructions
        assert!(
            prompt.starts_with("# Tie-Off"),
            "prompt context should start with the tie-off block: {}",
            prompt
        );
    }

    /// Plan 102: when no consumers listen for a knot's events, the
    /// consumer-gated `# Subscriber Events` block is absent — but the
    /// unconditional `# Tie-Off` block is injected (the leaf-kot fix:
    /// the tie-off contract reaches terminal knots too).
    #[test]
    fn no_listeners_tie_off_block_still_injected() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        // Producer with no consumers
        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );

        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, _dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom], runner.clone());

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let contexts = runner.get_captured_contexts();
        // Plan 103: agent's view = system + user payload.
        let prompt = format!("{}\n\n{}", contexts[0].system_prompt, contexts[0].prompt);

        // Prompt should NOT contain the consumer-gated listener context
        assert!(
            !prompt.contains("# Subscriber Events"),
            "prompt should NOT contain the subscriber events block when no listeners: {}",
            prompt
        );
        // But the unconditional `# Tie-Off` block IS injected, followed
        // by the knot's instructions.
        assert!(
            prompt.starts_with("# Tie-Off\n"),
            "prompt should start with the tie-off block: {}",
            prompt
        );
        assert!(
            prompt.contains("## Tie-Off Contract"),
            "universal contract must reach leaf knots: {}",
            prompt
        );
        assert!(
            prompt.contains("## Tie-Off Content"),
            "default tie-off content must be present: {}",
            prompt
        );
        assert!(
            prompt.ends_with("check it"),
            "the knot's instructions must still be present: {}",
            prompt
        );
    }

    /// `occurred: false` — no dispatch occurs.
    #[test]
    fn event_occurred_false_produces_no_dispatch() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        // Agent output has `occurred: false` — should not dispatch
        let output = Ok(AgentOutput {
            stdout: concat!(
                "```markdown\n",
                "---\n",
                "event: PlanCreated\n",
                "occurred: false\n",
                "description: Plan was not created this session\n",
                "---\n",
                "```",
            )
            .to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let dispatched = dispatches.lock().unwrap();
        assert!(
            dispatched.is_empty(),
            "'occurred: false' should produce no dispatch, got {} events",
            dispatched.len()
        );

        let events = _log_events.lock().unwrap();
        let dispatch_log = events.iter().any(|e| {
            matches!(e, LoomEvent::EventsDispatched { .. })
        });
        assert!(
            !dispatch_log,
            "should not log EventsDispatched for occurred: false"
        );
    }

    /// Event ID mismatch — no dispatch.
    #[test]
    fn event_id_mismatch_no_dispatch() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanApproved", // listener for a different event
                "When a plan is approved.",
            )],
        );

        // Agent output emits `PlanCreated` but consumer listens for `PlanApproved`
        let output = Ok(AgentOutput {
            stdout: concat!(
                "  event: PlanCreated\n",
                "  plan: PLAN-001\n",
            )
            .to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let dispatched = dispatches.lock().unwrap();
        assert!(
            dispatched.is_empty(),
            "event ID mismatch should produce no dispatch, got {} events",
            dispatched.len()
        );
    }

    /// Description field passes through to event payload.
    #[test]
    fn description_field_passes_through() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        let output = Ok(AgentOutput {
            stdout: concat!(
                "```markdown\n",
                "---\n",
                "event: PlanCreated\n",
                "plan: PLAN-001\n",
                "description: New plan for feature X\n",
                "---\n",
                "```
"
            )
            .to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let dispatched = dispatches.lock().unwrap();
        assert_eq!(dispatched.len(), 1);
        let (evt, _, _, _, _) = &dispatched[0];
        assert_eq!(evt.event_id, "PlanCreated");
        assert_eq!(
            evt.payload.get("plan"),
            Some(&"PLAN-001".to_string())
        );
        assert_eq!(
            evt.payload.get("description"),
            Some(&"New plan for feature X".to_string())
        );
    }

    /// `target-knot` is derived from the producing knot context, not from
    /// the event block. The delivery carries the producer's knot ID —
    /// plan 099: the identity rides the queue entry's delivery, not a
    /// dispatched file's frontmatter.
    #[test]
    fn target_knot_derived_from_producer_context() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        // Event block does NOT contain target-knot (derived from context)
        let output = Ok(AgentOutput {
            stdout: concat!(
                "```markdown\n",
                "---\n",
                "event: PlanCreated\n",
                "plan: PLAN-001\n",
                "---\n",
                "```\n"
            )
            .to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let dispatched = dispatches.lock().unwrap();
        assert_eq!(dispatched.len(), 1);
        let (evt, consumer_knot_name, consumer_loom_id, rig_dir, _) = &dispatched[0];

        // Event has no target_knot field (removed from struct)
        assert_eq!(evt.event_id, "PlanCreated");
        assert!(
            evt.payload.is_empty() || !evt.payload.contains_key("target-knot"),
            "event should not contain target-knot in payload"
        );

        // Consumer knot name is "plan-watcher"
        assert_eq!(*consumer_knot_name, "plan-watcher");
        assert_eq!(*consumer_loom_id, "consumer-loom");

        // The delivery carries the producer knot identity — derived
        // from the dispatch context, not from the event block. The
        // consumer renders it as the event's origin.
        let delivery =
            crate::adapters::outbound::QueueEventDispatcher::build_delivery(
                evt,
                "plan-creator",
                "producer-loom",
                Some(&StrandPath(strand_path.clone())),
            );
        assert_eq!(
            delivery.producer_knot, "plan-creator",
            "the delivery must carry the producer knot from context"
        );
        let rendered = delivery.render_for_consumer();
        assert!(
            rendered.contains("## Event: PlanCreated from plan-creator"),
            "the consumer rendering must name the producer: {}",
            rendered
        );
    }

    // ── Loom-Level Dispatch Tests ────────────────────────────────────

    /// Producer in a loom that a consumer has subscribed to via loom-level
    /// event URI — event is dispatched.
    #[test]
    fn dispatch_agent_events_loom_level_subscription_matches() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        // Producer loom — consumer listens for events from THIS loom
        let producer_loom = build_loom(
            "planning-loom",
            vec![build_producer_knot("plan-creator")],
        );

        // Consumer subscribes to the loom-level event (target ends with -loom)
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "planning-loom", // loom-level subscription
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        let event_content = concat!(
            "```markdown\n",
            "---\n",
            "event: PlanCreated\n",
            "plan: PLAN-001\n",
            "description: Test plan\n",
            "---\n",
            "```",
        );

        let output = Ok(AgentOutput {
            stdout: event_content.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("planning-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let dispatched = dispatches.lock().unwrap();
        assert_eq!(
            dispatched.len(),
            1,
            "loom-level subscription should dispatch, got {} events",
            dispatched.len()
        );
        let (evt, consumer_knot_name, consumer_loom, _rig_dir, seq) = &dispatched[0];
        assert_eq!(evt.event_id, "PlanCreated");
        assert_eq!(*consumer_knot_name, "plan-watcher");
        assert_eq!(*consumer_loom, "consumer-loom");
        assert_eq!(*seq, 0, "singleton group should dispatch with seq 0");
    }

    /// Producer in a different loom from the loom-level subscription —
    /// no dispatch.
    #[test]
    fn dispatch_agent_events_loom_level_subscription_no_match_different_loom() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        // Producer is in review-loom, consumer listens for planning-loom events
        let producer_loom = build_loom(
            "review-loom",
            vec![build_producer_knot("reviewer")],
        );

        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "planning-loom", // subscribed to a different loom
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        let event_content = concat!(
            "```markdown\n",
            "---\n",
            "event: PlanCreated\n",
            "plan: PLAN-001\n",
            "description: Test plan\n",
            "---\n",
            "```",
        );

        let output = Ok(AgentOutput {
            stdout: event_content.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("review-loom".to_string()),
            knot_id: KnotId("reviewer".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let dispatched = dispatches.lock().unwrap();
        assert!(
            dispatched.is_empty(),
            "loom-level subscription should not match a different loom, got {} events",
            dispatched.len()
        );
    }

    /// Both knot-level and loom-level consumers for the same event
    /// from the same producer — both receive the dispatch.
    #[test]
    fn dispatch_agent_events_mixed_knot_and_loom_subscriptions() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "planning-loom",
            vec![build_producer_knot("plan-creator")],
        );

        // Consumer 1: knot-level subscription (targets plan-creator directly)
        let knot_consumer = build_consumer_knot(
            "plan-watcher",
            "plan-creator",
            "PlanCreated",
            "When a plan is created.",
        );
        // Consumer 2: loom-level subscription (targets planning-loom)
        let loom_consumer = build_consumer_knot(
            "plan-auditor",
            "planning-loom",
            "PlanCreated",
            "When a plan is created.",
        );

        let consumer_loom = build_loom(
            "consumer-loom",
            vec![knot_consumer, loom_consumer],
        );

        let event_content = concat!(
            "```markdown\n",
            "---\n",
            "event: PlanCreated\n",
            "plan: PLAN-001\n",
            "description: Test plan\n",
            "---\n",
            "```",
        );

        let output = Ok(AgentOutput {
            stdout: event_content.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("planning-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let dispatched = dispatches.lock().unwrap();
        assert_eq!(
            dispatched.len(),
            2,
            "both knot-level and loom-level consumers should dispatch, got {} events",
            dispatched.len()
        );

        // Verify both consumers received the event
        let consumer_names: Vec<&String> =
            dispatched.iter().map(|(_, name, _, _, _)| name).collect();
        assert!(
            consumer_names.contains(&&"plan-watcher".to_string()),
            "knot-level consumer should receive dispatch"
        );
        assert!(
            consumer_names.contains(&&"plan-auditor".to_string()),
            "loom-level consumer should receive dispatch"
        );
    }

    /// Build ProcessStrand with a real temp rig directory so the context
    /// provider can scan for pending event files.
    #[allow(clippy::type_complexity)]
    fn build_process_strand_with_rig(
        looms: Vec<Loom>,
        agent_runner: Arc<MockAgentRunner>,
    ) -> (
        ProcessStrand,
        Arc<Mutex<Vec<LoomEvent>>>,
        Arc<Mutex<Vec<TieOff>>>,
        Arc<Mutex<HashMap<String, String>>>,
        Arc<Mutex<Vec<(crate::domain::events::AgentEvent, String, String, String, u32)>>>,
        LoomStore,
        TempDir,
        Arc<crate::adapters::outbound::disk_event_queue::DiskBackedEventQueue>,
    ) {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        std::fs::create_dir(&rig_dir).unwrap();

        let store = LoomStore::new();
        for loom in looms {
            store.register(loom);
        }

        let (log_port, log_events) = MockLoomLogPort::new();
        let (tie_off_sink, tie_off_appends, tie_off_content) =
            TrackingTieOffSink::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();
        let (event_dispatcher, dispatches) = MockEventDispatcher::new();

        // Plan 099: the pending-event visibility reads queue entries,
        // so the use case is wired with a real disk-backed queue.
        let queue = Arc::new(
            crate::adapters::outbound::disk_event_queue::DiskBackedEventQueue::new(
                crate::domain::knot_file::derive_runtime_root(&rig_dir)
                    .join("events"),
            ),
        );

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let runner_for_use_case = agent_runner.clone();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(log_port),
            runner_for_use_case as Arc<dyn AgentRunner>,
            Arc::new(tie_off_sink),
            RigAgentConfig::default_config(),
            rig_dir.clone(),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(event_dispatcher),
            Some(queue.clone()
                as Arc<dyn crate::domain::events::StrandQueueAccessor>),
        );

        (use_case, log_events, tie_off_appends, tie_off_content, dispatches, store, dir, queue)
    }

    /// Seed a pending Event-delivery entry into `queue` — the plan 099
    /// form of "an event is in flight to the consumer".
    fn seed_pending_delivery(
        queue: &crate::adapters::outbound::disk_event_queue::DiskBackedEventQueue,
        event_id: &str,
        producer: &str,
        consumer_loom: &str,
        consumer_knot: &str,
    ) {
        use crate::application::ports::StrandEventQueue;
        use crate::domain::pending_event::{EventDelivery, PendingEvent};
        let mut payload = std::collections::BTreeMap::new();
        payload.insert(
            "description".to_string(),
            format!("{} payload", event_id),
        );
        let delivery = EventDelivery {
            event_id: event_id.to_string(),
            producer_knot: producer.to_string(),
            producer_loom: "producer-loom".to_string(),
            original_strand: Some("project/plans/x.md".to_string()),
            body: None,
            payload,
        };
        let entry = PendingEvent::from_delivery(
            delivery,
            &LoomId(consumer_loom.to_string()),
            &KnotId(consumer_knot.to_string()),
        );
        queue.push_or_replace(entry);
    }

    /// Helper: create a dispatched event file in the rig directory.
    fn create_pending_event_file(
        rig_dir: &std::path::Path,
        consumer_loom: &str,
        event_id: &str,
        target_knot: &str,
        description: Option<&str>,
        filename: &str,
    ) {
        // Event files live under the runtime root (not in the rig dir).
        let event_dir = crate::domain::knot_file::derive_runtime_root(rig_dir)
            .join(consumer_loom)
            .join(event_id);
        std::fs::create_dir_all(&event_dir).unwrap();

        let mut lines = vec![
            "---".to_string(),
            format!("event-id: {}", event_id),
            format!("target-knot: {}", target_knot),
            "timestamp: 2026-07-14T10:00:00Z".to_string(),
        ];
        if let Some(desc) = description {
            lines.push(format!("description: {}", desc));
        }
        lines.push("---".to_string());
        lines.push(String::new());
        lines.push(format!("## Event: {} from {}", event_id, target_knot));

        std::fs::write(event_dir.join(filename), lines.join("\n")).unwrap();
    }

    /// ProcessStrand execution test: the prompt contains both emission
    /// instructions and pending events when event files exist on disk.
    #[test]
    fn prompt_contains_pending_events_when_files_exist() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "Emit when a plan is created.",
            )],
        );

        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, _dispatches, _store, _temp_dir, queue) =
            build_process_strand_with_rig(vec![producer_loom, consumer_loom], runner.clone());

        // A PlanCreated delivery is in flight to the consumer — the
        // plan 099 form of a pending event (queue entry, not file).
        seed_pending_delivery(
            &queue,
            "PlanCreated",
            "plan-creator",
            "consumer-loom",
            "plan-watcher",
        );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Inspect the captured prompt
        let contexts = runner.get_captured_contexts();
        assert!(!contexts.is_empty(), "agent should have been called");
        let prompt = format!("{}\n\n{}", contexts[0].system_prompt, contexts[0].prompt);

        // Should contain emission instructions
        assert!(
            prompt.contains("# Subscriber Events"),
            "prompt should contain Agent Events heading: {}",
            prompt
        );
        assert!(
            prompt.contains("`PlanCreated`"),
            "prompt should contain event-id: {}",
            prompt
        );

        // Should contain the queued events section (plan 097: queue-backed,
        // metadata-only — count + path, no description carry-over)
        assert!(
            prompt.contains("## Queued Events"),
            "prompt should contain Queued Events section: {}",
            prompt
        );
        assert!(
            !prompt.contains("Previous plan for feature X"),
            "prompt must not carry the frontmatter description: {}",
            prompt
        );
        assert!(
            prompt.contains("event:plan-creator/PlanCreated"),
            "prompt should contain the queued entry descriptor: {}",
            prompt
        );
    }

    /// ProcessStrand execution test: when no pending event files exist,
    /// the prompt contains only emission instructions (no Pending Events section).
    #[test]
    fn prompt_no_pending_events_when_no_files_exist() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "Emit when a plan is created.",
            )],
        );

        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, _dispatches, _store, _temp_dir, _queue) =
            build_process_strand_with_rig(vec![producer_loom, consumer_loom], runner.clone());

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let contexts = runner.get_captured_contexts();
        assert!(!contexts.is_empty(), "agent should have been called");
        let prompt = format!("{}\n\n{}", contexts[0].system_prompt, contexts[0].prompt);

        // Should contain emission instructions
        assert!(
            prompt.contains("# Subscriber Events"),
            "prompt should contain Agent Events heading: {}",
            prompt
        );

        // Should NOT contain pending events section (no files on disk)
        assert!(
            !prompt.contains("## Pending Events"),
            "prompt should NOT contain Pending Events section when no files exist: {}",
            prompt
        );
    }

    /// Refactor verification: existing event enforcement flow still works.
    /// The KnotEventsMissing path uses build_ctx.all_knots correctly.
    #[test]
    fn event_enforcement_flow_unchanged() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "Emit when a plan is created.",
            )],
        );

        // Agent output with no events — should trigger enforcement
        let output = Ok(AgentOutput {
            stdout: "Plan created, no events emitted.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, log_events, _tie_off_appends, _content, _dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Verify KnotEventsMissing was logged
        let events = log_events.lock().unwrap();
        let has_missing = events.iter().any(|e| {
            matches!(e, LoomEvent::KnotEventsMissing { .. })
        });
        assert!(
            has_missing,
            "KnotEventsMissing should be logged when no events are emitted"
        );
    }

    // ── Plan 097 phase 4: queue-busy observation ─────────────────

    /// Seed a queue entry shaped like a dispatched event file (the
    /// parent directory name is the event type; the file name starts
    /// with `event-`) so `count_event_types` picks it up.
    fn seed_queue_event(queue: &InMemoryEventQueue, n: u32, event_id: &str) {
        queue.push(PendingEvent {
            id: PendingEventId(format!("seed-{event_id}-{n}")),
            kind: "Created".to_string(),
            loom_id: "consumer-loom".to_string(),
            knot_id: "plan-watcher".to_string(),
            strand_path: format!(
                "/rig/tie-offs/rig/consumer-loom/{event_id}/event-{n}.md"
            ),
            queued_at: "2026-10-18T10:00:00".to_string(),
            delivery: None,
        });
    }

    /// The shared queue net-gained same-type entries during the session
    /// (1 at session start, 3 at dispatch) → the EventsDispatched line
    /// carries `queue-busy=PlanCreated:2`.
    #[test]
    fn dispatch_queue_busy_note_when_queue_grew_during_session() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );
        let runner = Arc::new(MockAgentRunner::new(Ok(AgentOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        })));
        let (mut use_case, _log_events, _tie_off_appends, _content, _dispatches, store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        // Queue at dispatch time holds 3 PlanCreated entries; the
        // session-start baseline captured 1 — two were gained during
        // the session.
        let queue = InMemoryEventQueue::new();
        for n in 1..=3 {
            seed_queue_event(&queue, n, "PlanCreated");
        }
        use_case.strand_queue =
            Some(Arc::new(queue) as Arc<dyn StrandQueueAccessor>);

        let producer = store
            .get(&LoomId("producer-loom".to_string()))
            .and_then(|loom| {
                loom.knots
                    .into_iter()
                    .find(|k| k.id == KnotId("plan-creator".to_string()))
            })
            .expect("producer knot");
        let before: std::collections::HashMap<String, usize> =
            std::collections::HashMap::from([("PlanCreated".to_string(), 1)]);

        let content = concat!(
            "Plan created.\n",
            "\n",
            "```markdown\n",
            "---\n",
            "event: PlanCreated\n",
            "occurred: true\n",
            "plan: PLAN-001\n",
            "---\n",
            "```",
        );
        let event = use_case
            .dispatch_agent_events(
                content,
                &producer,
                &LoomId("producer-loom".to_string()),
                &StrandPath(strand_path),
                Some(&before),
            )
            .expect("dispatch ok")
            .expect("an event was dispatched");
        // The rendered log line carries the note.
        let line = crate::adapters::service_log::render_loom_event_line(&event);
        let LoomEvent::EventsDispatched { queue_busy, dispatches, .. } = event else {
            panic!("expected EventsDispatched, got line: {line}");
        };
        assert!(!dispatches.is_empty());
        assert_eq!(queue_busy, vec![("PlanCreated".to_string(), 2)]);
        assert!(
            line.contains("queue-busy=PlanCreated:2"),
            "the EventsDispatched line must carry the queue-busy note: {line}"
        );
    }

    /// The queue held the same count at dispatch as at session start →
    /// no note (the line stays format-stable).
    #[test]
    fn dispatch_queue_busy_no_note_when_queue_did_not_grow() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );
        let runner = Arc::new(MockAgentRunner::new(Ok(AgentOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        })));
        let (mut use_case, _log_events, _tie_off_appends, _content, _dispatches, store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let queue = InMemoryEventQueue::new();
        seed_queue_event(&queue, 1, "PlanCreated");
        use_case.strand_queue =
            Some(Arc::new(queue) as Arc<dyn StrandQueueAccessor>);

        let producer = store
            .get(&LoomId("producer-loom".to_string()))
            .and_then(|loom| {
                loom.knots
                    .into_iter()
                    .find(|k| k.id == KnotId("plan-creator".to_string()))
            })
            .expect("producer knot");
        let before: std::collections::HashMap<String, usize> =
            std::collections::HashMap::from([("PlanCreated".to_string(), 1)]);

        let content = concat!(
            "```markdown\n",
            "---\n",
            "event: PlanCreated\n",
            "occurred: true\n",
            "---\n",
            "```",
        );
        let event = use_case
            .dispatch_agent_events(
                content,
                &producer,
                &LoomId("producer-loom".to_string()),
                &StrandPath(strand_path),
                Some(&before),
            )
            .expect("dispatch ok")
            .expect("an event was dispatched");
        let line = crate::adapters::service_log::render_loom_event_line(&event);
        let LoomEvent::EventsDispatched { queue_busy, .. } = event else {
            panic!("expected EventsDispatched, got line: {line}");
        };
        assert!(
            queue_busy.is_empty(),
            "no queue-busy note when the queue did not grow: {queue_busy:?}"
        );
        assert!(
            !line.contains("queue-busy"),
            "the format-stable line must not mention queue-busy: {line}"
        );
    }

    /// No wired queue (the fixture default) → no observation, no note,
    /// even when a baseline was supplied.
    #[test]
    fn dispatch_queue_busy_no_note_without_queue() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );
        let runner = Arc::new(MockAgentRunner::new(Ok(AgentOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        })));
        let (use_case, _log_events, _tie_off_appends, _content, _dispatches, store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);
        assert!(use_case.strand_queue.is_none());

        let producer = store
            .get(&LoomId("producer-loom".to_string()))
            .and_then(|loom| {
                loom.knots
                    .into_iter()
                    .find(|k| k.id == KnotId("plan-creator".to_string()))
            })
            .expect("producer knot");
        let before: std::collections::HashMap<String, usize> =
            std::collections::HashMap::from([("PlanCreated".to_string(), 5)]);

        let content = concat!(
            "```markdown\n",
            "---\n",
            "event: PlanCreated\n",
            "occurred: true\n",
            "---\n",
            "```",
        );
        let event = use_case
            .dispatch_agent_events(
                content,
                &producer,
                &LoomId("producer-loom".to_string()),
                &StrandPath(strand_path),
                Some(&before),
            )
            .expect("dispatch ok")
            .expect("an event was dispatched");
        let LoomEvent::EventsDispatched { queue_busy, .. } = event else {
            panic!("expected EventsDispatched, got {event:?}");
        };
        assert!(queue_busy.is_empty());
    }
}

// ── Phase 6: TieOff Event Metadata in Append Tests ─────────────────────

#[cfg(test)]
mod tieoff_event_metadata_tests {
    use super::*;
    use crate::adapters::outbound::tieoff_sink::FileSystemTieOffSink;
    use crate::domain::entities::TieOffStatus;
    use tempfile::TempDir;

    #[test]
    fn append_with_event_metadata_includes_structured_fields() {
        let dir = TempDir::new().unwrap();
        let sink = FileSystemTieOffSink::new(dir.path().to_path_buf());
        let file_path = dir.path().join("consumer-tie-off.md");

        let tie_off = TieOff {
            content: "Consumer agent response".to_string(),
            path: TieOffPath(file_path.clone()),
            status: TieOffStatus::Produced,
            knot_name: Some("event-consumer".to_string()),
            event_type: Some("Created".to_string()),
            strand_path: Some(
                "tie-offs/rig/consumer-loom/PlanCreated/event-2026-07-09T12-00-00Z.md"
                    .to_string(),
            ),
            timestamp: Some("2026-07-09T12:05:00Z".to_string()),
            agent_events: Vec::new(),
            event_metadata: EventMetadata {
                event_id: Some("PlanCreated".to_string()),
                source_knot: Some("plan-creator".to_string()),
                original_strand: Some("001-feature.md".to_string()),
            },
            session_id: None,
        };

        sink.append(tie_off).unwrap();
        let content =
            std::fs::read_to_string(&file_path).unwrap();

        // Plan 099: the structured trace fields ride the one header
        // line.
        assert!(
            content.contains("event-id=PlanCreated"),
            "should contain event field: {}",
            content
        );
        assert!(
            content.contains("source=plan-creator"),
            "should contain source field: {}",
            content
        );
        assert!(
            content.contains("original-strand=001-feature.md"),
            "should contain original-strand field: {}",
            content
        );
        // Regular header fields still present
        assert!(
            content.contains("## knot=event-consumer event=Created"),
            "should contain standard header: {}",
            content
        );
        assert!(
            content.contains("timestamp=2026-07-09T12:05:00Z"),
            "should contain timestamp: {}",
            content
        );
    }

    #[test]
    fn append_without_event_metadata_has_no_extra_fields() {
        let dir = TempDir::new().unwrap();
        let sink = FileSystemTieOffSink::new(dir.path().to_path_buf());
        let file_path = dir.path().join("normal-tie-off.md");

        let tie_off = TieOff {
            content: "Normal response".to_string(),
            path: TieOffPath(file_path.clone()),
            status: TieOffStatus::Produced,
            knot_name: Some("normal-knot".to_string()),
            event_type: Some("Created".to_string()),
            strand_path: Some("strands/input.md".to_string()),
            timestamp: Some("2026-07-09T12:00:00Z".to_string()),
            agent_events: Vec::new(),
            event_metadata: EventMetadata::default(),
            session_id: None,
        };

        sink.append(tie_off).unwrap();
        let content =
            std::fs::read_to_string(&file_path).unwrap();

        // Should NOT contain the event trace fields (the header's
        // event= is the run label, not a trace emission).
        assert!(
            !content.contains("source="),
            "should NOT contain source field: {}",
            content
        );
        assert!(
            !content.contains("original-strand="),
            "should NOT contain original-strand field: {}",
            content
        );
        // Standard header still present
        assert!(
            content.contains("## knot=normal-knot event=Created"),
            "should contain standard header"
        );
    }

    #[test]
    fn append_with_partial_event_metadata_only_shows_set_fields() {
        let dir = TempDir::new().unwrap();
        let sink = FileSystemTieOffSink::new(dir.path().to_path_buf());
        let file_path = dir.path().join("partial-tie-off.md");

        let tie_off = TieOff {
            content: "Response".to_string(),
            path: TieOffPath(file_path.clone()),
            status: TieOffStatus::Produced,
            knot_name: Some("consumer".to_string()),
            event_type: Some("Created".to_string()),
            strand_path: Some("event-file.md".to_string()),
            timestamp: Some("2026-07-09T12:00:00Z".to_string()),
            agent_events: Vec::new(),
            event_metadata: EventMetadata {
                event_id: Some("PlanCreated".to_string()),
                source_knot: None,
                original_strand: None,
            },
            session_id: None,
        };

        sink.append(tie_off).unwrap();
        let content =
            std::fs::read_to_string(&file_path).unwrap();

        // Only event_id should be present
        assert!(
            content.contains("event-id=PlanCreated"),
            "should contain event field: {}",
            content
        );
        assert!(
            !content.contains("source="),
            "should NOT contain source when not set: {}",
            content
        );
    }
}

// ── Phase 6: Event Metadata and Tie-Off Integration Tests ─────────────

#[cfg(test)]
mod phase6_integration_tests {
    use super::*;
    use crate::domain::entities::{KnotId, LoomId, PromptTemplate};
    use crate::application::ports::AgentOutput;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    use super::super::test_fixtures::{
        build_knot, build_loom, default_profile,
        MockAgentRunner, MockEventDispatcher, MockGitVersioningPort,
        MockLoomLogPort, MockModelRegistry, MockProfileRepository,
        MockRigLogPort, MockStrandFileChecker, TrackingTieOffSink,
    };

    // ── Helpers ──────────────────────────────────────────────────────

    /// Build a consumer knot with EventUri strand source.
    fn build_event_consumer_knot(
        id: &str,
        producer_knot: &str,
        event_id: &str,
    ) -> Knot {
        Knot {
            id: KnotId(id.to_string()),
            agent_profile_ref: "fast".to_string(),
            prompt_template: PromptTemplate {
                instructions: "React to events.".to_string(),
            },
            git_versioned: true,
            strand_source: StrandSource::EventUri {
                producer_knot: producer_knot.to_string(),
                event_id: event_id.to_string(),
            },
            event_description: Some(format!("When {event_id} occurs.")),
            skills: Vec::new(),
        }
    }

    /// Build a normal Filesystem knot.
    fn build_filesystem_knot(id: &str) -> Knot {
        build_knot(id)
    }

    /// Write an event file at the given directory with the given frontmatter.
    fn write_event_file(
        dir: &TempDir,
        event_id: &str,
        producer_knot: &str,
        original_strand: Option<&str>,
    ) -> PathBuf {
        let mut content = String::from("---\n");
        content.push_str(&format!("event-id: {}\n", event_id));
        content.push_str(&format!("target-knot: {}\n", producer_knot));
        if let Some(orig) = original_strand {
            content.push_str(&format!("original-strand: {}\n", orig));
        }
        content.push_str("timestamp: 2026-07-09T12:00:00Z\n");
        content.push_str("---\n\n");
        content.push_str(&format!(
            "## Event: {} from {}\n\nBody",
            event_id, producer_knot
        ));
        let filename = format!("event-2026-07-09T12-00-00Z.md");
        let path = dir.path().join(&filename);
        std::fs::write(&path, &content).unwrap();
        path
    }

    /// Build ProcessStrand with tracking tie-off sink.
    fn build_process_strand_with_tracking(
        looms: Vec<Loom>,
        agent_runner: Arc<MockAgentRunner>,
    ) -> (
        ProcessStrand,
        Arc<Mutex<Vec<TieOff>>>,
        Arc<Mutex<HashMap<String, String>>>,
        LoomStore,
    ) {
        let store = LoomStore::new();
        for loom in looms {
            store.register(loom);
        }

        let (log_port, _log_events) = MockLoomLogPort::new();
        let (tie_off_sink, tie_off_appends, tie_off_content) =
            TrackingTieOffSink::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let runner_for_use_case = agent_runner.clone();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(log_port),
            runner_for_use_case as Arc<dyn AgentRunner>,
            Arc::new(tie_off_sink),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        (use_case, tie_off_appends, tie_off_content, store)
    }

    // ── Tests: Event-triggered consumer knot produces tie-off with event metadata ──

    /// When a consumer knot processes an event file (dispatched by
    /// intent-based routing event file), extract_event_metadata()
    /// populates EventMetadata from the frontmatter. The tie-off
    /// append includes structured event fields.
    #[test]
    fn event_triggered_consumer_knot_produces_tieoff_with_event_metadata() {
        let dir = TempDir::new().unwrap();
        let event_file = write_event_file(
            &dir,
            "PlanCreated",
            "plan-creator",
            Some("001-feature.md"),
        );

        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_event_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
            )],
        );

        let output = Ok(AgentOutput {
            stdout: "Plan watched and validated.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, tie_off_appends, _content, _store) =
            build_process_strand_with_tracking(vec![consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("consumer-loom".to_string()),
            knot_id: KnotId("plan-watcher".to_string()),
            strand_path: StrandPath(event_file.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Tie-off should be appended with event metadata
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(
            appends.len(),
            1,
            "should have appended exactly 1 tie-off"
        );
        let appended = &appends[0];
        assert!(
            appended.event_metadata.is_some(),
            "tie-off should have event metadata for event-triggered strand"
        );
        assert_eq!(
            appended.event_metadata.event_id.as_deref(),
            Some("PlanCreated")
        );
        assert_eq!(
            appended.event_metadata.source_knot.as_deref(),
            Some("plan-creator")
        );
        assert_eq!(
            appended.event_metadata.original_strand.as_deref(),
            Some("001-feature.md")
        );
    }

    // ── Tests: Filesystem knot produces tie-off without event metadata ──

    /// When a normal Filesystem knot processes a regular strand file
    /// (not an event file), extract_event_metadata() returns None
    /// and the tie-off has no event metadata.
    #[test]
    fn filesystem_knot_produces_tieoff_without_event_metadata() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("prd.md");
        std::fs::write(&strand_path, "Plan for feature X").unwrap();

        let loom = build_loom(
            "review-loom",
            vec![build_filesystem_knot("reviewer")],
        );

        let output = Ok(AgentOutput {
            stdout: "Reviewed.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, tie_off_appends, _content, _store) =
            build_process_strand_with_tracking(vec![loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("review-loom".to_string()),
            knot_id: KnotId("reviewer".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Tie-off should be appended WITHOUT event metadata
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(
            appends.len(),
            1,
            "should have appended exactly 1 tie-off"
        );
        let appended = &appends[0];
        assert!(
            appended.event_metadata.is_none(),
            "tie-off should NOT have event metadata for filesystem strand"
        );
    }

    // ── Tests: Partial event metadata preserved ──

    /// When an event file has only event-id (no target-knot, no
    /// original-strand), the tie-off preserves only the fields
    /// that were present.
    #[test]
    fn partial_event_metadata_preserved() {
        let dir = TempDir::new().unwrap();
        let event_file = write_event_file(
            &dir,
            "PlanCreated",
            "plan-creator",
            None, // no original-strand
        );

        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_event_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
            )],
        );

        let output = Ok(AgentOutput {
            stdout: "Watched.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, tie_off_appends, _content, _store) =
            build_process_strand_with_tracking(vec![consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("consumer-loom".to_string()),
            knot_id: KnotId("plan-watcher".to_string()),
            strand_path: StrandPath(event_file.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1);
        let appended = &appends[0];
        assert!(appended.event_metadata.is_some());
        // event-id is present
        assert_eq!(
            appended.event_metadata.event_id.as_deref(),
            Some("PlanCreated")
        );
        // source_knot is present (mapped from target-knot in frontmatter)
        assert_eq!(
            appended.event_metadata.source_knot.as_deref(),
            Some("plan-creator")
        );
        // original_strand is None (not in frontmatter)
        assert!(appended.event_metadata.original_strand.is_none());
    }

    // ── Tests: AgentEvent target_knot derived from producing knot ──

    /// In the dispatch flow, the producing knot's ID is known from
    /// the ProcessStrand context (the knot executing the strand).
    /// It is passed as `producer_knot` to `dispatch()`, which writes
    /// it into the event file frontmatter. The AgentEvent struct
    /// no longer carries a `target_knot` field — it is derived at
    /// dispatch time from the executing knot's ID.
    #[test]
    fn agent_event_target_knot_derived_from_producing_knot() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        // Producer loom with a producer knot
        let producer_loom = build_loom(
            "producer-loom",
            vec![build_filesystem_knot("plan-creator")],
        );

        // Consumer loom with EventUri knot
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_event_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
            )],
        );

        // Producer emits an event (no target-knot in event block —
        // it's derived from context)
        let output_content = concat!(
            "Plan created.\n",
            "\n",
            "```markdown\n",
            "---\n",
            "event: PlanCreated\n",
            "plan: PLAN-001\n",
            "---\n",
            "```",
        );
        let output = Ok(AgentOutput {
            stdout: output_content.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _tie_off_appends, _content, _store) =
            build_process_strand_with_tracking(
                vec![producer_loom, consumer_loom],
                runner,
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Verify the agent event does NOT contain target_knot.
        // The Event struct has no target_knot field — only event_id
        // and payload. The producing knot's ID is available from
        // the ProcessStrand context (knot.id.0 == "plan-creator"),
        // not from the event data itself.
        let parsed_events =
            crate::domain::tieoff_parser::extract_agent_events(
                output_content,
            );
        assert_eq!(parsed_events.len(), 1);
        let parsed = &parsed_events[0];
        assert_eq!(parsed.event_id, "PlanCreated");
        // target-knot should NOT be in the payload (it's derived from context)
        assert!(
            !parsed.payload.contains_key("target-knot"),
            "agent event should NOT contain target-knot in payload"
        );
        // The producing knot is known from context ("plan-creator"),
        // which matches knot.id.0
    }
}

// ── Phase 3: Event Enforcement Tests ──────────────────────────────────

#[cfg(test)]
mod event_enforcement_tests {
    use super::*;
    use crate::application::ports::{AgentInvocationMetadata, AgentOutput};
    use crate::domain::entities::{KnotId, LoomId, PromptTemplate};
    use crate::domain::value_objects::StrandSource;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::Mutex;
    use tempfile::TempDir;

    use super::super::test_fixtures::{
        build_knot, build_loom, default_profile, MockAgentRunner,
        MockEventDispatcher, MockGitVersioningPort, MockLoomLogPort,
        MockModelRegistry, MockProfileRepository, MockRigLogPort,
        MockStrandFileChecker, TrackingTieOffSink,
    };

    /// Build a knot that listens for events from another knot.
    fn build_consumer_knot(
        id: &str,
        target_knot: &str,
        event_id: &str,
        event_desc: &str,
    ) -> Knot {
        Knot {
            id: KnotId(id.to_string()),
            agent_profile_ref: "fast".to_string(),
            prompt_template: PromptTemplate {
                instructions: "React to events.".to_string(),
            },
            git_versioned: false,
            strand_source: StrandSource::EventUri {
                producer_knot: target_knot.to_string(),
                event_id: event_id.to_string(),
            },
            event_description: Some(event_desc.to_string()),
            skills: Vec::new(),
        }
    }

    /// Build a producer knot with no event subscriptions.
    fn build_producer_knot(id: &str) -> Knot {
        use crate::application::usecases::test_fixtures::build_knot;
        build_knot(id)
    }

    /// Build ProcessStrand with a tracking event dispatcher.
    #[allow(clippy::type_complexity)]
    fn build_enforcement_strand(
        looms: Vec<Loom>,
        agent_runner: Arc<MockAgentRunner>,
    ) -> (
        ProcessStrand,
        Arc<Mutex<Vec<LoomEvent>>>,
        Arc<Mutex<Vec<(crate::domain::events::AgentEvent, String, String, String, u32)>>>,
        LoomStore,
        Arc<Mutex<Vec<crate::domain::entities::TieOff>>>,
    ) {
        let store = LoomStore::new();
        for loom in looms {
            store.register(loom);
        }

        let (log_port, log_events) = MockLoomLogPort::new();
        let (tie_off_sink, tie_off_appends, _) =
            crate::application::usecases::test_fixtures::TrackingTieOffSink::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();
        let (event_dispatcher, dispatches) = MockEventDispatcher::new();

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let runner_for_use_case = agent_runner.clone();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(log_port),
            runner_for_use_case as Arc<dyn AgentRunner>,
            Arc::new(tie_off_sink),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(event_dispatcher),
            None,
        );

        (use_case, log_events, dispatches, store, tie_off_appends)
    }

    fn ok_output_with_sid(stdout: &str, sid: &str) -> AgentOutput {
        use crate::application::ports::AgentInvocationMetadata;
        AgentOutput {
            stdout: stdout.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some(sid.to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        }
    }

    fn event_block(event_id: &str) -> String {
        format!(
            "```markdown\n---\nevent: {event_id}\noccurred: true\n---\n\nEvent body.\n```"
        )
    }

    fn event_occurred_false_block(event_id: &str) -> String {
        format!(
            "```markdown\n---\nevent: {event_id}\noccurred: false\ndescription: Did not occur\n---\n```"
        )
    }

    /// No consumers listening for events from this knot — enforcement
    /// is skipped entirely (no KnotEventsMissing logged).
    #[test]
    fn process_strand_enforcement_no_consumers_skipped() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );

        let output = Ok(AgentOutput {
            stdout: "Just normal output, no events.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, log_events, _dispatches, _store, _tie_off_appends) =
            build_enforcement_strand(vec![producer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // No KnotEventsMissing should be logged
        let events = log_events.lock().unwrap();
        let missing_count = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .count();
        assert_eq!(
            missing_count, 0,
            "no enforcement when there are no consumers"
        );
    }

    /// Agent emits events in tie-off — enforcement is skipped.
    #[test]
    fn process_strand_enforcement_events_present_skipped() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        let event_content = concat!(
            "Plan created successfully.\n",
            "\n",
            "```markdown\n",
            "---\n",
            "event: PlanCreated\n",
            "plan: PLAN-001\n",
            "---\n",
            "```",
        );
        let output = Ok(AgentOutput {
            stdout: event_content.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, log_events, _dispatches, _store, _tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner,
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // No KnotEventsMissing should be logged
        let events = log_events.lock().unwrap();
        let missing_count = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .count();
        assert_eq!(missing_count, 0, "no enforcement when events are present");
    }

    /// Agent emits `occurred: false` — enforcement is skipped (valid outcome).
    #[test]
    fn process_strand_enforcement_occurred_false_skipped() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        let output = Ok(AgentOutput {
            stdout: event_occurred_false_block("PlanCreated"),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, log_events, _dispatches, _store, _tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner,
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // No KnotEventsMissing should be logged
        let events = log_events.lock().unwrap();
        let missing_count = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .count();
        assert_eq!(
            missing_count,
            0,
            "no enforcement when occurred: false is emitted"
        );
    }

    /// No events emitted, consumers exist — KnotEventsMissing is logged
    /// and follow-up is attempted.
    #[test]
    fn process_strand_enforcement_missing_events_logs_and_retries() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        // First call: normal output with no events
        // Second call (follow-up): also no events (mock returns same)
        let output = Ok(AgentOutput {
            stdout: "Just normal output, no events.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        });
        let runner = Arc::new(MockAgentRunner::new(output.clone()));

        let (use_case, log_events, _dispatches, _store, _tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner,
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // KnotEventsMissing should be logged
        let events = log_events.lock().unwrap();
        let missing_events: Vec<&LoomEvent> = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .collect();
        assert!(
            !missing_events.is_empty(),
            "KnotEventsMissing should be logged when events are missing"
        );

        // Verify the KnotEventsMissing carries expected event IDs and,
        // in the zero-block case, missing = expected (plan 091).
        if let LoomEvent::KnotEventsMissing {
            expected_events,
            missing_events,
            ..
        } = missing_events[0]
        {
            assert!(
                expected_events.contains(&"PlanCreated".to_string()),
                "expected_events should contain PlanCreated"
            );
            assert!(
                missing_events.contains(&"PlanCreated".to_string()),
                "missing_events should contain PlanCreated (zero-block case): {:?}",
                missing_events
            );
        }
    }

    /// Follow-up produces events — they are dispatched to consumers.
    #[test]
    fn process_strand_enforcement_followup_produces_events_dispatched() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        // First call: normal output with no events
        // Second call (follow-up): produces an event
        let first_output = AgentOutput {
            stdout: "Just normal output, no events.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        };
        let followup_output = AgentOutput {
            stdout: event_block("PlanCreated"),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        };
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![
            Ok(first_output),
            Ok(followup_output),
        ]));

        let (use_case, log_events, dispatches, _store, _tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner,
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Event should have been dispatched from follow-up
        let dispatched = dispatches.lock().unwrap();
        assert_eq!(
            dispatched.len(),
            1,
            "follow-up event should be dispatched"
        );
        assert_eq!(dispatched[0].0.event_id, "PlanCreated");
        assert_eq!(dispatched[0].1, "plan-watcher");

        // Only one KnotEventsMissing (the initial detection),
        // not a second one (since follow-up produced events)
        let events = log_events.lock().unwrap();
        let missing_count = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .count();
        assert_eq!(
            missing_count, 1,
            "only one KnotEventsMissing when follow-up succeeds"
        );
    }

    /// Plan 102: the event-enforcement follow-up re-injects the run's
    /// listener context — the new two-block shape (`# Tie-Off` first,
    /// then `# Subscriber Events`) reaches the follow-up prompt.
    #[test]
    fn process_strand_enforcement_followup_carries_two_block_shape() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        // First call: normal output with no events (triggers
        // enforcement); second call (follow-up): produces the event.
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![
            Ok(ok_output_with_sid("Just normal output, no events.", "sess-test")),
            Ok(ok_output_with_sid(&event_block("PlanCreated"), "sess-test")),
        ]));

        let (use_case, _log_events, dispatches, _store, _tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner.clone(),
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // The follow-up event was dispatched — the follow-up ran.
        let dispatched = dispatches.lock().unwrap();
        assert_eq!(dispatched.len(), 1, "follow-up event should be dispatched");

        // Two executions: the first turn and the enforcement follow-up.
        let contexts = runner.get_captured_contexts();
        assert!(
            contexts.len() >= 2,
            "the follow-up must be a second execution"
        );
        let followup_prompt = &contexts[1].prompt;
        // The follow-up prompt carries the new two-block shape: the
        // unconditional `# Tie-Off` block first, then the consumer-gated
        // `# Subscriber Events` block.
        assert!(
            followup_prompt.contains("# Tie-Off"),
            "follow-up prompt should carry the tie-off block: {}",
            followup_prompt
        );
        assert!(
            followup_prompt.contains("## Tie-Off Contract"),
            "follow-up prompt should carry the universal contract: {}",
            followup_prompt
        );
        assert!(
            followup_prompt.contains("# Subscriber Events"),
            "follow-up prompt should carry the subscriber events block: {}",
            followup_prompt
        );
        let tie_off_pos = followup_prompt.find("# Tie-Off").unwrap();
        let listener_pos = followup_prompt.find("# Subscriber Events").unwrap();
        assert!(
            tie_off_pos < listener_pos,
            "# Tie-Off must precede # Subscriber Events in the follow-up"
        );
        assert!(
            followup_prompt.contains("PlanCreated"),
            "follow-up prompt should name the missing event: {}",
            followup_prompt
        );
    }

    /// Follow-up still produces no events — second KnotEventsMissing logged.
    #[test]
    fn process_strand_enforcement_followup_still_missing_logs_twice() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        // First and second calls both return no events
        let output = AgentOutput {
            stdout: "Just normal output, no events.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        };
        let runner = Arc::new(MockAgentRunner::new(Ok(output)));

        let (use_case, log_events, _dispatches, _store, _tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner,
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Two KnotEventsMissing entries (initial + follow-up still missing)
        let events = log_events.lock().unwrap();
        let missing: Vec<&LoomEvent> = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .collect();
        assert_eq!(
            missing.len(),
            2,
            "two KnotEventsMissing when follow-up also produces no events"
        );

        // Plan 091: the second entry still names the missing event.
        if let LoomEvent::KnotEventsMissing { missing_events, .. } = missing[1] {
            assert!(
                missing_events.contains(&"PlanRejected".to_string())
                    || missing_events.contains(&"PlanCreated".to_string()),
                "second KnotEventsMissing should still name the missing event: {:?}",
                missing_events
            );
        }
    }

    /// No session ID (stdio adapter) — KnotEventsMissing logged but
    /// no follow-up re-entry attempted.
    #[test]
    fn process_strand_enforcement_no_session_id_log_only() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        // Output with no session ID (stdio adapter)
        let output = Ok(AgentOutput {
            stdout: "Just normal output, no events.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None, // no session ID
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, log_events, _dispatches, _store, _tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner,
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // One KnotEventsMissing logged (no follow-up possible)
        let events = log_events.lock().unwrap();
        let missing_count = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .count();
        assert_eq!(
            missing_count, 1,
            "one KnotEventsMissing when no session ID (log only)"
        );

        // No EventsDispatched (no follow-up)
        let dispatch_count = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::EventsDispatched { .. }))
            .count();
        assert_eq!(
            dispatch_count, 0,
            "no EventsDispatched when no follow-up attempted"
        );

        // Plan 091: the logged variant carries the missing set.
        if let LoomEvent::KnotEventsMissing { missing_events, .. } =
            events
                .iter()
                .find(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
                .unwrap()
        {
            assert!(
                missing_events.contains(&"PlanCreated".to_string()),
                "missing_events should name PlanCreated: {:?}",
                missing_events
            );
        }
    }

    // ── Plan 091: Per-Event Enforcement ──────────────────────────────

    /// Tie-off acknowledges only some expected events (the missing one
    /// is narrated in prose only — the rust-core-4 case): enforcement
    /// fires with the missing set, the follow-up supplies the missing
    /// block, exactly one KnotEventsMissing is logged.
    #[test]
    fn process_strand_enforcement_partial_missing_triggers_followup() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![
                build_consumer_knot(
                    "plan-watcher",
                    "plan-creator",
                    "PlanCreated",
                    "When a plan is created.",
                ),
                build_consumer_knot(
                    "rejected-watcher",
                    "plan-creator",
                    "PlanRejected",
                    "When a plan is rejected.",
                ),
            ],
        );

        // First call: only PlanCreated acknowledged; PlanRejected is
        // narrated in prose (no structured block).
        let first_output = AgentOutput {
            stdout: format!(
                "Plan created. Plan rejected as noted.\n{}",
                event_block("PlanCreated")
            ),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        };
        // Second call (follow-up): the missing PlanRejected block.
        let followup_output = AgentOutput {
            stdout: event_block("PlanRejected"),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        };
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![
            Ok(first_output),
            Ok(followup_output),
        ]));

        let (use_case, log_events, dispatches, _store, _tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner.clone(),
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Exactly one follow-up (two runner executions total).
        assert_eq!(
            runner.get_captured_contexts().len(),
            2,
            "first execution + one enforcement follow-up"
        );

        // Both events dispatched: PlanCreated (main path) and
        // PlanRejected (follow-up, to its own consumer).
        let dispatched = dispatches.lock().unwrap();
        assert!(
            dispatched
                .iter()
                .any(|(e, _, _, _, _)| e.event_id == "PlanCreated"),
            "main-path PlanCreated should be dispatched: {:?}",
            dispatched.iter().map(|(e, _, _, _, _)| e.event_id.as_str()).collect::<Vec<_>>()
        );
        assert!(
            dispatched.iter().any(
                |(e, consumer, _, _, _)| e.event_id == "PlanRejected" && consumer == "rejected-watcher"
            ),
            "follow-up PlanRejected should be dispatched to rejected-watcher"
        );

        // Exactly one KnotEventsMissing, naming the missing event.
        let events = log_events.lock().unwrap();
        let missing: Vec<&LoomEvent> = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .collect();
        assert_eq!(missing.len(), 1, "exactly one KnotEventsMissing");
        if let LoomEvent::KnotEventsMissing {
            expected_events,
            missing_events,
            ..
        } = missing[0]
        {
            assert!(
                expected_events.contains(&"PlanCreated".to_string())
                    && expected_events.contains(&"PlanRejected".to_string()),
                "expected_events should carry the full set: {:?}",
                expected_events
            );
            assert_eq!(
                missing_events,
                &vec!["PlanRejected".to_string()],
                "missing_events should name exactly the missing event"
            );
        }
    }

    /// Follow-up still does not cover the expected set (it emits only an
    /// unrelated block) → second KnotEventsMissing naming the
    /// still-missing event; no third execution.
    #[test]
    fn process_strand_enforcement_followup_still_partial_logs_second() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![
                build_consumer_knot(
                    "plan-watcher",
                    "plan-creator",
                    "PlanCreated",
                    "When a plan is created.",
                ),
                build_consumer_knot(
                    "rejected-watcher",
                    "plan-creator",
                    "PlanRejected",
                    "When a plan is rejected.",
                ),
            ],
        );

        let first_output = AgentOutput {
            stdout: format!("{}", event_block("PlanCreated")),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        };
        // Follow-up: an unrelated block only — still short of expected.
        let followup_output = AgentOutput {
            stdout: event_block("SomethingElse"),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        };
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![
            Ok(first_output),
            Ok(followup_output),
        ]));

        let (use_case, log_events, _dispatches, _store, _tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner.clone(),
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Two executions only (no third follow-up).
        assert_eq!(
            runner.get_captured_contexts().len(),
            2,
            "first execution + one follow-up, no more"
        );

        // Two KnotEventsMissing; the second still names PlanRejected.
        let events = log_events.lock().unwrap();
        let missing: Vec<&LoomEvent> = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .collect();
        assert_eq!(missing.len(), 2, "two KnotEventsMissing");
        if let LoomEvent::KnotEventsMissing { missing_events, .. } = missing[1] {
            assert_eq!(
                missing_events,
                &vec!["PlanRejected".to_string()],
                "second entry should name the still-missing event"
            );
        }
    }

    // ── Enforcement follow-up tie-off persistence ──────────────────

    /// The enforcement follow-up's response is appended as a second
    /// section to the same tie-off file: two appends, the second carries
    /// the follow-up content, the `event-enforcement follow-up` label,
    /// the same session ID, and `Produced` status.
    #[test]
    fn process_strand_enforcement_followup_writes_second_tieoff_section() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        // First call: malformed tie-off — no event block at all.
        let first_output = AgentOutput {
            stdout: "Plan created as noted.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
                wrap_up: None,
            }),
        };
        // Follow-up: supplies the missing block.
        let followup_output = AgentOutput {
            stdout: event_block("PlanCreated"),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
                wrap_up: None,
            }),
        };
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![
            Ok(first_output),
            Ok(followup_output),
        ]));

        let (use_case, _log_events, _dispatches, _store, tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner.clone(),
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(
            appends.len(),
            2,
            "first section + follow-up section"
        );
        assert_eq!(
            appends[0].path, appends[1].path,
            "both sections go to the same tie-off file"
        );
        assert_eq!(appends[0].knot_name.as_deref(), Some("plan-creator"));
        assert!(
            !appends[0].event_type.as_deref().unwrap_or("")
                .contains("follow-up"),
            "first section keeps the plain trigger label: {:?}",
            appends[0].event_type
        );
        // Second section: the follow-up turn, labelled as such.
        assert!(
            appends[1]
                .content
                .contains("event: PlanCreated"),
            "second section carries the follow-up content: {}",
            appends[1].content
        );
        assert_eq!(
            appends[1].event_type.as_deref(),
            Some("Created (event-enforcement follow-up)"),
        );
        assert_eq!(
            appends[1].status,
            crate::domain::entities::TieOffStatus::Produced,
        );
        assert_eq!(
            appends[1].session_id.as_deref(),
            Some("sess-test"),
            "follow-up re-enters the same session"
        );
        assert_eq!(appends[1].knot_name.as_deref(), Some("plan-creator"));
    }

    /// Follow-up still short of the expected set → the second section is
    /// still appended (the story stays complete) alongside the second
    /// `KnotEventsMissing`.
    #[test]
    fn process_strand_enforcement_followup_still_partial_appends_section() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        let first_output = AgentOutput {
            stdout: "Plan created as noted.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
                wrap_up: None,
            }),
        };
        // Follow-up emits only an unrelated block.
        let followup_output = AgentOutput {
            stdout: event_block("SomethingElse"),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
                wrap_up: None,
            }),
        };
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![
            Ok(first_output),
            Ok(followup_output),
        ]));

        let (use_case, log_events, _dispatches, _store, tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner.clone(),
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Second section appended despite the still-missing set.
        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 2, "both turns recorded");
        assert!(
            appends[1].content.contains("event: SomethingElse"),
            "second section carries the follow-up as-is: {}",
            appends[1].content
        );

        // … and the second KnotEventsMissing is still logged.
        let events = log_events.lock().unwrap();
        let missing: Vec<&LoomEvent> = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .collect();
        assert_eq!(missing.len(), 2, "two KnotEventsMissing");
    }

    /// Follow-up returns an empty response → a marker section is
    /// appended (the second `KnotEventsMissing` is always paired with a
    /// visible section) and the missing set is the full expected set.
    #[test]
    fn process_strand_enforcement_followup_empty_response_appends_marker() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        let first_output = AgentOutput {
            stdout: "Plan created as noted.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
                wrap_up: None,
            }),
        };
        let followup_output = AgentOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
                wrap_up: None,
            }),
        };
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![
            Ok(first_output),
            Ok(followup_output),
        ]));

        let (use_case, log_events, _dispatches, _store, tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner.clone(),
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 2, "marker section appended");
        assert!(
            appends[1]
                .content
                .contains("(event-enforcement follow-up produced no response)"),
            "second section is the marker: {}",
            appends[1].content
        );

        let events = log_events.lock().unwrap();
        let missing: Vec<&LoomEvent> = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .collect();
        assert_eq!(missing.len(), 2, "two KnotEventsMissing");
        if let LoomEvent::KnotEventsMissing {
            missing_events: still,
            ..
        } = missing[1]
        {
            assert_eq!(
                still, &vec!["PlanCreated".to_string()],
                "empty follow-up leaves everything missing"
            );
        }
    }

    /// No session ID → the follow-up cannot be attempted; only the first
    /// tie-off section is written (existing behaviour preserved).
    #[test]
    fn process_strand_enforcement_followup_error_no_second_tieoff() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        // No session ID (stdio adapter) — re-entry impossible.
        let output = Ok(AgentOutput {
            stdout: "Just normal output, no events.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _dispatches, _store, tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner,
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(
            appends.len(),
            1,
            "no follow-up → no second section"
        );
    }

    /// `event: None` alone is a blanket acknowledgement (plan 059
    /// contract) → no enforcement, no follow-up.
    #[test]
    fn process_strand_enforcement_event_none_blanket_ack_passes() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        let output = AgentOutput {
            stdout: concat!(
                "```markdown\n",
                "---\n",
                "event: None\n",
                "occurred: false\n",
                "---\n",
                "nothing happened\n",
                "```",
            )
            .to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        };
        let runner = Arc::new(MockAgentRunner::new(Ok(output)));

        let (use_case, log_events, _dispatches, _store, _tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner.clone(),
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let events = log_events.lock().unwrap();
        let missing_count = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .count();
        assert_eq!(
            missing_count, 0,
            "event: None is a blanket acknowledgement — no enforcement"
        );
        assert_eq!(
            runner.get_captured_contexts().len(),
            1,
            "no follow-up for a blanket ack"
        );
    }

    /// Blocks for events nobody subscribes to never block enforcement
    /// (one-way subset check).
    #[test]
    fn process_strand_enforcement_extra_events_beyond_expected_pass() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "When a plan is created.",
            )],
        );

        let output = AgentOutput {
            stdout: format!(
                "{}\n{}",
                event_block("PlanCreated"),
                event_block("MyOwnEvent")
            ),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-test".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        };
        let runner = Arc::new(MockAgentRunner::new(Ok(output)));

        let (use_case, log_events, _dispatches, _store, _tie_off_appends) =
            build_enforcement_strand(
                vec![producer_loom, consumer_loom],
                runner.clone(),
            );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        let events = log_events.lock().unwrap();
        let missing_count = events
            .iter()
            .filter(|e| matches!(e, LoomEvent::KnotEventsMissing { .. }))
            .count();
        assert_eq!(
            missing_count, 0,
            "extra non-subscribed blocks never block enforcement"
        );
        assert_eq!(
            runner.get_captured_contexts().len(),
            1,
            "no follow-up"
        );
    }
}

// ── Phase 4: Integration and end-to-end verification ─────────────────

#[cfg(test)]
mod phase4_integration_tests {
    use super::*;
    use crate::domain::entities::{Knot, KnotId, LoomId, Loom, PromptTemplate};
    use crate::application::ports::AgentOutput;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    use super::super::test_fixtures::{
        build_knot, build_loom, default_profile, MockAgentRunner,
        MockEventDispatcher, MockGitVersioningPort, MockLoomLogPort,
        MockModelRegistry, MockProfileRepository, MockRigLogPort,
        MockStrandFileChecker, TrackingTieOffSink,
    };

    fn build_consumer_knot(
        id: &str,
        producer_knot: &str,
        event_id: &str,
        event_desc: &str,
    ) -> Knot {
        Knot {
            id: KnotId(id.to_string()),
            agent_profile_ref: "fast".to_string(),
            prompt_template: PromptTemplate {
                instructions: "React to events.".to_string(),
            },
            git_versioned: true,
            strand_source: StrandSource::EventUri {
                producer_knot: producer_knot.to_string(),
                event_id: event_id.to_string(),
            },
            event_description: Some(event_desc.to_string()),
            skills: Vec::new(),
        }
    }

    fn build_producer_knot(id: &str) -> Knot {
        build_knot(id)
    }

    #[allow(clippy::type_complexity)]
    fn build_process_strand_with_rig(
        looms: Vec<Loom>,
        agent_runner: Arc<MockAgentRunner>,
    ) -> (
        ProcessStrand,
        Arc<Mutex<Vec<LoomEvent>>>,
        Arc<Mutex<Vec<TieOff>>>,
        Arc<Mutex<HashMap<String, String>>>,
        Arc<Mutex<Vec<(crate::domain::events::AgentEvent, String, String, String, u32)>>>,
        LoomStore,
        TempDir,
        Arc<crate::adapters::outbound::disk_event_queue::DiskBackedEventQueue>,
    ) {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        std::fs::create_dir(&rig_dir).unwrap();

        let store = LoomStore::new();
        for loom in looms {
            store.register(loom);
        }

        let (log_port, log_events) = MockLoomLogPort::new();
        let (tie_off_sink, tie_off_appends, tie_off_content) =
            TrackingTieOffSink::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();
        let (event_dispatcher, dispatches) = MockEventDispatcher::new();

        // Plan 099: the pending-event visibility reads queue entries,
        // so the use case is wired with a real disk-backed queue.
        let queue = Arc::new(
            crate::adapters::outbound::disk_event_queue::DiskBackedEventQueue::new(
                crate::domain::knot_file::derive_runtime_root(&rig_dir)
                    .join("events"),
            ),
        );

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let runner_for_use_case = agent_runner.clone();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(log_port),
            runner_for_use_case as Arc<dyn AgentRunner>,
            Arc::new(tie_off_sink),
            RigAgentConfig::default_config(),
            rig_dir.clone(),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(event_dispatcher),
            Some(queue.clone()
                as Arc<dyn crate::domain::events::StrandQueueAccessor>),
        );

        (use_case, log_events, tie_off_appends, tie_off_content, dispatches, store, dir, queue)
    }

    /// Seed a pending Event-delivery entry into `queue` — the plan 099
    /// form of "an event is in flight to the consumer".
    fn seed_pending_delivery(
        queue: &crate::adapters::outbound::disk_event_queue::DiskBackedEventQueue,
        event_id: &str,
        producer: &str,
        consumer_loom: &str,
        consumer_knot: &str,
    ) {
        use crate::application::ports::StrandEventQueue;
        use crate::domain::pending_event::{EventDelivery, PendingEvent};
        let mut payload = std::collections::BTreeMap::new();
        payload.insert(
            "description".to_string(),
            format!("{} payload", event_id),
        );
        let delivery = EventDelivery {
            event_id: event_id.to_string(),
            producer_knot: producer.to_string(),
            producer_loom: "producer-loom".to_string(),
            original_strand: Some("project/plans/x.md".to_string()),
            body: None,
            payload,
        };
        let entry = PendingEvent::from_delivery(
            delivery,
            &LoomId(consumer_loom.to_string()),
            &KnotId(consumer_knot.to_string()),
        );
        queue.push_or_replace(entry);
    }

    /// Integration test: producer emits an event that is in flight to
    /// the consumer, then the producer re-enters — its prompt contains
    /// the pending-event reference.
    ///
    /// Plan 099: the in-flight event is a payload-bearing queue entry
    /// (the dispatched-file simulation is retired); the visibility
    /// index reads the entry-carried ids.
    #[test]
    fn producer_re_enters_prompt_contains_pending_event() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "Emit when a plan is created.",
            )],
        );

        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, _dispatches, _store, _temp_dir, queue) =
            build_process_strand_with_rig(
                vec![producer_loom, consumer_loom],
                runner.clone(),
            );

        // The PlanCreated delivery is in flight to the consumer.
        seed_pending_delivery(
            &queue,
            "PlanCreated",
            "plan-creator",
            "consumer-loom",
            "plan-watcher",
        );

        // The producer re-enters with a Modified event.
        let event = StrandEvent::Modified {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Inspect the captured prompt
        let contexts = runner.get_captured_contexts();
        assert!(!contexts.is_empty(), "agent should have been called");
        let prompt = &contexts[0].prompt;

        // Should contain the queued events section referencing the
        // previously emitted event (plan 097: metadata-only — count +
        // path, no description carry-over).
        assert!(
            prompt.contains("## Queued Events"),
            "prompt should contain Queued Events section: {}",
            prompt
        );
        assert!(
            !prompt.contains("Implementation plan for feature X"),
            "prompt must not carry the frontmatter description: {}",
            prompt
        );
        assert!(
            prompt.contains("PlanCreated"),
            "prompt should reference PlanCreated: {}",
            prompt
        );
    }

    /// Integration test: producer with multiple event types sees only
    /// relevant pending events (matching event IDs).
    #[test]
    fn producer_with_multiple_event_types_sees_relevant_pending_events() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![
                build_consumer_knot(
                    "plan-watcher",
                    "plan-creator",
                    "PlanCreated",
                    "When a plan is created.",
                ),
                build_consumer_knot(
                    "plan-fixer",
                    "plan-creator",
                    "ValidationFailed",
                    "When validation fails.",
                ),
            ],
        );

        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, _log_events, _tie_off_appends, _content, _dispatches, _store, _temp_dir, queue) =
            build_process_strand_with_rig(
                vec![producer_loom, consumer_loom],
                runner.clone(),
            );

        // Two deliveries are in flight to the consumer — PlanCreated
        // and ValidationFailed.
        seed_pending_delivery(
            &queue,
            "PlanCreated",
            "plan-creator",
            "consumer-loom",
            "plan-watcher",
        );
        seed_pending_delivery(
            &queue,
            "ValidationFailed",
            "plan-creator",
            "consumer-loom",
            "plan-watcher",
        );

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Inspect the captured prompt
        let contexts = runner.get_captured_contexts();
        assert!(!contexts.is_empty(), "agent should have been called");
        let prompt = &contexts[0].prompt;

        // Should contain both queued events (plan 097: metadata-only —
        // count + path, no description carry-over)
        assert!(
            prompt.contains("## Queued Events"),
            "prompt should contain the Queued Events section: {}",
            prompt
        );
        assert!(
            prompt.contains("PlanCreated"),
            "prompt should contain PlanCreated queued event: {}",
            prompt
        );
        assert!(
            prompt.contains("ValidationFailed"),
            "prompt should contain ValidationFailed queued event: {}",
            prompt
        );
        assert!(
            !prompt.contains("Plan for feature X"),
            "prompt must not carry the PlanCreated description: {}",
            prompt
        );
        assert!(
            !prompt.contains("Validation failed on PRD"),
            "prompt must not carry the ValidationFailed description: {}",
            prompt
        );
    }

    /// Regression: existing event enforcement flow still works
    /// (missing events trigger follow-up).
    #[test]
    fn regression_event_enforcement_flow_still_works() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let producer_loom = build_loom(
            "producer-loom",
            vec![build_producer_knot("plan-creator")],
        );
        let consumer_loom = build_loom(
            "consumer-loom",
            vec![build_consumer_knot(
                "plan-watcher",
                "plan-creator",
                "PlanCreated",
                "Emit when a plan is created.",
            )],
        );

        // Agent output with no events — should trigger enforcement.
        let output = Ok(AgentOutput {
            stdout: "Plan created, no events emitted.".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));

        let (use_case, log_events, _tie_off_appends, _content, _dispatches, _store) =
            build_process_strand_with_dispatcher(vec![producer_loom, consumer_loom], runner);

        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path.clone()),
        };

        let result = use_case.execute(event);
        assert!(result.is_ok());

        // Verify KnotEventsMissing was logged.
        let events = log_events.lock().unwrap();
        let has_missing = events.iter().any(|e| {
            matches!(e, LoomEvent::KnotEventsMissing { .. })
        });
        assert!(
            has_missing,
            "KnotEventsMissing should be logged when no events are emitted"
        );
    }

    /// Helper: build ProcessStrand with a mock event dispatcher (no
    /// real rig directory needed for enforcement tests).
    #[allow(clippy::type_complexity)]
    fn build_process_strand_with_dispatcher(
        looms: Vec<Loom>,
        agent_runner: Arc<MockAgentRunner>,
    ) -> (
        ProcessStrand,
        Arc<Mutex<Vec<LoomEvent>>>,
        Arc<Mutex<Vec<TieOff>>>,
        Arc<Mutex<HashMap<String, String>>>,
        Arc<Mutex<Vec<(crate::domain::events::AgentEvent, String, String, String, u32)>>>,
        LoomStore,
    ) {
        let store = LoomStore::new();
        for loom in looms {
            store.register(loom);
        }

        let (log_port, log_events) = MockLoomLogPort::new();
        let (tie_off_sink, tie_off_appends, tie_off_content) =
            TrackingTieOffSink::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();
        let (event_dispatcher, dispatches) = MockEventDispatcher::new();

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(Mutex::new(HashMap::from_iter([
                ("fast".to_string(), default_profile()),
            ]))),
        });

        let runner_for_use_case = agent_runner.clone();
        let use_case = ProcessStrand::new(
            store.clone(),
            Arc::new(log_port),
            runner_for_use_case as Arc<dyn AgentRunner>,
            Arc::new(tie_off_sink),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(event_dispatcher),
            None,
        );

        (use_case, log_events, tie_off_appends, tie_off_content, dispatches, store)
    }
}

// ── Model Registry Resolution Tests (069 Phase 2) ─────────────────────
//
// Application-level tests for `model-ref` alias resolution in
// `ProcessStrand`: a resolved alias reaches the CLI args, unknown
// aliases fail with `ModelRefNotFound`, empty registries fail alias
// profiles (direct-spec profiles unaffected), and the live-swap
// guarantee — a registry edit between two `execute()` calls is picked
// up by the second run without a restart.

#[cfg(test)]
mod model_registry_resolution_tests {
    use super::*;
    use crate::application::usecases::test_fixtures::{
        build_knot_with_profile, build_loom, default_profile, MockAgentRunner,
        MockEventDispatcher, MockGitVersioningPort, MockLoomLogPort,
        MockModelRegistry, MockProfileRepository, MockRigLogPort,
        MockStrandFileChecker, MockTieOffSink,
    };
    use crate::domain::entities::{KnotId, LoomId};
    use crate::domain::value_objects::{
        AgentProfile, ModelRef, ModelRegistry,
    };
    use std::collections::{BTreeMap, HashMap};
    use std::path::PathBuf;
    use std::sync::Arc;
    use tempfile::TempDir;

    /// Build a registry from `(alias, provider, model)` triples.
    fn registry_from(pairs: &[(&str, &str, &str)]) -> ModelRegistry {
        ModelRegistry {
            entries: pairs
                .iter()
                .map(|(alias, provider, model)| {
                    (
                        (*alias).to_string(),
                        ModelRef {
                            provider: (*provider).to_string(),
                            model: (*model).to_string(),
                            thinking_level: None,
                            ctx_wrap_up_limit: None,
                        },
                    )
                })
                .collect::<BTreeMap<_, _>>(),
        }
    }

    /// Build a `model-ref` profile for tests.
    fn alias_profile(name: &str, alias: &str) -> AgentProfile {
        AgentProfile::with_model_ref(
            name.to_string(),
            alias.to_string(),
            "You are an aliased agent.".to_string(),
        )
        .unwrap()
    }

    /// Build a `ProcessStrand` wired with the given profile map and
    /// registry, plus a mock runner for inspecting the executed context.
    fn build_use_case(
        loom: Loom,
        profiles: HashMap<String, AgentProfile>,
        registry: ModelRegistry,
    ) -> (
        ProcessStrand,
        Arc<MockModelRegistry>,
        Arc<MockAgentRunner>,
        Arc<std::sync::Mutex<Vec<LoomEvent>>>,
    ) {
        let store = LoomStore::new();
        store.register(loom);

        let (log_port, log_events) = MockLoomLogPort::new();
        let runner = Arc::new(MockAgentRunner::default());
        let model_registry = Arc::new(MockModelRegistry::with_registry(registry));

        let use_case = ProcessStrand::new(
            store,
            Arc::new(log_port),
            runner.clone() as Arc<dyn AgentRunner>,
            Arc::new(MockTieOffSink::default()),
            RigAgentConfig::default_config(),
            PathBuf::from("/rig"),
            Arc::new(MockProfileRepository {
                profiles: Arc::new(std::sync::Mutex::new(profiles)),
            }),
            model_registry.clone(),
            Arc::new(MockRigLogPort::default()),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );

        (use_case, model_registry, runner, log_events)
    }

    fn created_event(strand_path: PathBuf) -> StrandEvent {
        StrandEvent::Created {
            loom_id: LoomId("test-loom".to_string()),
            knot_id: KnotId("k1".to_string()),
            strand_path: StrandPath(strand_path),
        }
    }

    /// 1. A profile with `model-ref: fast` resolves against the registry
    /// and the resolved model reaches the CLI args.
    #[test]
    fn resolved_alias_reaches_cli_args() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom(
            "test-loom",
            vec![build_knot_with_profile("k1", "aliased")],
        );
        let (use_case, _registry, runner, _log_events) = build_use_case(
            loom,
            HashMap::from_iter([(
                "aliased".to_string(),
                alias_profile("aliased", "fast"),
            )]),
            registry_from(&[("fast", "openai", "gpt-4o-mini")]),
        );

        let result = use_case.execute(created_event(strand_path));
        assert!(result.is_ok());

        let ctx = runner.get_captured_ctx().expect("runner should have executed");
        let args = ctx.agent_config.build_cli_args();
        let model_index = args
            .iter()
            .position(|a| a == "--model")
            .expect("--model flag missing");
        assert_eq!(
            args[model_index + 1], "gpt-4o-mini",
            "resolved registry model must reach CLI args: {:?}",
            args,
        );
        assert_eq!(ctx.agent_config.provider, "openai");
        assert_eq!(ctx.agent_config.model, "gpt-4o-mini");
    }

    /// 2. An alias absent from the registry fails resolution with
    /// `PortError::ModelRefNotFound`.
    #[test]
    fn unknown_alias_returns_model_ref_not_found() {
        let knot = build_knot_with_profile("k1", "aliased");
        let loom = build_loom("test-loom", vec![knot.clone()]);
        let (use_case, _registry, _runner, _log_events) = build_use_case(
            loom,
            HashMap::from_iter([(
                "aliased".to_string(),
                alias_profile("aliased", "ghost"),
            )]),
            registry_from(&[("fast", "openai", "gpt-4o")]),
        );

        let result = use_case.resolve_agent_config(&knot);

        match result {
            Err(PortError::ModelRefNotFound(alias)) => assert_eq!(alias, "ghost"),
            other => panic!(
                "expected ModelRefNotFound, got {:?}",
                other.map(|(c, _, _)| c.model)
            ),
        }
    }

    /// 3. Empty registry + `model-ref` profile: the knot run fails with
    /// `ModelRefNotFound` and the failure is recorded in the loom-log
    /// (KnotProcessing, KnotFailed, StrandProcessed-with-error).
    #[test]
    fn empty_registry_with_model_ref_fails_execution() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom(
            "test-loom",
            vec![build_knot_with_profile("k1", "aliased")],
        );
        let (use_case, _registry, _runner, log_events) = build_use_case(
            loom,
            HashMap::from_iter([(
                "aliased".to_string(),
                alias_profile("aliased", "fast"),
            )]),
            ModelRegistry::default(), // empty registry
        );

        let result = use_case.execute(created_event(strand_path));

        match result {
            Err(PortError::ModelRefNotFound(alias)) => assert_eq!(alias, "fast"),
            other => panic!("expected Err(ModelRefNotFound), got {:?}", other.is_ok()),
        }

        let events = log_events.lock().unwrap();
        assert_eq!(events.len(), 3, "loom-log should have 3 events");
        match &events[0] {
            LoomEvent::KnotProcessing { .. } => {}
            other => panic!("expected KnotProcessing, got {other:?}"),
        }
        match &events[1] {
            LoomEvent::KnotFailed { error, .. } => {
                assert!(
                    error.contains("fast"),
                    "failure should name the alias: {error}"
                );
                assert!(
                    error.contains("rig/models.yml"),
                    "failure should point at the registry file: {error}"
                );
            }
            other => panic!("expected KnotFailed, got {other:?}"),
        }
        match &events[2] {
            LoomEvent::StrandProcessed { error, .. } => {
                assert!(error.is_some(), "StrandProcessed should carry the error");
            }
            other => panic!("expected StrandProcessed, got {other:?}"),
        }
    }

    /// 4. A direct-spec profile (no `model-ref`) resolves from its own
    /// `provider`/`model` values and is unaffected by the registry.
    #[test]
    fn direct_spec_profile_unaffected_by_registry() {
        let dir = TempDir::new().unwrap();
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();

        let loom = build_loom("test-loom", vec![build_knot_with_profile("k1", "fast")]);
        let (use_case, _registry, runner, _log_events) = build_use_case(
            loom,
            HashMap::from_iter([("fast".to_string(), default_profile())]),
            ModelRegistry::default(), // empty registry must not matter
        );

        let result = use_case.execute(created_event(strand_path));
        assert!(result.is_ok());

        let ctx = runner.get_captured_ctx().expect("runner should have executed");
        assert_eq!(ctx.agent_config.provider, "openai");
        assert_eq!(ctx.agent_config.model, "gpt-4o");
    }

    /// 5. Live swap: the registry is replaced between two `execute()`
    /// calls (simulating an edit to `rig/models.yml`) and the second
    /// run uses the new model — no restart.
    #[test]
    fn live_swap_picks_up_changed_registry_between_runs() {
        let dir = TempDir::new().unwrap();
        let strand1 = dir.path().join("strand-1.md");
        let strand2 = dir.path().join("strand-2.md");
        std::fs::write(&strand1, "first").unwrap();
        std::fs::write(&strand2, "second").unwrap();

        let loom = build_loom(
            "test-loom",
            vec![build_knot_with_profile("k1", "aliased")],
        );
        let (use_case, registry, runner, _log_events) = build_use_case(
            loom,
            HashMap::from_iter([(
                "aliased".to_string(),
                alias_profile("aliased", "fast"),
            )]),
            registry_from(&[("fast", "openai", "gpt-4o")]),
        );

        // Run 1 — resolves the original model.
        assert!(use_case.execute(created_event(strand1)).is_ok());
        let ctx1 = runner.get_captured_ctx().expect("run 1 should execute");
        assert_eq!(ctx1.agent_config.model, "gpt-4o");

        // Swap the registry behind the alias (models.yml rewrite).
        registry.set_registry(registry_from(&[
            ("fast", "anthropic", "claude-sonnet-4-20250514"),
        ]));

        // Run 2 — must use the new model with no restart.
        assert!(use_case.execute(created_event(strand2)).is_ok());
        let ctx2 = runner.get_captured_ctx().expect("run 2 should execute");
        assert_eq!(ctx2.agent_config.provider, "anthropic");
        assert_eq!(ctx2.agent_config.model, "claude-sonnet-4-20250514");

        // Both runs were captured in order.
        let all = runner.get_captured_contexts();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].agent_config.model, "gpt-4o");
        assert_eq!(all[1].agent_config.model, "claude-sonnet-4-20250514");
    }
}

// ── Execution: tie-off session ID threading (plan 071) ────────────────

#[cfg(test)]
mod tieoff_session_id_tests {
    use super::execution_test_shared::{build_knot, build_process_strand};
    use super::*;
    use crate::application::ports::{
        AgentInvocationMetadata, AgentOutput,
    };
    use crate::domain::entities::{KnotId, TieOffStatus};
    use std::sync::Arc;
    use tempfile::TempDir;

    use super::super::test_fixtures::{build_loom, MockAgentRunner};

    /// Successful output carrying a session ID in its metadata.
    fn ok_output_with_session(stdout: &str, sid: &str) -> AgentOutput {
        AgentOutput {
            stdout: stdout.to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some(sid.to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        }
    }

    /// Build a Created event for a temp strand file.
    fn strand_event(
        dir: &TempDir,
        loom_id: &str,
        knot_id: &str,
    ) -> StrandEvent {
        let strand_path = dir.path().join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();
        StrandEvent::Created {
            loom_id: LoomId(loom_id.to_string()),
            knot_id: KnotId(knot_id.to_string()),
            strand_path: StrandPath(strand_path),
        }
    }

    /// Success whose metadata carries a session ID → the tie-off append
    /// records it.
    #[test]
    fn success_tieoff_records_session_id_from_metadata() {
        let dir = TempDir::new().unwrap();
        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let runner = Arc::new(MockAgentRunner::new(Ok(
            ok_output_with_session("agent output", "sess-a"),
        )));

        let (use_case, _log, tie_off_appends, _rig, _content, _r) =
            build_process_strand(loom, runner);
        use_case
            .execute(strand_event(&dir, "test-loom", "k1"))
            .unwrap();

        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "one tie-off append expected");
        assert_eq!(appends[0].status, TieOffStatus::Produced);
        assert_eq!(
            appends[0].session_id,
            Some("sess-a".to_string()),
            "success append must carry the metadata session ID"
        );
    }

    /// Failure whose PortError carries a session ID → the failure
    /// tie-off append records it.
    ///
    /// Uses `ContextLimitReached` (terminal, tie-off written):
    /// `Timeout` outcomes skip tie-off writing entirely, so they cannot
    /// carry the ID anywhere.
    #[test]
    fn failure_tieoff_records_session_id_from_error() {
        let dir = TempDir::new().unwrap();
        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let runner =
            Arc::new(MockAgentRunner::new_sequence(vec![Err(
                PortError::ContextLimitReached {
                    message: "context cannot fit the window".to_string(),
                    session_id: Some("sess-b".to_string()),
                },
            )]));

        let (use_case, _log, tie_off_appends, _rig, _content, _r) =
            build_process_strand(loom, runner);
        let event = strand_event(&dir, "test-loom", "k1");
        // Consume-on-failure: a failed outcome is recorded (tie-off,
        // loom-log) and the event is consumed, so execute returns Ok.
        unsafe { std::env::set_var("KNOT_RETRY_DELAY_MS", "0"); }
        let result = use_case.execute(event);
        unsafe { std::env::remove_var("KNOT_RETRY_DELAY_MS"); }
        assert!(result.is_ok(), "terminal failure is recorded, not propagated");

        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "one failure tie-off append");
        assert_eq!(appends[0].status, TieOffStatus::Failed);
        assert_eq!(
            appends[0].session_id,
            Some("sess-b".to_string()),
            "failure append must carry the PortError session ID"
        );
    }

    /// Stdio-style run (no metadata at all) → append has no session ID
    /// and the tie-off keeps its current shape.
    #[test]
    fn tieoff_without_metadata_has_no_session_id() {
        let dir = TempDir::new().unwrap();
        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let runner = Arc::new(MockAgentRunner::new(Ok(AgentOutput {
            stdout: "plain output".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        })));

        let (use_case, _log, tie_off_appends, _rig, _content, _r) =
            build_process_strand(loom, runner);
        use_case
            .execute(strand_event(&dir, "test-loom", "k1"))
            .unwrap();

        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "one tie-off append expected");
        assert_eq!(
            appends[0].session_id, None,
            "no metadata means no session ID on the append"
        );
    }

    /// Session-resume path (empty first response, resumed success in the
    /// same session) → the single append carries the one session ID.
    #[test]
    fn resumed_tieoff_carries_single_session_id() {
        let dir = TempDir::new().unwrap();
        let loom = build_loom("test-loom", vec![build_knot("k1", "fast")]);
        let empty_output = Ok(AgentOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
            metadata: Some(AgentInvocationMetadata {
                session_id: Some("sess-abc".to_string()),
                token_usage: None,
                compactions: vec![],
                compaction_starts: vec![],
            wrap_up: None,
            }),
        });
        let final_output =
            Ok(ok_output_with_session("final", "sess-abc"));
        let runner = Arc::new(MockAgentRunner::new_sequence(vec![
            empty_output,
            final_output,
        ]));

        let (use_case, _log, tie_off_appends, _rig, _content, _r) =
            build_process_strand(loom, runner);
        let event = strand_event(&dir, "test-loom", "k1");

        unsafe { std::env::set_var("KNOT_RETRY_DELAY_MS", "0"); }
        let result = use_case.execute(event);
        unsafe { std::env::remove_var("KNOT_RETRY_DELAY_MS"); }
        assert!(result.is_ok());

        let appends = tie_off_appends.lock().unwrap();
        assert_eq!(appends.len(), 1, "one tie-off append expected");
        assert_eq!(appends[0].status, TieOffStatus::Produced);
        assert_eq!(appends[0].content, "final");
        assert_eq!(
            appends[0].session_id,
            Some("sess-abc".to_string()),
            "resumed run must record the single session ID"
        );
    }
}

// ── Plan 102: Two instruction documents, two fetches per session ──────

#[cfg(test)]
mod plan_102_instruction_fetch_tests {
    use super::*;
    use crate::adapters::outbound::prompt_instruction_source::
        FileSystemPromptInstructionSource;
    use crate::application::ports::AgentOutput;
    use crate::domain::events::PromptInstructionSource;
    use crate::domain::entities::{Knot, KnotId, LoomId, PromptTemplate};
    use crate::domain::value_objects::StrandSource;
    use crate::application::usecases::test_fixtures::{
        build_knot, build_loom, default_profile, MockAgentRunner,
        MockEventDispatcher, MockGitVersioningPort, MockLoomLogPort,
        MockModelRegistry, MockProfileRepository, MockRigLogPort,
        MockStrandFileChecker, TrackingTieOffSink,
    };
    use std::sync::atomic::{AtomicU32, Ordering};
    use tempfile::TempDir;

    /// A knot that listens for events from another knot.
    fn build_consumer_knot(
        id: &str,
        target_knot: &str,
        event_id: &str,
        event_desc: &str,
    ) -> Knot {
        Knot {
            id: KnotId(id.to_string()),
            agent_profile_ref: "fast".to_string(),
            prompt_template: PromptTemplate {
                instructions: "React to events.".to_string(),
            },
            git_versioned: true,
            strand_source: StrandSource::EventUri {
                producer_knot: target_knot.to_string(),
                event_id: event_id.to_string(),
            },
            event_description: Some(event_desc.to_string()),
            skills: Vec::new(),
        }
    }

    /// Test double: counts each per-session fetch (one read per new
    /// session per document — two fetches per session).
    #[derive(Debug, Default)]
    struct CountingInstructions {
        tie_off_reads: AtomicU32,
        event_content_reads: AtomicU32,
    }

    impl PromptInstructionSource for CountingInstructions {
        fn read_tie_off_instruction(&self) -> Option<String> {
            self.tie_off_reads.fetch_add(1, Ordering::SeqCst);
            None
        }

        fn read_event_content_instruction(&self) -> Option<String> {
            self.event_content_reads.fetch_add(1, Ordering::SeqCst);
            None
        }
    }

    /// Build the use case (all mocks) with the producer + consumer
    /// looms and the given instruction source (when `Some`).
    fn build_use_case(
        leaf: bool,
        runner: Arc<MockAgentRunner>,
        source: Option<Arc<dyn PromptInstructionSource>>,
    ) -> (ProcessStrand, Arc<MockAgentRunner>) {
        let store = LoomStore::new();
        let producer_loom = build_loom(
            "producer-loom",
            vec![build_knot("plan-creator")],
        );
        store.register(producer_loom);
        if !leaf {
            let consumer_loom = build_loom(
                "consumer-loom",
                vec![build_consumer_knot(
                    "plan-watcher",
                    "plan-creator",
                    "PlanCreated",
                    "When a plan is created.",
                )],
            );
            store.register(consumer_loom);
        }

        let (log_port, _log_events) = MockLoomLogPort::new();
        let (tie_off_sink, _tie_off_appends, _content) =
            TrackingTieOffSink::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();
        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::from_iter([(
                    "fast".to_string(),
                    default_profile(),
                )]),
            )),
        });

        let mut use_case = ProcessStrand::new(
            store,
            Arc::new(log_port),
            runner.clone() as Arc<dyn crate::application::ports::AgentRunner>,
            Arc::new(tie_off_sink),
            crate::domain::value_objects::RigAgentConfig::default_config(),
            std::path::PathBuf::from("/tmp/nonexistent-rig"),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );
        if let Some(source) = source {
            use_case = use_case.with_instruction_source(source);
        }
        (use_case, runner)
    }

    fn execute_once(use_case: &ProcessStrand, dir: &std::path::Path) {
        let strand_path = dir.join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();
        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path),
        };
        use_case.execute(event).unwrap();
    }

    /// Plan 102: a **consumer knot** session performs **two** fetches —
    /// one per document. Two consecutive `process_strand` executions →
    /// four reads (two per session; nothing is cached).
    #[test]
    fn consumer_knot_performs_two_fetches_per_session() {
        let dir = TempDir::new().unwrap();
        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));
        let counter = Arc::new(CountingInstructions::default());
        let source: Arc<dyn PromptInstructionSource> = counter.clone();
        let (use_case, runner) = build_use_case(false, runner, Some(source));

        execute_once(&use_case, dir.path());
        assert_eq!(
            counter.tie_off_reads.load(Ordering::SeqCst),
            1,
            "first session must fetch the tie-off instruction exactly once"
        );
        assert_eq!(
            counter.event_content_reads.load(Ordering::SeqCst),
            1,
            "first session must fetch the event-content instruction exactly once"
        );

        execute_once(&use_case, dir.path());
        assert_eq!(
            counter.tie_off_reads.load(Ordering::SeqCst),
            2,
            "second session must re-fetch the tie-off instruction (never cached)"
        );
        assert_eq!(
            counter.event_content_reads.load(Ordering::SeqCst),
            2,
            "second session must re-fetch the event-content instruction (never cached)"
        );
        let contexts = runner.get_captured_contexts();
        assert_eq!(contexts.len(), 2, "two executions captured");
    }

    /// Plan 102: a **leaf knot** session also performs **two** fetches —
    /// the tie-off instruction is unconditional; the event-content
    /// fetch is attempted even though the consumer-gated block is not
    /// built (per-section reads, independent of each other).
    #[test]
    fn leaf_knot_performs_two_fetches_per_session() {
        let dir = TempDir::new().unwrap();
        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));
        let counter = Arc::new(CountingInstructions::default());
        let source: Arc<dyn PromptInstructionSource> = counter.clone();
        let (use_case, runner) = build_use_case(true, runner, Some(source));

        execute_once(&use_case, dir.path());
        assert_eq!(
            counter.tie_off_reads.load(Ordering::SeqCst),
            1,
            "leaf session must fetch the tie-off instruction"
        );
        assert_eq!(
            counter.event_content_reads.load(Ordering::SeqCst),
            1,
            "leaf session must still attempt the event-content fetch"
        );

        // The leaf knot's prompt: the `# Tie-Off` block, no
        // `# Subscriber Events` block.
        let contexts = runner.get_captured_contexts();
        // Plan 103: the standing blocks ride the system prompt.
        let prompt = &contexts[0].system_prompt;
        assert!(prompt.starts_with("# Tie-Off\n"));
        assert!(!prompt.contains("# Subscriber Events"));
    }

    /// Plan 102: a file edit between executions changes the second
    /// prompt's **affected section only** — the other section and both
    /// hard-coded cores are byte-identical.
    #[test]
    fn file_edit_changes_only_the_affected_section() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        std::fs::create_dir_all(rig_dir.join("knot-template")).unwrap();

        // The rig links a per-rig tie-off instruction (doc 1) only; the
        // event-content guide (doc 2) stays the embedded default.
        let tie_off_link = rig_dir
            .join("knot-template")
            .join("knot-tie-off-content.md");
        std::fs::write(&tie_off_link, "## Tie-Off Content\n\nTIE-OFF V1").unwrap();
        std::fs::write(
            rig_dir.join(".workspace-agent-config.yaml"),
            "tie-off-instruction-file: knot-template/knot-tie-off-content.md\n",
        )
        .unwrap();

        let output = Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        });
        let runner = Arc::new(MockAgentRunner::new(output));
        let source: Arc<dyn PromptInstructionSource> =
            Arc::new(FileSystemPromptInstructionSource::new(rig_dir));
        let (use_case, runner) = build_use_case(false, runner, Some(source));

        execute_once(&use_case, dir.path());
        let prompt1 = runner.get_captured_contexts()[0].system_prompt.clone();
        assert!(
            prompt1.contains("TIE-OFF V1"),
            "first prompt must carry the linked tie-off content: {}",
            prompt1
        );

        // The user edits the linked tie-off file (doc 1 only) — the next
        // session (next call) must see the new content, with the other
        // section and both hard-coded cores byte-identical.
        std::fs::write(&tie_off_link, "## Tie-Off Content\n\nTIE-OFF V2").unwrap();
        execute_once(&use_case, dir.path());
        let prompt2 = runner.get_captured_contexts()[1].system_prompt.clone();

        assert!(
            prompt2.contains("TIE-OFF V2"),
            "second prompt must carry the updated tie-off content: {}",
            prompt2
        );
        assert!(
            !prompt2.contains("TIE-OFF V1"),
            "the old tie-off content must be gone: {}",
            prompt2
        );
        // The whole prompt differs by the edited section only: the first
        // prompt with the tie-off text swapped is byte-identical to the
        // second (event guide + both hard-coded cores unchanged).
        assert_eq!(
            prompt1.replace("TIE-OFF V1", "TIE-OFF V2"),
            prompt2,
            "only the affected section may change between sessions"
        );
    }
}

// ── Plan 103: Frozen system-prompt artifact + minted session id ────────

#[cfg(test)]
mod plan_103_prompt_freeze_tests {
    use super::*;
    use crate::application::ports::AgentOutput;
    use crate::application::usecases::test_fixtures::{
        build_knot, build_loom, default_profile, MockAgentRunner,
        MockEventDispatcher, MockGitVersioningPort, MockLoomLogPort,
        MockModelRegistry, MockProfileRepository, MockRigLogPort,
        MockStrandFileChecker, TrackingTieOffSink,
    };
    use crate::domain::events::LoomEvent;
    use tempfile::TempDir;

    fn build_use_case_with_rig(
        rig_dir: std::path::PathBuf,
        config: crate::domain::value_objects::RigAgentConfig,
        runner: Arc<MockAgentRunner>,
    ) -> (ProcessStrand, Arc<std::sync::Mutex<Vec<LoomEvent>>>) {
        let store = LoomStore::new();
        store.register(build_loom(
            "producer-loom",
            vec![build_knot("plan-creator")],
        ));
        let (log_port, log_events) = MockLoomLogPort::new();
        let (tie_off_sink, _appends, _content) = TrackingTieOffSink::new();
        let (rig_log, _rig_events) = MockRigLogPort::new();
        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::from_iter([(
                    "fast".to_string(),
                    default_profile(),
                )]),
            )),
        });
        let use_case = ProcessStrand::new(
            store,
            Arc::new(log_port),
            runner as Arc<dyn crate::application::ports::AgentRunner>,
            Arc::new(tie_off_sink),
            config,
            rig_dir,
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(rig_log),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        );
        (use_case, log_events)
    }

    fn ok_output() -> Result<AgentOutput, PortError> {
        Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        })
    }

    fn run_once(
        use_case: &ProcessStrand,
        dir: &std::path::Path,
        name: &str,
    ) {
        let strand_path = dir.join(name);
        std::fs::write(&strand_path, "test content").unwrap();
        use_case
            .execute(StrandEvent::Created {
                loom_id: LoomId("producer-loom".to_string()),
                knot_id: KnotId("plan-creator".to_string()),
                strand_path: StrandPath(strand_path),
            })
            .unwrap();
    }

    /// Plan 103: with a configured `system-prompt-artifact-dir`, a run
    /// freezes the composed system prompt (instruction blocks + persona)
    /// into an artifact in that directory, keyed by a Knot-minted
    /// session id, and hands both to the runner through `extra_args`.
    #[test]
    fn run_freezes_system_prompt_when_artifact_dir_configured() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        std::fs::create_dir_all(&rig_dir).unwrap();
        let artifact_dir = dir.path().join("prompts");
        let mut config =
            crate::domain::value_objects::RigAgentConfig::default_config();
        config.system_prompt_artifact_dir =
            Some(artifact_dir.display().to_string());
        let runner = Arc::new(MockAgentRunner::new(ok_output()));
        let (use_case, log_events) = build_use_case_with_rig(
            rig_dir.clone(),
            config,
            runner.clone(),
        );

        run_once(&use_case, dir.path(), "strand.md");

        let ctx = runner.get_captured_ctx().expect("runner invoked");
        let extra = &ctx.agent_config.extra_args;

        let sid_at = extra
            .iter()
            .position(|a| a == "--session-id")
            .expect("minted --session-id must be pushed");
        let sid = extra[sid_at + 1].clone();
        assert!(sid.starts_with("knot-"), "minted id shape: {sid}");

        let flag_at = extra
            .iter()
            .position(|a| a == "--append-system-prompt")
            .expect("--append-system-prompt must carry the artifact path");
        let artifact = std::path::Path::new(&extra[flag_at + 1]);
        assert_eq!(
            artifact.file_name().unwrap().to_string_lossy(),
            format!("{sid}.md"),
            "artifact is named after the minted session id"
        );

        // Plan 107: the artifact lives in the CONFIGURED directory —
        // never under the tie-off runtime root.
        assert!(
            artifact.starts_with(&artifact_dir),
            "artifact lives in the configured directory: {}",
            artifact.display()
        );
        let runtime_root =
            crate::domain::knot_file::derive_runtime_root(&rig_dir);
        assert!(
            !artifact.starts_with(&runtime_root),
            "artifact must not land under the runtime root: {}",
            artifact.display()
        );

        // Artifact content: composed — instruction blocks before the
        // persona (the persona speaks under the standing contract).
        let content = std::fs::read_to_string(artifact).unwrap();
        let tie_off_at =
            content.find("# Tie-Off").expect("tie-off block frozen");
        let persona_at =
            content.find("You are fast.").expect("persona frozen");
        assert!(
            tie_off_at < persona_at,
            "contract order: instruction blocks before the persona"
        );
        // The user-space prompt is NOT part of the frozen artifact.
        assert!(
            !content.contains("React to"),
            "task instructions must not ride the system prompt"
        );

        // The PromptFrozen service record names the same session and
        // artifact.
        let events = log_events.lock().unwrap();
        let frozen = events
            .iter()
            .find_map(|e| match e {
                LoomEvent::PromptFrozen {
                    session_id,
                    artifact,
                    ..
                } => Some((session_id.clone(), artifact.clone())),
                _ => None,
            })
            .expect("PromptFrozen recorded");
        assert_eq!(frozen.0, sid);
        assert_eq!(frozen.1, artifact.display().to_string());
    }

    /// Plan 107: the frozen artifact is opt-in — with the key absent
    /// (the default) a run writes no artifact, pushes no
    /// `--session-id`/`--append-system-prompt` spawn args, and records
    /// no PromptFrozen. The adapters inline-compose the identical
    /// prompt (their existing fallback path).
    #[test]
    fn run_writes_no_prompt_artifact_without_configured_dir() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        std::fs::create_dir_all(&rig_dir).unwrap();
        let runner = Arc::new(MockAgentRunner::new(ok_output()));
        let (use_case, log_events) = build_use_case_with_rig(
            rig_dir.clone(),
            crate::domain::value_objects::RigAgentConfig::default_config(),
            runner.clone(),
        );

        run_once(&use_case, dir.path(), "strand.md");

        let ctx = runner.get_captured_ctx().expect("runner invoked");
        let extra = &ctx.agent_config.extra_args;
        assert!(
            !extra.iter().any(|a| a == "--session-id"),
            "no minted --session-id without the configured dir: {extra:?}"
        );
        assert!(
            !extra.iter().any(|a| a == "--append-system-prompt"),
            "no --append-system-prompt without the configured dir — \
             the adapters inline-compose: {extra:?}"
        );

        // No artifact file anywhere: not under the runtime root, and
        // the runtime root's system-prompts dir is never created.
        let runtime_root =
            crate::domain::knot_file::derive_runtime_root(&rig_dir);
        assert!(
            !runtime_root.join("system-prompts").exists(),
            "the retired tie-offs/<rig>/system-prompts dir must not be \
             created"
        );

        // No PromptFrozen service record.
        let events = log_events.lock().unwrap();
        assert!(
            !events.iter().any(|e| matches!(
                e,
                LoomEvent::PromptFrozen { .. }
            )),
            "no PromptFrozen without the configured dir"
        );
    }

    /// Plan 103: every run mints its own session id — the artifact of
    /// one run never aliases another's.
    #[test]
    fn two_runs_mint_distinct_session_ids() {
        let dir = TempDir::new().unwrap();
        let rig_dir = dir.path().join("rig");
        std::fs::create_dir_all(&rig_dir).unwrap();
        let mut config =
            crate::domain::value_objects::RigAgentConfig::default_config();
        config.system_prompt_artifact_dir =
            Some(dir.path().join("prompts").display().to_string());
        let runner = Arc::new(MockAgentRunner::new(ok_output()));
        let (use_case, _events) =
            build_use_case_with_rig(rig_dir.clone(), config, runner.clone());

        run_once(&use_case, dir.path(), "a.md");
        run_once(&use_case, dir.path(), "b.md");

        let ctxs = runner.get_captured_contexts();
        assert_eq!(ctxs.len(), 2);
        let sid = |c: &crate::application::ports::ExecutionContext| {
            let extra = &c.agent_config.extra_args;
            let at = extra.iter().position(|a| a == "--session-id").unwrap();
            extra[at + 1].clone()
        };
        let sid1 = sid(&ctxs[0]);
        let sid2 = sid(&ctxs[1]);
        assert_ne!(sid1, sid2, "each run gets a fresh minted id");
    }
}

// ── Plan 105: Explicit per-session skill assignment ───────────────────

#[cfg(test)]
mod plan_105_skill_assignment_tests {
    use super::*;
    use crate::adapters::outbound::skill_assignment_source::
        FileSystemSkillAssignmentSource;
    use crate::application::ports::AgentOutput;
    use crate::application::usecases::test_fixtures::{
        build_knot, build_loom, default_profile, MockAgentRunner,
        MockEventDispatcher, MockGitVersioningPort, MockLoomLogPort,
        MockModelRegistry, MockProfileRepository, MockRigLogPort,
        MockStrandFileChecker, TrackingTieOffSink,
    };
    use crate::domain::skill_assignment::SkillAssignmentSource;
    use tempfile::TempDir;

    /// The value after the n-th `--skill` occurrence (0-based).
    fn skill_value(args: &[String], n: usize) -> Option<&String> {
        args.iter()
            .enumerate()
            .filter(|(_, a)| *a == "--skill")
            .nth(n)
            .and_then(|(i, _)| args.get(i + 1))
    }

    fn skill_flag_count(args: &[String]) -> usize {
        args.iter().filter(|a| *a == "--skill").count()
    }

    /// Build the use case over real temp dirs: `rig_dir` (local —
    /// config root) and `effective_dir` (served side), serving the
    /// given profile, with an optional knot-level `skills` list.
    fn build_use_case(
        rig_dir: &std::path::Path,
        effective_dir: &std::path::Path,
        profile: crate::domain::value_objects::AgentProfile,
        knot_skills: Vec<String>,
        skill_source: Option<Arc<dyn SkillAssignmentSource>>,
    ) -> (ProcessStrand, Arc<MockAgentRunner>) {
        let runner = Arc::new(MockAgentRunner::new(Ok(AgentOutput {
            stdout: "ok".to_string(),
            stderr: String::new(),
            exit_code: 0,
            metadata: None,
        })));
        let store = LoomStore::new();
        let mut knot = build_knot("plan-creator");
        knot.skills = knot_skills;
        store.register(build_loom("producer-loom", vec![knot]));

        let profile_repo = Arc::new(MockProfileRepository {
            profiles: Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::from_iter([(
                    "fast".to_string(),
                    profile,
                )]),
            )),
        });
        let (tie_off_sink, _appends, _content) = TrackingTieOffSink::new();
        let mut use_case = ProcessStrand::new(
            store,
            Arc::new(MockLoomLogPort::default()),
            runner.clone() as Arc<dyn crate::application::ports::AgentRunner>,
            Arc::new(tie_off_sink),
            crate::domain::value_objects::RigAgentConfig::default_config(),
            rig_dir.to_path_buf(),
            profile_repo,
            Arc::new(MockModelRegistry::default()),
            Arc::new(MockRigLogPort::default()),
            Arc::new(MockGitVersioningPort::default()),
            Arc::new(MockStrandFileChecker::new()),
            Arc::new(MockEventDispatcher::default()),
            None,
        )
        .with_effective_rig_dir(effective_dir.to_path_buf());
        if let Some(source) = skill_source {
            use_case = use_case.with_skill_source(source);
        }
        (use_case, runner)
    }

    fn execute_once(use_case: &ProcessStrand, dir: &std::path::Path) {
        let strand_path = dir.join("strand.md");
        std::fs::write(&strand_path, "test content").unwrap();
        let event = StrandEvent::Created {
            loom_id: LoomId("producer-loom".to_string()),
            knot_id: KnotId("plan-creator".to_string()),
            strand_path: StrandPath(strand_path),
        };
        use_case.execute(event).unwrap();
    }

    fn write_skill(dir: &std::path::Path, rel: &str) -> std::path::PathBuf {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, "---\ndescription: s\n---\nbody\n").unwrap();
        p
    }

    /// **Zero migration:** nothing declared anywhere (empty config,
    /// empty profile, empty knot list) → neither `--skill` nor
    /// `--no-skills` rides the spawn args — pi's full discovery set,
    /// byte-identical to the pre-plan-105 behaviour.
    #[test]
    fn empty_declarations_spawn_with_no_skill_flags() {
        let dir = TempDir::new().unwrap();
        let rig = dir.path().join("rig");
        std::fs::create_dir_all(&rig).unwrap();
        let (use_case, runner) = build_use_case(
            &rig,
            &rig,
            default_profile(),
            vec![],
            Some(Arc::new(FileSystemSkillAssignmentSource::new(
                rig.clone(),
            ))),
        );
        execute_once(&use_case, dir.path());
        let ctx = runner.get_captured_ctx().expect("ctx captured");
        let args = &ctx.agent_config.extra_args;
        assert!(!args.iter().any(|a| a == "--skill"), "{args:?}");
        assert!(!args.iter().any(|a| a == "--no-skills"), "{args:?}");
    }

    /// The three surfaces compose into one union, in rig → profile →
    /// knot order, de-duplicated on the resolved path.
    #[test]
    fn three_surfaces_union_dedup_in_order() {
        let dir = TempDir::new().unwrap();
        let rig = dir.path().join("rig");
        std::fs::create_dir_all(&rig).unwrap();
        let shared = write_skill(&rig, "shared.md");
        let profile_skill = write_skill(&rig, "profile-skill.md");
        let knot_skill = write_skill(&rig, "knot-skill.md");
        std::fs::write(
            rig.join(".workspace-agent-config.yaml"),
            "skills:\n  - shared.md\n  - shared.md\n",
        )
        .unwrap();
        let profile = default_profile()
            .with_skills(vec![profile_skill.display().to_string()]);
        let (use_case, runner) = build_use_case(
            &rig,
            &rig,
            profile,
            vec![knot_skill.display().to_string(), shared.display().to_string()],
            Some(Arc::new(FileSystemSkillAssignmentSource::new(
                rig.clone(),
            ))),
        );
        execute_once(&use_case, dir.path());
        let ctx = runner.get_captured_ctx().expect("ctx captured");
        let args = &ctx.agent_config.extra_args;
        assert_eq!(
            skill_flag_count(args),
            3,
            "4 declarations, 1 duplicate resolved path → 3 flags: {args:?}"
        );
        assert_eq!(skill_value(args, 0).unwrap(), &shared.display().to_string());
        assert_eq!(
            skill_value(args, 1).unwrap(),
            &profile_skill.display().to_string()
        );
        assert_eq!(
            skill_value(args, 2).unwrap(),
            &knot_skill.display().to_string()
        );
    }

    /// `skills-mode: exclusive` narrows: `--no-skills` rides the args
    /// (first), the explicit set still loads.
    #[test]
    fn exclusive_mode_narrows_with_no_skills_flag() {
        let dir = TempDir::new().unwrap();
        let rig = dir.path().join("rig");
        std::fs::create_dir_all(&rig).unwrap();
        let a = write_skill(&rig, "a.md");
        std::fs::write(
            rig.join(".workspace-agent-config.yaml"),
            "skills:\n  - a.md\nskills-mode: exclusive\n",
        )
        .unwrap();
        let (use_case, runner) = build_use_case(
            &rig,
            &rig,
            default_profile(),
            vec![],
            Some(Arc::new(FileSystemSkillAssignmentSource::new(
                rig.clone(),
            ))),
        );
        execute_once(&use_case, dir.path());
        let ctx = runner.get_captured_ctx().expect("ctx captured");
        let args = &ctx.agent_config.extra_args;
        let no_skills_at = args
            .iter()
            .position(|a| a == "--no-skills")
            .expect("--no-skills must ride the args");
        let skill_at = args.iter().position(|a| a == "--skill").unwrap();
        assert!(no_skills_at < skill_at, "--no-skills comes first: {args:?}");
        assert_eq!(skill_value(args, 0).unwrap(), &a.display().to_string());
    }

    /// **Dynamic supply:** a config edit between runs lands on the
    /// next session — no restart (the list itself is re-read fresh).
    #[test]
    fn config_edit_lands_on_next_session_no_restart() {
        let dir = TempDir::new().unwrap();
        let rig = dir.path().join("rig");
        std::fs::create_dir_all(&rig).unwrap();
        let a = write_skill(&rig, "a.md");
        let b = write_skill(&rig, "b.md");
        std::fs::write(
            rig.join(".workspace-agent-config.yaml"),
            "skills:\n  - a.md\n",
        )
        .unwrap();
        let source: Arc<dyn SkillAssignmentSource> =
            Arc::new(FileSystemSkillAssignmentSource::new(rig.clone()));
        let (use_case, runner) =
            build_use_case(&rig, &rig, default_profile(), vec![], Some(source));
        execute_once(&use_case, dir.path());
        // Project edit: re-point the import.
        std::fs::write(
            rig.join(".workspace-agent-config.yaml"),
            "skills:\n  - b.md\n",
        )
        .unwrap();
        execute_once(&use_case, dir.path());
        let contexts = runner.get_captured_contexts();
        assert_eq!(contexts.len(), 2);
        let first = &contexts[0].agent_config.extra_args;
        let second = &contexts[1].agent_config.extra_args;
        assert!(first.contains(&a.display().to_string()), "{first:?}");
        assert!(second.contains(&b.display().to_string()), "{second:?}");
        assert!(!second.contains(&a.display().to_string()));
    }

    /// Frontmatter links resolve against the **effective** rig (plan
    /// 100 shim split), rig-config links against the **local** rig.
    #[test]
    fn frontmatter_resolves_against_effective_rig_config_against_local() {
        let dir = TempDir::new().unwrap();
        let local = dir.path().join("local-rig");
        let served = dir.path().join("served-rig");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::create_dir_all(&served).unwrap();
        let in_local = write_skill(&local, "proj-skill.md");
        let in_served = write_skill(&served, "wf-skill.md");
        std::fs::write(
            local.join(".workspace-agent-config.yaml"),
            "skills:\n  - proj-skill.md\n",
        )
        .unwrap();
        let profile =
            default_profile().with_skills(vec!["wf-skill.md".to_string()]);
        let (use_case, runner) = build_use_case(
            &local,
            &served,
            profile,
            vec![],
            Some(Arc::new(FileSystemSkillAssignmentSource::new(
                local.clone(),
            ))),
        );
        execute_once(&use_case, dir.path());
        let ctx = runner.get_captured_ctx().expect("ctx captured");
        let args = &ctx.agent_config.extra_args;
        assert!(
            args.contains(&in_local.display().to_string()),
            "rig-config relative → local rig dir: {args:?}"
        );
        assert!(
            args.contains(&in_served.display().to_string()),
            "profile relative → effective rig dir: {args:?}"
        );
    }

    /// A declared-but-missing skill never removes the resolvable
    /// remainder (visible, never vacuous).
    #[test]
    fn missing_declaration_skipped_rest_still_loads() {
        let dir = TempDir::new().unwrap();
        let rig = dir.path().join("rig");
        std::fs::create_dir_all(&rig).unwrap();
        let good = write_skill(&rig, "good.md");
        std::fs::write(
            rig.join(".workspace-agent-config.yaml"),
            "skills:\n  - gone.md\n",
        )
        .unwrap();
        let (use_case, runner) = build_use_case(
            &rig,
            &rig,
            default_profile(),
            vec![good.display().to_string()],
            Some(Arc::new(FileSystemSkillAssignmentSource::new(
                rig.clone(),
            ))),
        );
        execute_once(&use_case, dir.path());
        let ctx = runner.get_captured_ctx().expect("ctx captured");
        let args = &ctx.agent_config.extra_args;
        assert_eq!(skill_flag_count(args), 1, "{args:?}");
        assert!(args.contains(&good.display().to_string()));
        assert!(!args.iter().any(|a| a.contains("gone.md")));
    }
}

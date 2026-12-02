//! ISSUE-004 acceptance — a **live service delivers an out-of-process
//! queue write without a restart** (plan 108 Phase 1).
//!
//! The incident scenario at the full-service level: the documented
//! manual dispatch is a hand-written `Event`-kind entry dropped into
//! `tie-offs/<rig>/events/` while the service runs. The entry calls no
//! `push` and fires no `Notify` wake — pre-fix the blocked pipeline
//! loop never saw it (visible in `state.json`, never delivered; a
//! restart was the only fix). With the bounded idle wait
//! (`IDLE_WAKE_POLL`, 2 s) the loop re-scans the disk on the fallback
//! timer and delivers the entry.
//!
//! Harness: real `spawn_process_strand_loop` via
//! `helpers::start_knot_with_config`, mock `pi` script (records the
//! prompt), `wait_until` polling — the `queue_identity.rs` pattern.
//!
//! 1. `live_service_delivers_out_of_process_event_write` — service
//!    running, loop genuinely idle (a full fallback cycle elapsed
//!    with nothing delivered); hand-write the entry; assert the
//!    delivery trail (agent prompt carries the payload, entry removed
//!    from the queue, tie-off written) within a bounded time.
//! 2. `idle_service_ignores_the_fallback_scan_with_nothing_queued` —
//!    the fallback wake alone delivers nothing and stays quiet (no
//!    spurious runs/tie-offs across several fallback cycles).

mod helpers;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

// ── Fixture ──────────────────────────────────────────────────────────────

struct WakeFixture {
    _tmp: tempfile::TempDir,
    rig_dir: PathBuf,
    pi_path: PathBuf,
    runs_log: PathBuf,
}

/// Mock `pi`: records the whole prompt (stdin) so the hand-written
/// delivery payload is observable in the runs log.
const PI_CAPTURE_PROMPT: &str = "#!/usr/bin/env bash\n\
cat > \"__RUNS_LOG__\"\n\
exit 0\n";

/// Create `<tmp>/rig` with one loom (`review-loom`), one knot
/// (`review`), a mock `pi`, the rig config, and the `fast` profile.
fn setup() -> WakeFixture {
    let tmp = tempfile::tempdir().unwrap();
    let rig_dir = tmp.path().join("rig");
    fs::create_dir_all(&rig_dir).unwrap();

    let runs_log = tmp.path().join("agent-runs.log");
    let bin_dir = rig_dir.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let pi_path = bin_dir.join("pi");
    fs::write(
        &pi_path,
        PI_CAPTURE_PROMPT.replace("__RUNS_LOG__", &runs_log.display().to_string()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&pi_path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fs::write(
        rig_dir.join(".workspace-agent-config.yaml"),
        "agent-adapter: pi-stdio\n",
    )
    .unwrap();
    fs::write(rig_dir.join("models.yml"), "# empty registry\n").unwrap();

    let loom_dir = rig_dir.join("review-loom");
    fs::create_dir_all(&loom_dir).unwrap();
    fs::write(
        loom_dir.join("review.md"),
        "---\nname: review\nagent-profile-ref: fast\nstrand-dir: \"./strands\"\ngit-versioned: false\n---\n\nTest knot: review.\n",
    )
    .unwrap();
    helpers::create_fast_profile(&rig_dir);

    WakeFixture {
        _tmp: tmp,
        rig_dir,
        pi_path,
        runs_log,
    }
}

// ── Observation helpers ──────────────────────────────────────────────────

/// The rig's runtime root (`tie-offs/rig/`).
fn runtime_root(f: &WakeFixture) -> PathBuf {
    knot::domain::knot_file::derive_runtime_root(&f.rig_dir)
}

/// The queue directory (`tie-offs/rig/events/`).
fn events_dir(f: &WakeFixture) -> PathBuf {
    runtime_root(f).join("events")
}

/// The `.json` files currently on disk in the queue.
fn event_files(f: &WakeFixture) -> Vec<PathBuf> {
    let events = events_dir(f);
    fs::read_dir(&events)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.to_string_lossy().ends_with(".json"))
                .collect()
        })
        .unwrap_or_default()
}

/// The prompt captured by the mock `pi` (empty when it never ran).
fn captured_prompt(f: &WakeFixture) -> String {
    fs::read_to_string(&f.runs_log).unwrap_or_default()
}

/// The unified tie-off log content (empty when nothing was written).
fn tie_off_log(f: &WakeFixture) -> String {
    fs::read_to_string(runtime_root(f).join("tie-offs.log")).unwrap_or_default()
}

fn wait_until<F: Fn() -> bool>(condition: F, timeout: Duration, what: &str) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if condition() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timeout waiting for {what}");
}

// ── Test 1: the incident scenario, live ─────────────────────────────────

/// The documented manual dispatch against a **running** service: a
/// hand-written `Event`-kind entry (the exact shape from
/// `tests/step.rs::manual_delivery_entry_steps_by_id` — the
/// stopped-service twin) dropped into `tie-offs/rig/events/` while
/// the pipeline loop is blocked idle. The live service must deliver
/// it — agent prompt carries the payload, the entry leaves the queue,
/// the tie-off is written — **without a restart**, within a bounded
/// time (the `IDLE_WAKE_POLL` fallback plus processing headroom).
///
/// Pre-fix: the entry sits queued forever (the `[STATE] change queue+`
/// sighting with no delivery — the incident).
#[test]
fn live_service_delivers_out_of_process_event_write() {
    let f = setup();

    let config = knot::AppConfig::with_rig_dir(f.rig_dir.clone())
        .with_cli_path(f.pi_path.clone());
    let handle = helpers::start_knot_with_config(config);
    helpers::wait_for_loom_in_state(&f.rig_dir, "review-loom", 1);

    // Let the loop enter the idle wait and complete a **full**
    // fallback cycle (IDLE_WAKE_POLL = 2 s) with nothing queued —
    // the loop has re-scanned an empty disk and re-blocked.
    std::thread::sleep(Duration::from_millis(2_600));
    assert!(
        captured_prompt(&f).is_empty(),
        "nothing must run before the manual write:\n{}",
        captured_prompt(&f)
    );

    // The manual dispatch: hand-write the Event-kind delivery entry
    // straight to the queue dir — another process, no push, no wake.
    let events = events_dir(&f);
    fs::create_dir_all(&events).unwrap();
    let json = serde_json::json!({
        "id": "9000000000001-hand",
        "kind": "Event",
        "loom_id": "review-loom",
        "knot_id": "review",
        "strand_path": "event:plan-creator/PlanCreated",
        "queued_at": "2026-01-01T00:00:00",
        "delivery": {
            "event_id": "PlanCreated",
            "producer_knot": "plan-creator",
            "producer_loom": "plan-loom",
            "original_strand": "/some/plan.md",
            "body": null,
            "payload": {
                "description": "hand-written plan created",
                "plan": "PLAN-001"
            }
        }
    });
    let entry = events.join("9000000000001-hand.json");
    let written_at = Instant::now();
    fs::write(&entry, json.to_string()).unwrap();

    // Delivery trail, no restart: agent ran with the payload, the
    // entry is gone from the queue, the tie-off records the run.
    wait_until(
        || !entry.exists()
            && captured_prompt(&f).contains("PLAN-001")
            && tie_off_log(&f).contains("knot=review"),
        Duration::from_secs(10),
        "the live service to deliver the hand-written entry",
    );
    let delivered_in = written_at.elapsed();
    assert!(
        delivered_in < Duration::from_secs(8),
        "delivery must land within the idle-wake fallback window plus \
         processing headroom, took {delivered_in:?}"
    );

    // The agent received the hand-written delivery — the payload and
    // the producing knot, not a phantom run.
    let prompt = captured_prompt(&f);
    assert!(
        prompt.contains("hand-written plan created")
            && prompt.contains("plan-creator")
            && prompt.contains("PlanCreated"),
        "the prompt must carry the hand-written delivery:\n{prompt}"
    );

    handle.abort();
}

// ── Test 2: the fallback scan alone stays quiet ─────────────────────────

/// The fallback wake is a wake, not a delivery: with nothing queued,
/// several idle-wake cycles must produce no agent runs, no tie-offs,
/// and no queue churn — the disk re-scan finds an empty queue and
/// re-blocks.
#[test]
fn idle_service_ignores_the_fallback_scan_with_nothing_queued() {
    let f = setup();

    let config = knot::AppConfig::with_rig_dir(f.rig_dir.clone())
        .with_cli_path(f.pi_path.clone());
    let handle = helpers::start_knot_with_config(config);
    helpers::wait_for_loom_in_state(&f.rig_dir, "review-loom", 1);

    // Several full fallback cycles with an empty queue.
    std::thread::sleep(Duration::from_millis(7_000));

    assert!(
        captured_prompt(&f).is_empty(),
        "the fallback scan must not run the agent: {}",
        captured_prompt(&f)
    );
    assert!(
        !tie_off_log(&f).contains("knot="),
        "the fallback scan must not write tie-off sections:\n{}",
        tie_off_log(&f)
    );
    assert!(
        event_files(&f).is_empty(),
        "no queue churn with an empty queue: {:?}",
        event_files(&f)
    );

    handle.abort();
}

# Phase 1: Live-pipeline acceptance test

**Plan:** [Bounded Idle Wake — Live Service Delivers Out-of-Process Queue Writes](bugfix-queue-wake-fallback-plan.md)

## Checklist
- [x] New integration test file `tests/live_queue_wake.rs` (queue_identity/step harness: real service via `helpers::start_knot_with_config`, mock `pi`, hand-written queue entries)
- [x] `live_service_delivers_out_of_process_event_write` — service running and idle (one full fallback cycle elapsed, nothing delivered); hand-write an `Event`-kind delivery entry straight to `tie-offs/rig/events/`; assert delivery trail (agent prompt carries the payload, entry removed, tie-off written) **without a restart**, within a bounded time
- [x] Burst-interaction pin — lib test `wake_path_tests::burst_poll_window_resolves_before_wake_fallback`: with an empty queue, the outer `poll_window` timeout resolves **before** the 2 s fallback wake (burst-end `QueueIdle` detection unchanged)
- [x] Verification — `cargo test --test live_queue_wake` (9 passed) + `cargo test --lib wake_path_tests` (3 passed) green; commit recorded as this phase's verdict

## Deviations
- Orchestrator branch creation skipped: the project is direct-on-`main` (no merge commits in history; plans 106/107 landed the same way). Recorded at activation.
- Added a second test beyond the plan (`idle_service_ignores_the_fallback_scan_with_nothing_queued`) — pins that the fallback wake alone is quiet (wake ≠ delivery), closing the obvious flip-side gap for ~7 s of runtime.

## Discoveries
- Acceptance-level red demonstration: reverting only the idle-branch call to an effectively-unbounded fallback (`3600 s`) makes `live_service_delivers_out_of_process_event_write` fail at its 10 s bound — the incident reproduced at the full-service level, and the fix is what carries it.

## Notes

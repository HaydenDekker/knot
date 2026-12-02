# Phase 1: Live-pipeline acceptance test

**Plan:** [Bounded Idle Wake — Live Service Delivers Out-of-Process Queue Writes](bugfix-queue-wake-fallback-plan.md)

## Checklist
- [ ] New integration test file `tests/live_queue_wake.rs` (queue_identity/step harness: real service via `helpers::start_knot_with_config`, mock `pi`, hand-written queue entries)
- [ ] `live_service_delivers_out_of_process_event_write` — service running and idle (one full fallback cycle elapsed, nothing delivered); hand-write an `Event`-kind delivery entry straight to `tie-offs/rig/events/`; assert delivery trail (agent prompt carries the payload, entry removed, tie-off written) **without a restart**, within a bounded time
- [ ] Burst-interaction pin — lib test `wake_path_tests::burst_poll_window_resolves_before_wake_fallback`: with an empty queue, the outer `poll_window` timeout resolves **before** the 2 s fallback wake (burst-end `QueueIdle` detection unchanged)
- [ ] Verification — `cargo test --test live_queue_wake` + `cargo test --lib wake_path_tests` green

## Deviations

## Discoveries

## Notes

# Phase 0: Regression pin + wake fix (engine)

**Plan:** [Bounded Idle Wake — Live Service Delivers Out-of-Process Queue Writes](bugfix-queue-wake-fallback-plan.md)

## Checklist
- [x] `next_event` at module scope with a `wake_fallback` bound; `IDLE_WAKE_POLL` (2 s) constant; both call sites updated — `src/server.rs` *(authored ahead of activation, commit `4505e10`)*
- [x] `wake_path_tests::next_event_wakes_for_out_of_process_disk_write` — red on the pre-fix bare `wait.await` (demonstrated at authoring), green with the fix
- [x] `wake_path_tests::next_event_wakes_immediately_on_in_process_push` — fast path intact
- [x] Verification — targeted: `cargo test --lib wake_path_tests`, `cargo test --lib disk_event_queue` (arm discipline), `cargo test --test late_removal --test pipeline` (burst/idle undisturbed) green; commit `4505e10` recorded as this phase's verdict

## Deviations
<!-- none -->

## Discoveries
- Pre-fix red demonstration: restoring the bare `wait.await` makes the disk-write test fail at the 3 s bound exactly as the issue predicts; in-process push stays green either way.

## Notes
- Activation re-verified the pane rather than re-implementing (plan Notes: fix authored ahead of activation).

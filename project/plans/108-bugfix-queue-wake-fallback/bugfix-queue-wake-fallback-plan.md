# Plan: Bounded Idle Wake — Live Service Delivers Out-of-Process Queue Writes

## Implementation Status: ✅ Complete (2026-11-30) — v0.69.1

## Problem

Since the plan 099 cutover (v0.63.0 — direct queueing, `FileSystemEventDispatcher`
retired), the pipeline loop's idle wait blocks on a `tokio::sync::Notify` whose
**only** wake sources are the three in-process `notify_one()` call sites in
`DiskBackedEventQueue` (`push` / `push_or_replace` / `push_shutdown`). The
documented manual dispatch — a hand-written `Event`-kind entry in
`tie-offs/<rig>/events/` — is an out-of-process file write that calls none of
them, and nothing watches `events/`. The entry is *visible* (the state-writer's
`[STATE] change queue+` fires, `state.json` lists it in `strand_queue`) but
never *delivered*: it sits queued until a restart or an unrelated organic push
happens to wake the loop. Restart became the only dependable delivery mechanism
for the only documented live manual-dispatch path — the file-interface trust
promise, silently broken. Full incident, measurement and triage:
[ISSUE-004](../issues/issue-004-manual-queue-write-never-wakes-live-service.md)
(introduced at v0.63.0, live across 0.63.0–0.69.0).

## Target

The **wake contract** is repaired; the queue's data model is not touched — the
disk remains the source of truth and the timer only supplies the wake:

- The idle wait is **bounded** (fix shape B from the issue): `next_event` caps
  the `notified()` await at `IDLE_WAKE_POLL` (2 s); on fallback timeout the loop
  re-arms and re-scans via `front()`. Any queue content — organic push,
  `knot step`, or an out-of-process hand-written entry — is delivered by a live
  service within ≤ 2 s.
- The `Notify` **fast path is unchanged**: in-process pushes still wake
  immediately; the arm-before-check lost-wake discipline is preserved verbatim.
- **Burst-mode semantics are unchanged**: the outer `poll_window` (500 ms)
  timeout still detects burst end and writes `QueueIdle` — the fallback window
  is strictly longer, so burst detection resolves first.
- A regression test pins **both directions**: external disk write wakes the
  blocked loop; in-process push wakes far inside the fallback window.
- The knot-dispatch skill's contract ("a running service picks the entry up
  from the queue") is true again; ISSUE-004 closes at plan completion; the fix
  ships as a **PATCH** release (bugfix, v0.69.1).

Hexagonal placement: the change is entirely inside the outbound adapter
(`DiskBackedEventQueue` consumer loop in `server.rs`'s pipeline spawn) — no
port, use-case, or domain change; the wake mechanism is adapter behaviour, not
application policy.

## Existing Tests

| Test | What it covers | Status |
|------|---------------|--------|
| `server::wake_path_tests::next_event_wakes_for_out_of_process_disk_write` | The bug: event file written through `FileSystemEventStore` without `push` must wake the blocked idle loop | ⚠️ Authored with the fix — red on pre-fix code (verified by restoring the bare `wait.await`), green after |
| `server::wake_path_tests::next_event_wakes_immediately_on_in_process_push` | Fast path: in-process `push` wakes far inside the fallback window | ✅ Green — pins the unchanged `Notify` contract |
| `disk_event_queue` wake-permit tests (`armed_notified_*`, `push_before_arm_is_still_visible_to_front`, `front_*`) | Arm-before-check discipline, `front()` disk re-scan semantics | ✅ Green — the fix must not disturb them |
| `tests/step.rs::manual_delivery_entry_steps_by_id` | Manual `Event`-kind entry delivered — via `knot step`, **service stopped** | ✅ Green — covers the stopped-service path only (the hole was the live path) |
| Burst/idle loop tests (QueueIdle emission, late removal, drain-on-shutdown) | Burst-mode timeout semantics | ✅ Green — must stay green (the fallback must not pre-empt `QueueIdle`) |

## Test Gaps

- **No live-service acceptance test** for the fixed behaviour: nothing yet runs
  the full pipeline loop (queue + `ProcessStrand` + mock CLI runner) with the
  entry written externally *while the loop is blocked*. The lib-level wake test
  proves the wait; only a pipeline-level test proves end-to-end delivery
  (`KnotProcessing` / tie-off produced) from an external write.
- **No burst-semantics pin at the interaction boundary**: no test asserts that
  a fallback wake (idle 2 s) never pre-empts burst-end `QueueIdle` detection.
- The state-writer's `change queue+` false-positive trace (issue §4 residual)
  has no companion sighting; deferred by design once delivery works (Notes).

## Phases

### Phase 0: Regression pin + wake fix (engine)

The TDD pair, landed as one commit set: `wake_path_tests` (red on the pre-fix
bare wait — demonstrated) + the fix — `next_event` moved to module scope with a
`wake_fallback` bound, `IDLE_WAKE_POLL` constant, both call sites updated
(`src/server.rs`). Pane: both `wake_path_tests` green + the pre-existing
wake-permit and burst/idle tests undisturbed. File set: `src/server.rs`.
*(Authored ahead of activation — see Notes; activation re-verifies the pane.)*

### Phase 1: Live-pipeline acceptance test

An acceptance-level test in the mock-CLI harness: boot the pipeline loop with a
subscription-matching consumer knot and the mock runner, confirm idle, write a
schema-valid `Event`-kind entry **straight to the events dir** while the loop
is blocked, and assert the delivery trail (`KnotProcessing`, queue drained)
without a restart. Add the burst-interaction pin (fallback wake does not
pre-empt `QueueIdle`). Pane: the new e2e test green. File set: `tests/`.

### Phase 2: Records and skill alignment

Close ISSUE-004 (fix shipped, boundary verdict already in its Act log); align
`knot-dispatch` — the manual-delivery section states live delivery ≤ `IDLE_WAKE_POLL`
and drops the stopped-service framing as the only manual path where it misleads
— and retire the "restart required" workaround from the consulting notes;
deploy via `scripts/deploy-skills.sh`. Pane: skill deploy `--status` clean +
issue closed. File set: `project/issues/`, `.agents/skills/knot-dispatch/`.

### Final Phase: Full-suite close-out

Every tier of the project's test scope green at the plan boundary (full
`cargo test` + `cargo clippy`), then the plan close-out via
project-plan-completion: **PATCH** bump v0.69.1 (bugfix per `project-bugfix`),
`cargo install --path .`, master row flipped Complete with its section deleted
in the same commit.

## Notes

- **Author override (recorded per Scope Takes Precedence).** The planner gate
  ("do not create a plan for a bug fix with an obvious solution") would route
  this to `project-bugfix` (append a Bugfix section to plan 099). The owner
  handed an explicit directive to author a numbered rectification plan — the
  handed scope wins. The plan number carries the `bugfix-` slug prefix so
  promotion order recognises it as rectification.
- **Fix authored ahead of activation.** The engine change and its lib-level
  regression tests already sit in the working tree (verified red-before/green-
  after, full suite green at authoring, 2026-11-30). Phase 0 therefore
  *re-verifies* rather than discovers; if activation finds the pane already
  satisfied, it commits and moves on.
- **Shape A rejected** (watch `events/`, `notify_waiters()`): carries no
  permit, re-opening the lost-wake window the arm-before-check discipline
  exists to close — for latency the 2 s fallback already makes irrelevant.
  **Shape C (`knot emit` CLI)** stays separate ergonomics work — it cannot fix
  the wake underneath and removes the hand-written-JSON surface, a different
  ask.
- **2 s is a tuning knob, not a contract constant** — the issue's suggested
  500 ms–5 s band; the fallback only ever costs one `read_dir` per idle window.
  If field latency ever matters, change the constant, not the shape.
- **Deferred by design:** a periodic `[STATE] queue-n-applied (knot idle)`
  sighting for the state writer (issue §4 residual). Once delivery works the
  `change queue+` line is followed by the normal processing trail, so the
  misleading-silence class is gone without an new state line.
- Version boundary settled from git history during triage: introduced by the
  plan 099 Phase 5 cutover (`1c24988`), released v0.63.0 — pre-0.63 manual
  writes landed in the **watched** `strand-dir` and woke via the watcher.

## Completion Notes (2026-11-30)

- **Phase 0** (`4505e10`): fix + lib regression, re-verified at activation
  (`wake_path_tests` 3, `disk_event_queue` 33, `late_removal` 19,
  `pipeline` 19 green).
- **Phase 1** (`4cc0dec`): `tests/live_queue_wake.rs` — live-service
  incident repro delivered without restart (bounded time), plus a
  quiet-fallback test; burst pin in `wake_path_tests`; acceptance-level
  red demonstrated by reverting only the idle-branch bound (3600 s →
  test fails at its 10 s bound).
- **Phase 2** (`84e6db7`): ISSUE-004 closed; knot-dispatch 2.2.0
  (compat 0.69.1+) live contract; skills deployed, `--status` clean.
- **Close-out**: full suite green (1227 lib + all integration tiers;
  one unrelated `tests/adapters` `Text file busy` mock-spawn flake,
  green on re-run — noted in the design doc); `cargo clippy` — no new
  findings (baseline warnings untouched by this plan's files);
  version **v0.69.1**, installed (`knot 0.69.1`); knowledge extracted
  to `project/design/design-queue-identity-and-wake.md` (Bounded Idle
  Wait section, wake-invariant update, test inventory, flake note);
  release notes v0.69.1.
- Single-branch project: all commits direct on `main` (no feature
  branch, no merge).

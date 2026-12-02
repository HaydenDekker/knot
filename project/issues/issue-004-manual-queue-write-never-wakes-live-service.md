# ISSUE-004 — Manual event dispatch to a *running* service never fires: the documented manual trigger (hand-written `Event`-kind entry in `tie-offs/<rig>/events/`) is visible to the state-writer's disk peek (`[STATE] change queue+` is logged) but the pipeline loop blocks on `Notify::notified()` with no wake source for a bare disk write — the entry sits queued forever until a restart (or an unrelated push) happens to deliver it

**Status:** closed 2026-11-30 — fix shape B (idle-mode disk-poll
fallback, `src/server.rs` `next_event` + `IDLE_WAKE_POLL`) verified at
lib and live-service level by plan
[108-bugfix-queue-wake-fallback](../plans/108-bugfix-queue-wake-fallback/bugfix-queue-wake-fallback-plan.md)
(`server::wake_path_tests`, `tests/live_queue_wake.rs`); shipped in
v0.69.1. Introduced-or-exposed verdict:
**introduced** at v0.63.0 (plan 099 Phase 5 cutover) — see Act log.
Originally raised 2026-11-30 by the consulting session; measured on **knot 0.69.0** against **knot-dispatch skill v2.1.0** (compat "Knot 0.68.0+"); suspected introduced-or-exposed by **plan 099** (v0.63.0, "cutover to direct queueing, retire FileSystemEventDispatcher") — pre-0.63 behaviour not measured, boundary left to the triage pass
**Raised:** 2026-11-30
**Raised by:** the consulting session (dispatching a manual `PlanRequested` to `strategy-on-request` in the `software-factory-rig` shim rig — verbatim incident below)
**Landing target:** the pipeline loop wake path (`src/server.rs`, `spawn_process_strand_loop` / `next_event`) and/or the disk queue (`src/adapters/outbound/disk_event_queue.rs`) — the wake contract, not the queue data model (the disk queue itself behaved correctly: the file survived, `load_persisted` re-queued it, and delivery on boot was immediate and clean)
**Severity:** high — the **only** manual event-dispatch mechanism the skill documents against a *running* service is silently inert. The failure is maximally deceptive: `[KNOT][STATE] change queue+` proves the service "saw" the entry, `state.json` shows it in `strand_queue`, and there is no warning anywhere. The skill's documented fallback (`knot step --event <id>`) requires the service **stopped**, so the live-service path has no working answer; the operator's actual workaround (restart) is undocumented for this case.

---

## 1. The incident (2026-11-30, consulting project, measured)

A manual `Event`-kind queue entry (schema copied from a live
`strategy-on-request` delivery, matching the skill §"Trigger an Event
Consumer Knot (Manual Event Delivery)" exactly) was written at
15:09:41 while the service was up:

```
[2026-11-30T15:09:52+11:00] [KNOT][STATE] change queue+ event:lifecycle-on-next/PlanRequested (Event strategy-loom/strategy-on-request)
```

That is the last line the queue produced. No `KnotProcessing`, no
`Event processing start`, no `[NOTIFY]`/`[WATCH]` line (the `events/`
directory is not watched — the startup trace registers only the rig dir
and strand dirs). The knot was `idle` in `state.json`, the entry sat in
`strand_queue`, and the service stayed healthy and idle. Nothing in the
log indicates the entry will never be delivered.

After 4+ idle minutes, the service was restarted per the knot-start
stop/start workflow. The same untouched file was delivered immediately:

```
[startup] loaded 1 persisted event(s) from disk
[2026-11-30T15:14:06+11:00] [KNOT][EVENT] RunAbandoned loom=strategy-loom knot=strategy-on-request strand=event:lifecycle-on-next/PlanRequested
[2026-11-30T15:14:06+11:00] [KNOT][STRAND] Event processing start (knot=strategy-on-request) — event:lifecycle-on-next/PlanRequested
[2026-11-30T15:14:06+11:00] [KNOT][EVENT] KnotProcessing loom=strategy-loom knot=strategy-on-request strand=event:lifecycle-on-next/PlanRequested event=PlanRequested source=lifecycle-on-next original-strand=manual:owner-decision-2026-11-30
```

The startup recovery path worked perfectly (`load_persisted` →
`RunAbandoned` bookkeeping → immediate processing). The defect is that
**restart became the only delivery mechanism for a documented live
dispatch**.

## 2. The wake-path gap (measured, v0.69.0 source)

The queue is disk-backed and the loop peeks it with `front()`, which
re-scans the disk on every call ("the disk file is the source of truth",
`disk_event_queue.rs`) — so *visibility* of a hand-written file is not
the problem. The problem is that nothing **calls** `front()` again while
the loop is idle:

- `spawn_process_strand_loop` (`server.rs`) has two wait modes. In
  idle mode (`is_burst_active == false`) it runs bare
  `next_event(&queue).await` — **no timeout** (the `poll_window` timeout
  exists only in burst mode, to detect burst end).
- `next_event` arms `queue.notified()` **before** the `front()` check,
  then awaits. Once blocked, the only wake source is
  `Notify::notify_one()` — which `disk_event_queue.rs` fires from
  exactly three call sites: `push` / `push_or_replace` /
  `push_shutdown`. All three are **in-process API calls**.
- A file written by another process (the documented manual trigger)
  calls none of them. There is no watcher on `events/` and no
  background disk poll.
- Meanwhile the state-writer independently peeks the queue, finds the
  file on disk, and logs `change queue+` — the false-positive half that
  makes the silence so convincing.

Producer-path dispatches are unaffected: real producers deliver via
`push_or_replace` inside the service, which notifies — which is why
every organic `EventsDispatched → KnotProcessing` fan-out is delivered
within ~2 s and this only bites *manual* (out-of-process) writes.

**Version boundary (hypothesis, unmeasured):** plan 099 (v0.63.0) cut
over to direct queueing and retired `FileSystemEventDispatcher` — the
last file-mediated actor around queue delivery. It is plausible that
pre-099 the file layer incidentally produced wakes for manual writes,
and that the cutover made out-of-process queue writes inert. Confirm or
correct in triage.

## 3. Why it matters

1. **The documented contract is broken.** knot-dispatch v2.1.0, step 3
   of the manual-delivery section: "**Wait for processing** — a running
   service picks the entry up from the queue". It does not. An agent
   following the skill will write the entry, watch `change queue+`,
   reasonably conclude delivery is pending, and stall forever.
2. **The silent-skip class is the worst failure mode for this
   product.** Knot's whole promise is file-driven agent orchestration;
   an event that looks queued in both the log and `state.json` but is
   unreachable violates the core trust that queue contents are pending
   work.
3. **The skill's fallback proves the hole.** `knot step` "must run with
   the service stopped" — so neither documented path works with a live
   service. And because any unrelated organic push wakes the loop and
   delivers *everything* `front()` can see, manual entries may fire at
   an arbitrary later moment (or never) — nondeterministic delivery of
   a deterministic act.
4. **The incident's own logs misattribute blame.** The trail
   (`change queue+`, healthy idle service, valid schema) reads like a
   rig-config or subscriber-matching problem; this session spent its
   diagnosis budget ruling the rig out before reaching the engine.

## 4. Fix shapes (for triage — design is the knot project's)

- **A — watch the queue directory.** Register the events dir with the
  existing notify watcher; a `Created`/`MovedTo` in `events/` → wake the
  loop (`notify_waiters()`), the handler does nothing else (the disk
  remains the source of truth and `front()` re-scans). Consistent with
  the "everything is files" design; costs one watch per rig.
- **B — idle-mode poll fallback.** Replace the unbounded idle await with
  the existing `poll_window`-style timed re-check (e.g. wake every
  500 ms–5 s, re-`front()`, re-block). Cheapest diff; trades latency
  against wake cost; the wake-permit arming discipline already closes
  the lost-wake window.
- **C — a narrated `knot emit` CLI.** Cross-process wake still needs A
  or B underneath (separate process, separate `Notify`), so C is a
  ergonomics layer on top, not the fix — but it removes the
  hand-written-JSON schema surface entirely and is where a caller most
  wants the guardrails (schema validation, consumer existence check,
  `EventsDispatched` echo).
- Whichever lands: **the state-writer's `change queue+` line should not
  be the only trace** — consider a periodic `[STATE] queue-n-applied
  (knot idle, no wake)` style sighting, or at minimum document the wake
  limitation in knot-dispatch and knot-start until fixed.

## 5. Reproduction (safe, no agent side effects needed)

1. Start a rig's service; confirm idle.
2. Write any schema-valid `Event`-kind entry for an idle,
   subscription-matching consumer knot into `tie-offs/<rig>/events/`.
3. Observe `change queue+` in the service log and the entry in
   `state.json` `strand_queue`; no `KnotProcessing` ever appears (any
   duration), no warning.
4. `kill -INT` → clean stop → start: `[startup] loaded 1 persisted
   event(s)` → `KnotProcessing` fires immediately.

A regression test has the shape: `DiskBackedEventQueue` + a blocked
consumer loop; write an event file **through the filesystem adapter
without calling push**; assert the loop wakes (fails today; passes under
fix A or B).

## Act log

### 2026-11-30 — Closed (plan 108 completion walk)

Plan 108 ran to completion. Phase 1 added the acceptance-level proof
the §5 reproduction demanded: `tests/live_queue_wake.rs::live_service_
delivers_out_of_process_event_write` boots the real service, confirms
the loop idle through a full fallback cycle, hand-writes the
`Event`-kind entry, and asserts the full delivery trail (payload in
the agent prompt, entry drained from `events/`, tie-off written)
without a restart — red on the pre-fix unbounded wait (3600 s revert
demo), green with the fix. A companion test pins the fallback scan
staying quiet with nothing queued; a lib pin confirms the burst
`poll_window` still resolves before the idle-wake fallback. The
knot-dispatch manual-delivery section now states the live contract
(delivery within the 2 s idle-wake window); the "restart required"
workaround is retired as of the v0.69.1 install.

### 2026-11-30 — Triage + fix (shape B)

§2 mechanism confirmed verbatim in v0.69.0 source: the idle branch of
`spawn_process_strand_loop` awaited bare `next_event` (unbounded
`Notify` wait); the only wake sources were the three in-process
`notify_one()` call sites in `disk_event_queue.rs`; no watcher on
`events/`.

**Version boundary resolved (git history).** The hypothesis is
confirmed: the inert window opens at **v0.63.0** (plan 099 Phase 5
cutover `1c24988`, 2026-10-23; release `e57969c`, 2026-10-24) and the
bug was live for ~5 weeks across **0.63.0–0.69.0**. Pre-cutover,
`FileSystemEventDispatcher` wrote each delivery into the consumer
knot's **watched** `strand-dir` — manual (out-of-process) file writes
therefore incidentally produced watcher → push → `notify_one()` wakes,
which is why the old manual trigger worked. The cutover made delivery
a direct in-process queue write (correct for organic fan-out, inert
for external writes), and Phase 6 skill repointing (`d1c1a70`)
documented the hand-written `events/` entry as the manual mechanism —
against a directory nothing watches. The wake-contract root (only
in-process pushes notify) is older — it dates to the disk-backed queue
itself — but stayed latent while every queue entry entered through
in-process push.

**Fix landed — shape B (idle-mode poll fallback).** `next_event` moved
to module scope in `src/server.rs` and now caps the `notified()` wait
at `IDLE_WAKE_POLL` (2 s): on timeout it re-arms and re-scans via
`front()` — the disk stays the source of truth, the timer only
supplies the wake. The `Notify` fast path is untouched, so in-process
producer deliveries remain immediate (~0 latency); out-of-process
manual queue writes are now delivered within 2 s of the next fallback
re-scan, live-service, no restart. Burst-mode behaviour (outer
`poll_window` timeout → `QueueIdle`) is unchanged — the fallback timer
is longer than the burst window, so burst detection still resolves
first. Shape A (watch `events/`) was passed over: `notify_waiters()`
carries no permit, re-opening a lost-wake window the current
arm-before-check discipline exists to close, for latency the 2 s
fallback already makes irrelevant at this scale. Shape C (`knot emit`)
remains open as ergonomics work, per §4.

**Tests.** `server::wake_path_tests::next_event_wakes_for_out_of_
process_disk_write` (writes an event file through
`FileSystemEventStore` without calling push — red on the pre-fix bare
`wait.await`, green with the fix) and
`next_event_wakes_immediately_on_in_process_push` (fast path intact).
Full suite: 1226 lib tests + integration, all passing; `cargo
clippy` clean of new findings.

§4 residual note (the state-writer's `change queue+` as sole trace):
no longer load-bearing once the fallback lands — the entry is now
actually processed, producing the normal `KnotProcessing` trail. The
knot-dispatch skill's documented contract ("a running service picks
the entry up from the queue") is true again as of this fix; the
consulting notes' "restart required" workaround can be retired once
the fixed binary is installed.

### 2026-11-30 — Raised

Raised from the consulting session's manual `PlanRequested` dispatch
(software-factory-rig shim rig): entry written 15:09:41, `change queue+`
15:09:52, undelivered through 4+ idle minutes, delivered seconds after a
service restart at 15:14:06. Mechanism measured in v0.69.0 source as §2.
Workaround in the field, per this measurement: manual queue writes
against a live service are only dependable after a restart (or paired
with any organic event); document in the consulting dispatch notes until
the fix ships.

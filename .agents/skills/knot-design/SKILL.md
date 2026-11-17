---
name: knot-design
description: "Design looms and knots for the Knot agent orchestration framework. Covers idempotency, naming conventions, responsibility boundaries, domain direction, loop design, loop-breaking patterns, the behaviour-in-skill boundary (a knot file is wiring — identity, event/strand declarations, a one-line intent — procedure belongs in a skill), and multi-session task-list design (choosing a durable store for knots whose work spans sessions)."
license: MIT
metadata:
  author: Knot Team
  version: "1.9.0"
  compatibility: "Knot 0.63.0+"
---

# Knot Design Skill

Design looms and knots that are idempotent, correctly scoped, and resilient
to feedback loops.

This skill captures design principles learned from building and debugging
real Knot rigs. Use it when planning a new loom, reviewing knot boundaries,
or diagnosing loop behaviour.

---

## Terminology in Knots, Profiles, and the Rig

The markdown body of a knot (its instructions), the `event-description`
frontmatter field, and profile system prompts are **injected directly into
the agent's prompt**. Every agent invocation also includes `AGENTS.md`,
which references the Knot glossary (`knot-glossary.md` installed as a
skill). Because knot-specific terms are always defined and always
available in context, their use inside the rig **improves clarity of
scope, data flow, and responsibility** — it does not harm portability.

Therefore knot-specific terms are **encouraged** inside the rig:

1. **Knot body instructions** — use "strand," "tie-off," "knot," "loom,"
   and "event" to convey precise scope and data flow.
2. **`event-description` fields** — use "Emitted" and other knot
   terminology naturally; these terms are always defined via the glossary.
3. **Profiles** — knot terminology in system prompts is fine because the
   glossary is always available to the agent.

### Style Reference

| Term (encouraged inside the rig) | Meaning |
|---|---|
| strand | the input file or event that triggers this knot |
| tie-off | this knot's final output document |
| knot | this specific task/agent workflow |
| loom | the domain work area grouping related knots |
| event | a message a producer knot may emit for consumers |

### Where Terminology is Forbidden

Knot-specific terms must **not** appear in:

- **Skill documents** (`.agents/skills/*`) — skills are orchestrator-agnostic per the `knot-abstractions` layering; they describe generic behaviours, not Knot-specific wiring.
- **Project-space documents** (`project/`) — domain/application knowledge that must remain portable and domain-pure.
- **Any shared/reusable artifact** intended for cross-rig or cross-orchestrator reuse.

### Examples

**❌ Bad — vauge terminology **

```markdown
You are a task agent. Read the input file, inspect the workspace,
and write your final response. This guidance is reusable across
orchestrators.
```

> The above might be fine for a skill, but when it appears in a knot body
> inside the rig, it loses precise scope information ("task" could be any
> of several validation knots; "input file" doesn't convey the event
> trigger semantics).

**✅ Good — uses knot terminology inside the rig:**

```markdown
Read the strand. Inspect current state. Append findings to the tie-off
file. If what you did matches an event a subscriber has declared, emit
the event name in your tie-off — the subscriber's `event-description`
defines what the event carries.
```

> Inside the rig, these terms are always defined via the Knot glossary
> in AGENTS.md, so they enhance clarity, not harm it.

---

## Behaviour-in-Skill — the Wiring Boundary

A knot file is **wiring, not a procedure**. It declares exactly three
things:

1. **Identity** — `name`, loom placement.
2. **Wiring** — `agent-profile-ref`, `strand-dir`, event subscriptions.
3. **At most a one-line intent** — role and goal in one sentence.

Procedural behaviour — numbered steps, write contracts, format
definitions, multi-paragraph prose — belongs in a **skill** (the
knot's profile references it, or its intent line does). Skill
behaviour is the only behaviour that gets versioned, audited, and
reused: the skill ecosystem is where lint and conformance records
apply, and rig documents sit outside it. Inline procedures also
duplicate a project document's write contract across several rig
documents at once.

Profiles sit one step away from the wiring: they may carry ownership
and scope **tables** (declared data, not procedure), but not
procedures.

**The measurable boundary.** This is the line the `knot-lint` check
family 1 applies. *Prose* is the body **excluding frontmatter,
fenced code blocks, and markdown table lines** (tables are declared
data, not procedure):

| Document | Prose limit | Numbered steps | Verdict |
|----------|------------:|---------------:|---------|
| Knot (`*-loom/*.md`) | > 80 words | ≥ 3 | WARN finding |
| Profile (`profiles/*.md`) | > 400 words | ≥ 5 | WARN finding |

*Calibrated 2026-10-23 (plan 098 phase 1): measured against the fixture
rigs and the two live calibration rigs — the knot repo's rig
(wiring-only knots, 2 words of prose) and the software-factory rig
(rig-document floor at 425 words). The limits sit in the gap between
them: every wiring-only document clears the knot limit with room to
spare, and every procedure-bearing software-factory document
(158–1547 words) crosses it. No threshold had to move. Profiles carry
the looser bound because they may hold ownership/scope tables (tables
ever count as prose). The same values are recorded in the repo's
`docs/design-guide.md` (closes the plan 098 phase 0 placeholder).*

Two companion norms the lint enforces with the same measurability:

- **Single editor.** At most **one** rig document holds write rights
  over a given project document; every other rig reference to it is a
  read. Two or more editors over one document is a finding (check
  family 2).
- **No format-bootstrap circularity.** A format's source of truth is a
  skill or a normative document — never the runtime data file it
  governs (check family 4).

**Event payload contracts have a single home — the subscriber.** The
subscribing knot's `strand-dir` + `event-description` frontmatter is the
**single normative home** of what an event carries. It is injected into
the subscriber's prompt, so the consumer always has the contract in
guaranteed context — the event is defined by what its consumer expects.
Two prohibitions follow:

- **The producer never knows the consumers.** A producer knot names the
  event it emits (a wiring verb — legal); it never enumerates payload
  keys "for" consumers or describes consumer expectations.
- **No body restates a payload contract.** Knot and profile bodies may
  use event names and the read/emit verbs — the encouraged-terminology
  rule above stands — but a payload/key list in a body is a defect: the
  body says "read the strand" / "emit `X`", nothing more.

---

## Idempotency — The First Rule

A knot can retrigger multiple times from the same strand. The strand
does not advance — Knot re-reads it whenever the strand file changes
or the loom is reprocessed. Therefore **every knot must be idempotent**.

### What Idempotency Means for Knot Design

A knot is not a one-shot script. It is a **goal-seeking agent** that:

1. **Reads its strand** (the trigger file that changed).
2. **Inspects current state** of whatever it is responsible for.
3. **Compares** the strand's requirements against current state.
4. **Applies only the changes needed** to reach the goal.
5. **Reports** what it did (or why nothing was needed).

If the knot runs again on the same strand, steps 2–4 find that the goal
is already achieved, and no further changes are made.

### Designing for Idempotency

Write knot instructions that are **goal-focused, not step-focused**:

**❌ Bad (step-focused — fails on re-run):**

```
1. Create the plan file
2. Add phase 0
3. Add phase 1
```

If the strand re-triggers, this appends duplicate phases.

**✅ Good (goal-focused — idempotent):**

```
Ensure the plan file exists at project/plans/<slug>.md and contains
phases that deliver [goal]. Inspect the file first. If it already
contains aligned phases, make no changes. If phases are missing or
misaligned, update in place.

Write your final response to the output document.
```

### Idempotency Checklist

When designing a knot, verify:

- [ ] Instructions begin with a **goal statement**, not a procedure
- [ ] The knot **reads current state before writing**
- [ ] The knot can explain **why no changes were needed**
- [ ] Re-running on the same strand produces **no additional mutations**
- [ ] Tie-off output is **append-only** (never rewrite previous entries)

---

## Naming and Responsibility

A knot's name and loom placement encode its **responsibility** and
**data flow direction**.

### Convention: `<source-domain>-<target-action>`

Name the knot after what it reads and what it does:

| Knot name | Reads (strand-dir) | Writes/Updates | Meaning |
|-----------|-------------------|----------------|---------|
| `prd-planner` | `project/prds/` | `project/plans/` | PRD changes → create/align plans |
| `adr-planner` | `project/adrs/` | `project/plans/` | ADR changes → align plans |
| `plan-architect` | `project/plans/` | `project/adrs/` | Plan changes → inform ADRs |
| `architecture-planner-prds` | `project/prds/` | `project/adrs/` | PRD changes → draft ADRs |

### Placing Knots in Looms

Group knots into looms by **domain concern**, not by file system:

- `planning-loom/` — knots that produce or maintain plans
  - `prd-planner.md` — PRD → plan creation
  - `adr-planner.md` — ADR → plan alignment
- `architecture-loom/` — knots that produce or maintain ADRs
  - `architecture-planner-prds.md` — PRD → ADR drafting
  - `plan-architect.md` — plan → ADR feedback

A loom is a **namespace for a domain of responsibility**, not a
technical grouping. If a knot writes plans, it belongs in the planning
loom regardless of what it reads.

### Anti-Pattern: Duplicate Responsibility

**❌ Bad:** Two knots in different looms that read the same strand
directory and write to the same output directory with overlapping logic.

```
planning-loom/adr-planner.md       ← reads ADRs, writes plans
architecture-loom/adr-planner-plans.md ← reads ADRs, writes plans (duplicate!)
```

Both fire on `project/adrs/` changes and both rectify plans. The second
is a duplicate with slightly more verbose rules — it adds no new
capability and risks conflicting edits.

**✅ Good:** Each data flow direction has exactly one knot.

```
ADR → plan : planning-loom/adr-planner.md
plan → ADR : architecture-loom/plan-architect.md
PRD → ADR  : architecture-loom/architecture-planner-prds.md
PRD → plan : planning-loom/prd-planner.md
```

### The Real Mistake That Created the Duplicate

The knot `adr-planner-plans` was intended to be a knot that reads
**plans** and updates **ADRs** — i.e., "when a plan is drafted, check
if the ADRs capture what the plan is trying to achieve." Its true name
was `plan-architect`. Because it was placed in `architecture-loom/`
with a name suggesting "ADR → plans," it was written as a duplicate of
`adr-planner` instead of as its complementary reverse-flow knot.

**Lesson:** Name the knot after its actual data flow direction
(`<source> → <target>`), not after what you think it should be called.
The name is the specification.

**Concrete example:** The knot `adr-planner-plans` was intended to read
plans and update ADRs. But its name suggested "ADR → plans," so it was
written as a duplicate of `adr-planner` instead of as the complementary
`plan-architect`. Renaming it to `plan-architect` made its true purpose
obvious: it reads plans (source) and architects (acts on) ADRs (target).

---

## Events as Signals — One Reason to Change

Events are the primary mechanism for knots in one loom to inform knots
in another. They are **signals**, not commands. The event announces
that something happened; the target knot owns all investigation and
reaction.

### The Event Contract

An event strand is a markdown file with frontmatter carrying **facts**
and a body carrying **context**. The target knot reads the event and
then investigates whatever state it is responsible for.

**Frontmatter — the signal (immutable facts):**

```yaml
---
event-id: <EventName>
target-knot: <knot-name-or-loom>
timestamp: <ISO-8601>
<fact-key>: <fact-value>
---
```

**Body — the context (read-only narrative):**

```markdown
## Event: <EventName> from <source-knot>

<Narrative explanation of what happened. The target knot can use this
for context but must not treat it as an instruction.>
```

### Events Carry Facts, Not Instructions

**❌ Bad — the event tells the target what to do:**

```markdown
---
event-id: NonConformance
---

## Event

Go look up the plan and create a rectification plan.
You should make the plan at R-005-browse-common-rectify.
Then update the master plan index.
```

The event has become a command. It has absorbed the target knot's
responsibility. If the target knot changes its process, the event
format also needs to change — two things changing for one reason.

**✅ Good — the event states what happened:**

```markdown
---
event-id: NonConformance
plan: 005-browse-common
ci-job: frontend
scenarios: Remove a member, Create a 1-to-1 private Common
result: NOT RUN
---

## Event: NonConformance from completion-validator

TestReady event declared 6 scenarios as delivered. Vitest validation
found only 2 covered by tests. 4 scenarios are NOT RUN.
```

The event announces facts. The target knot (e.g. `nonconformance-planner`)
reads these facts, reads the plan, reads the BDD spec, and decides
what kind of rectification is needed. The event has **one reason to
change**: the validation result. The target knot has **one reason to
change**: the rectification process.

### Why This Matters — SOLID Applied

The **Single Responsibility Principle** applies to events as well as
to code. An event should have **one reason to change**: the state it
represents. It should not encode the reaction logic of its consumer.

```
Event (source knot)      Target knot
─────────────             ─────────────────
States a fact             Reads the fact
One reason to change:     One reason to change:
the thing that happened    the reaction process
```

If the event contained instructions for the target, then any change
in the target's process would also require changing the event format.
Two things changing for one reason — a SOLID violation.

### The Source Loom Owns Event Emission

The knot that emits an event lives in the loom where the **mutation
that caused the event** occurred. The event is a record of that
mutation. It does not contain the target's reaction.

Crucially, the producer knot does not declare its events. It does not
know it has consumers. The consumer declares the subscription via
`strand-dir`, and Knot injects the emission instructions at runtime.
This is a fundamental asymmetry:

```
Consumer side  (declares):
  strand-dir: "event:completion-validator:NonConformance"
  event-description: "Triggered when validation fails"

Producer side  (runtime — injected by Knot):
  ## Agent Events
  Other knots are listening for events you may emit.
  Events you may emit: NonConformance
  If an event occurred, emit in your tie-off:
    event: NonConformance
```

The producer's `.md` file contains no reference to `NonConformance`.
If you change your mind about who listens, you edit only the consumer.
The producer never needs to change.

For example:
- `completion-validator` emits `NonConformance` → lives in `validation-loom`
  because validation is where the non-conformance was discovered
- The event carries `plan`, `ci-job`, `scenarios`, `result` → facts about
  what validation found
- The event does NOT contain "create plan R-005-rectify" → that is the
  `nonconformance-planner` knot's job

### Designing an Event — Checklist

When designing an event between two knots:

- [ ] The event frontmatter carries **facts only** (identifiers, values)
- [ ] The event body provides **context** (narrative), not instructions
- [ ] The event has **one reason to change** (the state it represents)
- [ ] The target knot can **reproduce the full picture** from its own state
- [ ] The event does **not encode the target's process**
- [ ] If the target's process changes, the event format **does not need to change**
- [ ] The event name describes **what happened**, not what should be done
  (`NonConformance`, not `CreateRectificationPlan`)
- [ ] The target knot is named after what it reads and what it does
  (`nonconformance-planner`, not `plan-creator`)

---

## Event Subscription Design

When designing knots that consume events, choose the right subscription
level to keep your rig maintainable.

### How Event Wiring Works

Events are a **Knot runtime mechanism**, not something knots hardcode
in their instructions. The wiring is entirely declarative:

1. **Consumer declares the subscription** using `strand-dir` in its
   frontmatter:

   ```yaml
   strand-dir: "event:<producer-target>:<EventName>"
   ```

   This means: "listen for `<EventName>` events emitted by knots in
   `<producer-target>`." The `<producer-target>` is either a knot ID
   (knot-level) or a loom ID ending in `-loom` (loom-level).

2. **Knot discovers the subscription** at startup (Knot 0.63.0+, plan
   099). The `event:` URI is a **subscription descriptor** — nothing is
   created or watched on disk for it (the per-`EventId/` dispatch
   directories retired).

3. **Knot injects event instructions** into the producer's prompt at
   runtime — grouped by event ID, deduplicated across consumers. The
   producer knot does not need to know it has consumers; Knot tells it
   how and when to emit.

4. **Producer emits in its tie-off** (`event: EventName` or an
   `occurred: false` acknowledgement). Knot parses it and **queues
   directly** — one payload-bearing `Event`-kind entry per subscriber
   in `tie-offs/<rig>/events/` (the payload is in the entry; no
   dispatched file is written).

5. **Consumer runs from its queue entry** — the delivery is rendered
   into its prompt in place of a strand file to read.

```yaml
# Consumer declaration — this is the ONLY wiring needed
strand-dir: "event:completion-validator:DependencyIncomplete"
event-description: >
  Trigger if development skips a CI where the SAD defines an order.
```

Multiple knots can listen to the same event. Each knot in its own
loom processes it independently according to its own responsibility.

| Event | Listeners | Each Does |
|-------|-----------|----------|
| `ProgressReport` | `documentation-loom/progress-journalist`, `review-loom/implementation-review` | One writes docs, one reviews code |
| `TestReady` | `validation-loom/completion-validator` | Validates against BDD |
| `TestReady` | `planning-loom/dep-order-planner` | Checks CI dependency order, creates upstream plans |
| `NonConformance` | `planning-loom/nonconformance-planner` | Creates rectification plan |

### Knot-Level vs Loom-Level Subscriptions

**Knot-level** (`event:<knot-name>:<EventId>`) subscribes to events
from a *specific* producer knot. Use when:
- You need events from exactly one known producer.
- Different knots in the same loom emit different event types.
- You want precise control over which producer triggers the consumer.

**Loom-level** (`event:<loom-name>:<EventId>`) subscribes to events
from *any knot* within a loom. Use when:
- Multiple knots in a loom can emit the same event type.
- You expect knots to be added to the loom over time.
- The consumer doesn't care which specific knot produced the event,
  only that the event occurred within that domain.

### When to Prefer Loom-Level

```
# ❌ Knot-level — repetitive when multiple producers exist
strand-dir: "event:prd-planner:PlanCreated"
strand-dir: "event:adr-planner:PlanCreated"   # separate knot needed!
strand-dir: "event:goal-planner:PlanCreated"   # another one!

# ✅ Loom-level — one subscription covers the whole loom
strand-dir: "event:planning-loom:PlanCreated"
```

With loom-level, adding a new knot to `planning-loom` that emits
`PlanCreated` automatically triggers the consumer — no subscription
changes needed.

### Loom-Level Design Checklist

When choosing a loom-level subscription:

- [ ] Multiple knots in the loom *can* emit the same event type
- [ ] The consumer's logic is *producer-agnostic* (doesn't need to know which knot produced it)
- [ ] The loom's knot set might grow over time
- [ ] The target loom name ends in `-loom` (required by convention)

### Event Injection Scope

With a loom-level subscription to `event:planning-loom:PlanCreated`:
- **Every knot** inside `planning-loom` receives event injection
  instructions in its prompt.
- This means every knot knows it should emit an `event:` block in its
  tie-off if the event occurred during its turn.
- Events from knots that *don't* actually trigger the event simply
  emit `event: None` — no harm.

### Resolution Precedence

If a target name matches both a knot name and a loom name:
- Loom-level takes precedence if the target ends in `-loom`.
- This is a naming constraint: knot names should not end in `-loom`.

### Backward Compatibility

All existing `event:<knot-name>:<EventId>` URIs continue to work
unchanged. The loom-level feature is additive — no migration needed
for existing subscriptions.

---

## Loop Design

When you have knots flowing in opposite directions, you create a
**feedback loop**:

```
ADR change → adr-planner updates plan
Plan change → plan-architect updates ADR
ADR change → adr-planner updates plan
Plan change → plan-architect updates ADR
...
```

This is **correct and expected**. The loop converges when both sides
agree — no more changes are needed on either side.

### System-Event Subscribers: Loop Discipline (0.41.0)

System events (0.41.0+) are *terminal or lifecycle facts* about a run —
`KnotFailed`, `KnotCompleted`, `TimeoutExceeded`, `QueueIdle`, and the
retry events. Subscribing to them adds **reaction edges** to the event
graph. Unlike agent-emitted events (the agent's own deliberate choice),
a system event fires whether or not the agent intends it. Design
subscriber knots accordingly.

**Rule: keep the system-event fan-out acyclic or convergent.**

- **Self-exclusion is automatic.** A knot's own terminal outcome is
  *never* dispatched back to it: a knot that subscribes to its own
  `KnotFailed` / `KnotCompleted` will not re-trigger on itself. The only
  sane "self" consumer of one's own terminal failure would be an
  infinite loop, so the engine forbids it outright. You cannot build a
  self-retry on a knot's own failure.

- **Cross-knot failure→retry loops must be bounded.** A `retry-runner`
  that subscribes to `event:*:KnotFailed` and re-triggers the failing
  knot creates a retry loop. Without a bound, a persistently failing
  knot retries forever. Apply the existing break patterns (status-gating,
  max-iteration count, one-way authority) — or simply make the subscriber
  *observe* (record/alert on failure) rather than *retry*. Prefer
  idempotent reaction over automatic re-trigger.

- **Per-attempt events fan out once per attempt, not per run.**
  `SessionResumed`, `KnotEmptyResponse`, `AgentInactivity`, and
  `ContextCompacted` fire once *per retry attempt*. A run that retries 3
  times fires a subscriber 3× for that event. This is accepted by design
  (the vocabulary is open and mirrors the log); the mitigation is the
  standard **idempotency** discipline — a subscriber keyed on the same
  `(knot, strand)` must behave identically whether it sees the event 1×
  or 4×. If a consumer cannot be made idempotent under re-delivery, do
  not subscribe to a per-attempt event.

- **`QueueIdle` is rig-scoped and burst-bound.** It fires once after the
  strand queue drains following a burst — a natural "batch finished"
  hook. It is the only system event whose producer token is the rig ID.

### How Loops Converge

Each knot is idempotent and goal-focused. The loop terminates when:

1. `adr-planner` runs: plan already aligned with ADR → no changes
2. `plan-architect` runs: ADR already captures plan's needs → no changes
3. Both knots report "no changes needed" → convergence reached

The tie-off sections (the unified `tie-offs/<rig>/tie-offs.log`, plus the
per-run git commits) provide the audit trail showing each iteration
and the eventual stable state.

### Designing Knots That Loop Well

**Rule 1: Each knot has a single, clear goal.**

The `adr-planner` goal: "plans reflect the ADR's decision."
The `plan-architect` goal: "ADRs capture what the plan needs."

These goals are different but compatible. If both knots had the same
goal, the loop would be vacuous (no information flows).

**Rule 2: Each knot reads the other's output as input, not as authority.**

The `adr-planner` treats the ADR as authoritative for architecture
decisions but may note that the plan reveals a gap.
The `plan-architect` treats the plan as authoritative for what is being
built but may note that the ADR already covers it.

**Rule 3: Knots append observations, they don't overwrite the other's work.**

The `plan-architect` might add a note to an ADR:
"Plan 002 introduces concept X — consider whether this needs a decision."
It does not rewrite the ADR's decision.

### Detecting and Breaking Loops

Sometimes a loop does not converge. Design for this.

#### Detection Patterns

**Pattern 1: Tie-off oscillation.**

If the same knot produces different tie-off conclusions on
consecutive runs (e.g., "changed A → no change → changed A"),
the loop is oscillating rather than converging.

The knot should detect this by querying its own recent tie-off sections
before acting (grep `^## knot=<this-knot> ` in
`tie-offs/<rig>/tie-offs.log`, or the run commits). If the last two
sections show opposite actions on the same strand version, log a
warning and defer to human review.

**Pattern 2: Strand version pinning.**

Each strand modification has a file mtime or content hash. If a knot
detects it has already processed the same strand content (comparing its
tie-off record against the current strand hash), it skips processing.

**Pattern 3: Maximum iteration count.**

A profile system prompt or knot instruction can enforce a guard:
"If this ADR has been modified more than N times by this knot, stop
and report for human review."

#### Breaking Patterns

**Break 1: One-way authority.**

Designate one knot as the authority for each domain:
- ADRs are authoritative for architecture decisions → only user or
  `architecture-planner-prds` creates them; `adr-planner` reads them;
  `plan-architect` only appends observations.
- Plans are authoritative for implementation scope → only user or
  `prd-planner` creates them; `adr-planner` aligns them; `plan-architect`
  reads them.

When authority is one-way, the loop has a natural stop condition:
the authoritative side does not react to the other's changes.

**Break 2: Status-gating.**

A knot only acts when the strand is in a specific status. This creates
a **lifecycle-driven loop** that advances through states rather than
oscillating on the same state.

The ADR → plan → ADR loop uses a three-state ADR lifecycle:

| Status | Icon | Who sets it | adr-planner acts? |
|--------|------|-------------|------------------|
| `🔴 Draft` | Initial draft | `architecture-planner-prds` | **No** |
| `🟡 Review` | Needs user approval | `plan-architect` only | **No** |
| `🟢 Approved` | User approved | User only | **Yes** |

The `adr-planner` has a hard gate: it checks the ADR status as its
first step. If Draft or Review, it reports "no changes made" and exits.
This means the loop can only advance when the user approves — the human
is the gate between iterations.

```
Plan change → plan-architect reviews ADRs → adds detail → 🟡 Review
     ↑                                              |
     |            User approves → 🟢 Approved        |
     |            adr-planner updates plan ----------┘
```

Without status-gating, the loop would oscillate:
adr-planner changes plan → plan-architect changes ADR → adr-planner
changes plan again. With status-gating, the loop advances through
statuses and only proceeds when the user explicitly approves.

**Break 3: Strand acknowledgement.**

The knot appends an acknowledgement line to its tie-off:

```
Processed ADR-001 (sha256: abc123...) — no changes needed
```

On re-trigger, the knot reads its previous tie-off sections (its own
sections in `tie-offs.log` / its commits), compares the strand hash.
If the hash matches, the knot skips: "Already processed this version."

### Loop Design Checklist

When designing a pair of knots that form a loop:

- [ ] Each knot has a **different goal** (information actually flows)
- [ ] Each knot is **idempotent** (re-running converges)
- [ ] One knot is the **authority** for each domain (breaks infinite loops)
- [ ] Tie-off sections provide an **audit trail** of iterations
- [ ] A **stale-strand check** exists (skip if strand content unchanged)
- [ ] A **human-escalation path** exists (max iterations or oscillation detection)

---

## Multi-Session Work & Task-List Stores

A knot is designed to reach its goal in one invocation, and most knots should
stay that way. But some work is larger than one context window: the knot
enumerates or iterates an **unbounded set** (every CI, every delivered file,
every user story), or a single item can balloon as it is worked. When work
spans several sessions the question is not *whether* to carry a list forward —
it is **where the list lives, and how far its durability must reach**.

### First, does the work fit one session?

Decide this before choosing a store:

- **Single bounded unit → no task list.** The knot names exactly one unit of
  work and emits one bounded output. Adding a list is pure overhead.
- **Read-bloat, not a backlog.** A knot that overflows because it *reads* too
  much into one window (scanning a large tree, ingesting many inputs) does not
  need a list either — it needs **bounded reads**. A checklist does not shrink
  an oversized prompt; only narrower scope does.
- **Genuine backlog → choose a store** (below).

> **Do not reach for a task list by default.** In a well-decomposed rig most
> knots are single-unit or read-bounded. Reserve multi-session design for knots
> that actually work a list of items — and do not opt them into multi-session
> machinery unless they do.

### The four stores

A store's whole job is to survive the gap between one session ending and the
next beginning. They differ by **durability scope** — how far the list must be
trusted to outlive a session.

| Store | Durability reaches | Choose when | Cost |
|-------|--------------------|-------------|------|
| **None** | Not at all — single session | Single bounded unit; or read-bloat | (n/a — don't add one) |
| **Chain accumulator** | One continuation **chain** | Backlog fits within one bounded chain; items semi-independent | Serial; lost if the chain breaks (cap / budget) |
| **Durable file (checklist)** | The whole **batch**, across dispatches | Backlog may exceed one chain, span dispatches, or items interdepend | Must own a writable, git-tracked path |
| **The queue (fan-out)** | The whole batch, **per item**, in parallel | Many **independent** items | Event/queue overhead; needs a de-duplicating, idempotent worker |

Two of these rows are load-bearing:

- **The queue *is* a durable task list.** A producer that emits one event per
  item and a consumer that processes one item per session already get a durable,
  resumable, **at-least-once**, per-item-fault-isolated, parallel-drained
  backlog — for free, on the runtime's own primitives. A hand-rolled checklist
  inside one knot is a *re-creation of a queue* for a knot that has a single
  input and cannot otherwise carry a backlog. For **independent** items, prefer
  the queue over a chain: a continuation chain is serial and count-capped, so it
  is strictly worse for embarrassingly-parallel work.
- **The chain accumulator is only as durable as the chain.** It carries the
  remaining work *in the continuation itself*. If the chain stops (a cap, or the
  run budget is exhausted) and the batch continues on a later dispatch, the
  accumulator is **gone** — facts that must survive a batch spanning dispatches
  belong in the durable file, not the accumulator. That is exactly the line
  between the chain store and the file store.

### Choosing the store — checklist

- [ ] Single bounded unit? → **None.** Stop here.
- [ ] Pressure is **read-bloat** (too much *input*)? → **None**; bound the reads.
- [ ] Items are **independent** and numerous? → **Queue (fan-out).**
- [ ] Items **interdepend**, or the backlog can **outlive one chain** (exceed a
      bounded hop count, or span dispatches)? → **Durable file.**
- [ ] Backlog is **small and one-chain-bounded**? → **Chain accumulator**
      (cheapest multi-session store — no file).

### The split rule — the termination guarantee

A backlog terminates only if it **shrinks toward empty**. If a single item can
grow larger than one session, the knot must **split it into strictly smaller
items rather than attempt it whole**. Items are bounded below (an item is at
least one indivisible action), so they cannot split forever — every item
eventually becomes small enough to finish and the list drains.

This is a **rig-side guarantee**: the runtime never inspects the list, so the
split convention written in the knot's instructions is the only enforcement. A
knot without it can hang on one item that will never fit.

### Two properties the store rests on

- **Idempotency is load-bearing across sessions, not just re-runs.** The same
  First Rule that makes a re-trigger safe is what lets a *later* session resume:
  the resumed session replays from the durable store (file / queue / committed
  files), so re-entry must be a **no-op for items already done**. A store whose
  items cannot be safely re-attempted breaks the chain exactly where recovery
  needs it.
- **Pointer, not copy.** The hand-forward carries a **pointer** to durable state
  (the checklist path, the commits) plus a **thin next-step brief** — never a
  re-statement of the working context. Re-stating both re-derives (wasteful) and,
  because it changes the head of the prompt, busts the provider's cached prefix
  on every hop. Pointers keep each session small and robust to a compaction.

### Knot wiring — the context water-mark (0.42.0+) & handoff (0.43.0+)

The runtime supplies two seams, from different releases: the **context
water-mark** (0.42.0+, `pi-rpc` only — it reads live context usage over the
runner's RPC protocol) and the **handoff chain** (0.43.0+, extended to
event-source knots in 0.44.0). When a knot's model alias carries a context
wrap-up limit (`ctx-wrap-up-limit`), at the water-mark the `pi-rpc` runner
injects a one-shot wrap-up instruction, and the knot is then expected to
persist its list (to whichever store it chose above) and declare whether work
remains.

Design consequences:

- **The engine is list-blind.** It never reads or writes the checklist. The seam
  is a single tie-off declaration — *work remains* (self-continues) or *nothing
  remains* (batch complete). Everything about the list's shape, format, and
  location stays the rig's choice; the four-store ladder above is the rig's to
  apply.
- **The water-mark is not the store decision.** The limit only decides *whether
  the handoff clause is in the prompt and can fire*. Two knots on the same
  water-marked alias may use different stores (one a chain, one a file). Choose
  the store by the checklist above — never by "is it water-marked".
- **Cross-fire for the queue store.** A continuation delivered to an
  event that *multiple* knots subscribe to re-triggers **every
  subscriber** — delivery is per-subscription (one queue entry per
  subscribing knot's `(loom, knot)`), so the runtime does not filter
  out knots the continuation was not addressed to. Mitigate by (a)
  making the worker **idempotent** (a cross-fired continuation is a
  no-op for a knot that is not its target) and (b) having the worker
  **honour an addressing field in the payload** (e.g. carry
  `target-knot` in the event payload and skip a continuation that is
  not addressed to it) — a worker convention the runtime does not
  enforce. Giving each unit of work its own event id still helps keep
  a single knot's backlog from piling into one queue of same-type
  entries — the same caution as *Event Subscription Design*.
- **Config lives in another skill.** The wrap-up limit, the runner/adapter that
  can steer mid-run, and the migration to 0.42 are **knot-init / knot-create /
  knot-update** concerns. This skill decides *whether* a knot spans sessions and
  *where* its list lives — not how the dial is wired.

### Multi-session design checklist

- [ ] Confirmed the work genuinely spans sessions (not single-unit or read-bloat)
- [ ] Store chosen by durability scope: none / chain / **file** / **queue**
- [ ] Independent + many → **queue**, not a serial chain
- [ ] A **split-if-too-large** rule is stated in the knot's instructions
- [ ] Items are **idempotent** — re-entry after a resume is a no-op for done items
- [ ] The hand-forward **points** at durable state, it does not **copy** context
- [ ] The knot declares work-remains / complete **explicitly** (never inferred)

---

## Designing a New Knot — Step by Step

### Step 1: Define the Data Flow

```
Source: <which strand-dir?>
Target: <what files does it create or modify?>
Direction: <source> → <target>
```

### Step 2: Name It

```
<source-domain>-<target-action>.md
```

Examples: `adr-planner`, `plan-architect`, `prd-planner`.

### Step 3: Define the Goal (One Sentence)

```
Goal: "<target> reflects <source>'s decisions/constraints."
```

### Step 4: Place It in a Loom

The loom matches the knot's **output domain**:
- Writes plans → `planning-loom/`
- Writes ADRs → `architecture-loom/`

### Step 5: Write the Instructions (Goal-Focused)

Knot instructions go in the **markdown body** (after the closing `---`),
not in frontmatter:

```markdown
---
name: <knot-name>
agent-profile-ref: <profile>
strand-dir: "<path>"
---

You are a <role>. <Goal statement>.

1. Read the input file (provided).
2. Inspect current state of <target domain>.
3. Determine if the goal is already met.
4. If yes, report "no changes needed" with explanation.
5. If no, apply minimal changes to achieve the goal.
6. Write your final response.

## Constraints
- Never overwrite work in <other domain> — only append observations.
- Re-running on the same input file must produce no additional changes.
```

### Step 6: Check for Loops

Does another knot read the target domain and write back to the source
domain? If yes:

- Document the loop in the knot's markdown body
- Ensure one side has authority (see Breaking Patterns above)
- Add a stale-strand check

### Step 7: Decide the Task-List Store

Does the knot reach one bounded goal, or work a backlog? If it works a backlog,
choose its store (see *Multi-Session Work & Task-List Stores*): none, chain
accumulator, durable file, or the queue — then state the **split-if-too-large**
rule and the **per-item idempotency** the store depends on. If it is a single
bounded unit, record "single session" and move on.

---

## Cross-Reference

**Before using this skill:** Read the `knot-abstractions` skill for the
layered architecture overview. Understanding the abstraction boundaries
between the rig engine, profiles, skills, and project layer is essential
for designing knots that respect separation of concerns.

Related skills:

1. **knot-abstractions skill** — foundational architecture overview
2. **knot-create skill** — create the `.md` files for looms and knots
3. **knot-inspect skill** — verify loom state and knot processing
4. **knot-init skill** — initialise the rig (prerequisite)

This skill covers the **design** decisions. Use `knot-create` for the
actual file writing and verification.

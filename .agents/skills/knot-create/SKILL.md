---
name: knot-create
description: "Create looms, knots, and profiles by writing .md files directly. Knot auto-discovers looms (directories ending in `-loom`) and parses knot definition files (`.md` files inside loom directories). Profiles live in `rig/profiles/`. Read `tie-offs/<rig>/state.json` to verify state after file changes."
license: MIT
metadata:
  author: Knot Team
  version: "5.14.0"
  compatibility: "Knot 0.67.0+"
---

# Knot Create Skill

Create and manage looms, knots, and agent profiles by writing `.md` files
directly to disk. Knot auto-discovers changes through its file watcher —
no registration is needed. Read `tie-offs/<rig>/state.json` to verify state after
file changes.

A **loom** is a directory inside the rig whose name ends in `-loom`.
Knot discovers these directories automatically and parses `.md` knot
definition files inside them. Each **knot** references a shared
**agent profile** that provides the LLM provider, model, tools, and
system prompt.

**State file:** `tie-offs/<rig>/state.json` (written when the state
changes — the writer ticks every 5 seconds but skips no-op writes,
so an unchanged mtime means the rig is idle)

---

## Core Philosophy

### File-First

All configuration is `.md` files with YAML frontmatter. Write files
directly to disk — Knot's file watcher picks up changes automatically.
No registration needed.

### Auto-Discovery

- Looms: any subdirectory of `rig/` ending in `-loom` is discovered.
- Knots: any `.md` file inside a loom directory is parsed as a knot.
- Profiles: any `.md` file in `rig/profiles/` is parsed as a profile.
  Profiles are read fresh from disk at processing time.

### Shim Rig (Knot 0.64.0)

If `rig/.workspace-agent-config.yaml` sets `external-rig: <path>`, the
rig is a **shim**: looms, knot files, and profiles are served from the
external rig directory. Create and edit workflow files in the **external**
rig — local `*-loom/` dirs and `profiles/*.md` in the shim are **ignored**
(each listed in a `[KNOT][CONFIG]` startup warning). Project-side config
(`models.yml`, adapter keys, instruction links) stays in the local rig;
external profiles' `model-ref` aliases resolve against the local
`models.yml`. There is no overriding — the two sides are disjoint. See
the `knot-update` changelog (0.64.0) for the full contract.

### Git-Friendly

All configuration is plain files tracked by git. Changes are visible
through diffs. No hidden state.

### Confirm Before Destructive Actions

Always confirm with the user before deleting a loom directory or profile
file. Summarise what will be removed.

---

## Prerequisites

1. Knot must be running (use `knot-init` skill if not)
2. A rig must be initialised (verified by checking `tie-offs/<rig>/state.json`
   exists and contains a `rig_path`)

---

## Domain Model

```
Project root
 ├── Rig (`./rig/`) — reusable source, its own git repo (user commits manually)
 │     ├── profiles/
 │     │     └── {name}.md         ← shared agent profiles
 │     └── {name}-loom/            ← loom directory (must end in `-loom`)
 │           ├── {knot-name}.md    ← knot definition files
 │           └── ...
 └── Runtime tree (`./tie-offs/<rig>/`) — project output, committed with project git
       ├── state.json              ← runtime state snapshot (auto-generated)
       ├── knot-service.log        ← service log (appended by the launcher)
       ├── tie-offs.log            ← unified tie-off log (every knot's sections)
       └── events/                 ← transient event queue (`*.json` entries)
```

- A **rig** is the top-level container for all looms and profiles. It
  holds **only reusable source** — no runtime data. Its runtime tree
  (tie-offs, logs, event queue, state) lives at `tie-offs/<rig>/` in the
  project root.
- A **loom** is a directory inside `rig/` whose name ends in `-loom`
  (e.g. `prd-review-loom`). Knot discovers these automatically.
- A **knot** is a `.md` file with YAML frontmatter inside a loom
  directory. It references a shared **agent profile** via
  `agent-profile-ref`. The markdown body (after the closing `---`)
  contains the knot's task-specific instructions. Each knot has a
  single input direction declared as `strand-dir` — either a filesystem
  path or an `event:` URI for event consumer knots.
- An **agent profile** is a `.md` file with YAML frontmatter stored in
  `rig/profiles/{name}.md`. The frontmatter holds structural metadata
  (name, provider, model, tools, timeout) and the markdown body contains
  the agent's system prompt (persona instructions). Multiple knots can
  reference the same profile.
- **Event delivery** (Knot 0.63.0+, plan 099): when a consumer knot
  uses an `event:` URI in its `strand-dir`, the URI is a **subscription
  descriptor** — it is not a watched path. When the producer emits the
  event, Knot queues a payload-bearing `Event`-kind entry per subscriber
  in `tie-offs/<rig>/events/`; the consumer runs from that entry. The
  per-`{EventId}/` dispatch subdirectories (and the per-knot
  `tie-off-{knot-name}.md` files) retired — `tie-offs.log` is the one
  tie-off log for every knot.

---

## Agent Workflow

### Create an Agent Profile

Profiles must exist before knots can reference them. Create a profile
first, then create knots that reference it.

1. **Gather required information** from the user:
   - `name`: Profile identifier (e.g. `fast`, `reviewer`, `coder`)
   - Model selection — **one of**:
     - `provider` + `model`: direct spec (e.g. `openai` / `gpt-4o`)
     - `model-ref`: an alias defined in `rig/models.yml` (resolved
       fresh at processing time — see “Model Registry” below)
   - System prompt: The agent's persona instructions (goes in the
     markdown body after the closing `---`)
   - `tools` (optional): List of pi tool names (e.g. `read`, `write`, `edit`, `bash`)
   - `thinking-level` (optional): Reasoning effort (`off`\|`minimal`\|`low`\|`medium`\|`high`\|`xhigh`). Overrides the alias default from `rig/models.yml` when set. Omit to let pi's default apply.
   - `timeout` (optional): Session timeout in seconds. If omitted,
     the runner's default of 300 seconds (5 minutes) is used.

2. **Check for existing profiles**: Read `tie-offs/<rig>/state.json` and check the
   `profiles` array. If a profile with the same name exists, ask the
   user whether to overwrite.

3. **Write the profile file** to `rig/profiles/{name}.md`:
   ```markdown
   ---
   name: fast
   provider: openai
   model: gpt-4o
   tools:
     - read
     - grep
     - find
     - ls
   ---

   You are a fast reviewer. Keep responses concise and direct.
   ```

   For long-running tasks (e.g. code generation across many files),
   set a higher timeout:

   ```markdown
   ---
   name: coder
   provider: openai
   model: gpt-4o
   tools:
     - read
     - write
     - edit
     - bash
   timeout: 600
   ---

   You are a code generation agent. Take your time to be thorough.
   ```
   - Ensure the `rig/profiles/` directory exists (create it if needed).
   - The `name` in frontmatter should match the filename stem.

4. **Verify creation**: Read `tie-offs/<rig>/state.json` (wait up to 5 seconds
   for the state writer to flush) and confirm the profile appears in
   the `profiles` array.

5. **Report success**: "Profile `fast` created at `rig/profiles/fast.md`."

### Modify a Profile

When asked to modify a profile, edit the `.md` file directly:

1. **Read the existing profile**: Read `rig/profiles/{name}.md` to see
   current values. If the file does not exist, the profile does not
   exist.

2. **Edit the file** at `rig/profiles/{name}.md` with updated
   values. Edit frontmatter for structural metadata (name, provider,
   model, tools, timeout) and the markdown body for the system prompt.

3. **Verify the change**: Read `tie-offs/<rig>/state.json` and confirm the profile
   entry is present. Note: the system prompt (body) is not in the state
   file — verify by re-reading the profile file. `timeout` is included
   in state.

4. **Report what changed**.

### Delete a Profile

When asked to delete a profile:

1. **Confirm with the user**: Read `rig/profiles/{name}.md` to show the
   profile's current configuration. Warn that knots referencing this
   profile will fail on next processing. Ask the user to confirm.

2. **Delete the file** at `rig/profiles/{name}.md`.

3. **Verify deletion**: Read `tie-offs/<rig>/state.json` and confirm the profile
   no longer appears in the `profiles` array.

4. **Report success**: "Profile `fast` deleted."

### List All Profiles

When asked to show all profiles:

1. Read `tie-offs/<rig>/state.json` and extract the `profiles` array.
2. Present a summary table with: Name, Provider, Model, Timeout (show
   "default" for null/missing values).

---

### Create a Loom with Knots

A loom is created by making a directory (ending in `-loom`) and writing
`.md` knot definition files inside it.

1. **Gather required information** from the user:
   - `id`: Loom identifier, must end in `-loom`
     (e.g. `prd-review-loom`, `docs-loom`)
   - At least one knot definition (see below)

2. **Check for duplicates**: Read `tie-offs/<rig>/state.json` and check the
   `looms` array. If a loom with the same ID exists, ask the user
   whether to modify the existing loom or choose a different ID.

3. **Verify profiles exist**: For each knot's `agent_profile_ref`,
   read `tie-offs/<rig>/state.json` and check the `profiles` array for the name.
   If missing, ask the user to create it first.

4. **Create the loom directory** at `rig/{id}/` (e.g. `rig/prd-review-loom/`).

5. **Determine event subscriptions** for each knot. Ask the user:
   "Does this knot consume events from another knot? (e.g.
   `event:quality-reviewer:ReviewCompleted`) — or from an entire loom?
   (e.g. `event:planning-loom:PlanCreated`) — or does it read from a
   normal filesystem directory?"
   If the knot consumes events, set `strand-dir` to the `event:` URI
   and optionally add `event-description`. The URI is a subscription
   descriptor — nothing is created or watched on disk for it; the
   consumer runs from its queue entry when the producer emits. For
   loom-level subscriptions, the target must end in `-loom`.

6. **Write knot definition files** inside the loom directory.
   For a single knot named `goals-review`:
   ```markdown
   ---
   name: goals-review
   agent-profile-ref: fast
   strand-dir: "project/prds"
   ---

   Review the goals section for clarity and measurability.
   ```
   Write this to `rig/prd-review-loom/goals-review.md`.

7. **Verify registration**: Read `tie-offs/<rig>/state.json` (wait up to 5 seconds
   for the state writer to flush) and confirm the loom and its knots
   appear in the `looms` array.

7. **Report success**: "Loom `prd-review-loom` created with 1 knot."

### Add a Knot to an Existing Loom

When asked to add a knot to an existing loom:

1. **Verify the loom exists**: Read `tie-offs/<rig>/state.json` and find the loom
   in the `looms` array.

2. **Verify the profile exists**: Read `tie-offs/<rig>/state.json` and check the
   `profiles` array for the knot's `agent_profile_ref`.

3. **Determine event subscription**. Ask the user:
   "Does this knot consume events from another knot? Or from an entire
   loom?"
   If so, set `strand-dir` to the `event:` URI and optionally add
   `event-description`. For loom-level subscriptions, the target must
   end in `-loom`. The URI is a subscription descriptor — the consumer
   runs from its queue entry when the producer emits (no dispatch
   directory is created).

4. **Write the knot file** as `{knot-name}.md` inside the loom
   directory (e.g. `rig/prd-review-loom/non-goals-review.md`):
   ```markdown
   ---
   name: non-goals-review
   agent-profile-ref: fast
   strand-dir: "project/prds"
   ---

   Review the non-goals section.
   ```

5. **Verify**: Read `tie-offs/<rig>/state.json` (wait up to 5 seconds) and confirm
   the new knot appears in the loom's `knots` array.

5. **Report success**: "Knot `non-goals-review` added to loom
   `prd-review-loom`."

### Modify a Knot

When asked to modify a knot, edit its `.md` file directly:

1. **Read the existing loom**: Read `tie-offs/<rig>/state.json` to see current
   looms and knots.

2. **Edit the file** at `rig/{loom-id}/{knot-name}.md` with updated
   frontmatter values.

3. **Verify**: Read `tie-offs/<rig>/state.json` (wait up to 5 seconds) and confirm
   the knot entry is present.

4. **Report what changed**.

### Delete a Knot

When asked to delete a knot:

1. **Confirm with the user**: Read `tie-offs/<rig>/state.json` to show the loom's
   current knots. Ask the user to confirm deletion.

2. **Delete the file** at `rig/{loom-id}/{knot-name}.md`.

3. **Verify**: Read `tie-offs/<rig>/state.json` (wait up to 5 seconds) and confirm
   the knot no longer appears in the loom's `knots` array.

4. **Report success**: "Knot `non-goals-review` deleted from loom
   `prd-review-loom`."

### Delete a Loom

When asked to delete a loom:

1. **Confirm with the user**: Read `tie-offs/<rig>/state.json` to show the loom's
   current configuration. Ask the user to confirm deletion.
   Note: this deletes the entire directory and all its knot files.

2. **Remove the loom directory** at `rig/{id}/`.

3. **Verify deletion**: Read `tie-offs/<rig>/state.json` (wait up to 5 seconds)
   and confirm the loom no longer appears in the `looms` array.

4. **Report success**: "Loom `prd-review-loom` deleted."

### List All Looms

When asked to show all looms:

1. Read `tie-offs/<rig>/state.json` and extract the `looms` array.
2. Present a summary table with: ID, Knot Count.

---

## Knot Definition File Format

Knots are `.md` files with YAML frontmatter inside a loom directory
(`rig/{loom-id}/`). Knot discovers them by scanning for `.md` files.

### Example Knot File

```markdown
---
name: prd-goals-review
agent-profile-ref: fast
strand-dir: "project/prds"
---

Review the goals section of this PRD. Check that:
- Each goal is specific and measurable
- Goals align with the problem statement
```

### Frontmatter Fields

| Field | Required | Description |
|-------|----------|-------------|
| `name` | **Yes** | Unique knot identifier (becomes the `KnotId`) |
| `agent-profile-ref` | **Yes** | Name of the agent profile to use (must exist in `rig/profiles/{name}.md`) |
| `strand-dir` | **Yes** | Input source — either a filesystem path (e.g. `"project/prds"`) or an `event:` URI. Event URIs support knot-level (`"event:quality-reviewer:ReviewCompleted"`), loom-level (`"event:planning-loom:PlanCreated"`), wildcard (`"event:*:KnotFailed"`), and rig-level (`"event:knot:QueueIdle"`, 0.41.0+) subscriptions. Paths are resolved relative to the project root. See **System Events** for the subscribable system-event catalog. |
| `event-description` | No | Semantic description of the event, injected into the producer's prompt. Only meaningful when `strand-dir` is an `event:` URI. |
| `git-versioned` | No | Whether to git-commit after each successful knot run. Defaults to `true`. Set to `false` to opt out. |
| `skills` | No | Explicit skill links for **this knot's sessions** (Knot 0.67.0+). A list of skill file/directory references, resolved relative to the **effective rig directory**. Unioned (de-dup on resolved path) with the profile's and rig config's `skills` lists — see **Explicit Skill Assignment**. Absent → nothing added at this surface. |

### Markdown Body

The text after the closing `---` is the knot's task-specific
instructions. At processing time this body rides the **user message**
(runtime data — the task the agent is asked to do), **not** the system
prompt. The system prompt carries the standing instructions (the
`# Tie-Off` and `# Subscriber Events` blocks) and the profile persona
(see the `knot-template` skill and **How Profiles Are Used at
Processing Time**).

The body must not be empty or contain only whitespace — the parser
will reject such files with a `KnotParseWarning`.

### Directory Resolution

- `strand-dir` is **relative to the project root**
  (the directory containing the `rig/` folder).
- Absolute paths are used as-is.
- Tie-off sections are appended to the unified log:
  `tie-offs/<rig>/tie-offs.log` (Knot 0.63.0+, plan 099 — the per-knot
  `tie-offs/<rig>/{loom-id}/tie-off-{knot-name}.md` files retired).

### Event Routing

Knots that consume events from other knots use an `event:` URI in their
`strand-dir` field. This is the single input-direction primitive —
each knot has exactly **one** `strand-dir`, whether it reads from the
filesystem or subscribes to events.

**Event URI format:**

```
event:<producer-target>:<EventId>
```

Three colon-separated parts. No escaping needed — targets are
kebab-case slugs (knot IDs or loom IDs), event IDs are PascalCase
identifiers.

**Four subscription positions:**

- **Knot-level** (existing): `event:<knot-name>:<EventId>` — subscribe
to events from a *specific knot*. Example:
  `event:quality-reviewer:ReviewCompleted`
- **Loom-level** (new in 0.26.0): `event:<loom-name>:<EventId>` —
  subscribe to events from *any knot* within a loom. The target must
  end in `-loom`. Example:
  `event:planning-loom:PlanCreated`
- **Wildcard** (new in 0.41.0): `event:*:<EventId>` — subscribe to the
  event from *any knot in the rig*. The `*` target matches every
  producer. Example: `event:*:KnotFailed`.
- **Rig-level** (new in 0.41.0, system events only):
  `event:knot:<EventId>` — subscribe to a rig-scoped system event
  (e.g. `QueueIdle`). The producer token is the **static engine token**
  `knot` (the Knot engine) — not the rig's directory name — so the
  subscription survives rig-directory renames and template reuse.
  Example: `event:knot:QueueIdle`. The rig-name form
  `event:<rig-id>:<EventId>` is a **deprecated** transitional alias
  (0.50.0+): still accepted, but new subscriptions must use `knot`.

Loom-level subscriptions are useful when multiple knots in a loom can
emit the same event type — the consumer subscribes once instead of
once-per-knot. Every knot in the subscribed-to loom receives event
injection instructions in its prompt.

The `*` wildcard is the rig-wide catch-all: it is how you build
"react to any knot that fails" consumers (see **System events** below).

**Consumer knot — knot-level (declares subscription via `strand-dir`):**

```markdown
---
name: refactor-planner
agent-profile-ref: coder
strand-dir: "event:quality-reviewer:ReviewCompleted"
event-description: >
  Emitted when a quality review is complete and findings are
  ready for planning.
---

Create a refactor plan when a quality review is complete.
```

The `event-description` field provides the semantic contract injected
into the producer's prompt. When absent, a generic message is injected.

**Consumer knot — loom-level (subscribe to any knot in a loom):**

```markdown
---
name: change-tracker
agent-profile-ref: fast
strand-dir: "event:planning-loom:PlanCreated"
event-description: >
  Emitted when any knot in the planning loom creates a new plan.
---

Track all plan creation events.
```

With a loom-level subscription, **every knot** inside `planning-loom`
receives event injection instructions. Events emitted by *any* knot
in that loom are dispatched to the consumer. The `-loom` suffix on
the target is the heuristic that distinguishes loom-level from
knot-level subscriptions.

**Producer knot (no declaration needed — Knot injects instructions):**

Before the producer knot runs, Knot scans all other knots' `strand-dir`
values for `event:` URIs that reference this knot as the producer, and
injects event instructions at the **beginning** of its prompt. The
injected block includes a `## Agent Events` heading, event descriptions,
and instructions to always emit an event block:

```
## Explicit Skill Assignment (Knot 0.67.0)

Every knot session is born with pi's **full skill discovery set**; a
`skills:` list adds an **explicit per-session skill-supply seam** at
three surfaces:

| Surface | Scope |
|---------|-------|
| `skills:` in `rig/.workspace-agent-config.yaml` | **every** knot session in the rig — the **project-side** seam |
| `skills:` in profile frontmatter | every knot served by that profile |
| `skills:` in knot frontmatter | that knot only |

Composition: **union, de-duplicated on the resolved path** (rig →
profile → knot order preserved), delivered as explicit `--skill`
spawn args. Entries are skill file/directory references — absolute,
`~/...`, `file://`, or relative (rig-config entries resolve against
the **local** rig directory, frontmatter entries against the
**effective** rig directory; `http(s)://` refused). **Additive by
default** (the declared set extends the discovery set; empty = full
discovery, zero migration); `skills-mode: exclusive` in the rig
config **narrows** instead (`--no-skills` + the declared set only).
Unresolvable entries warn (`[KNOT][EVENT] type=CONFIG
source=skill-assignment`) and are skipped — never vacuous. Everything
is re-read at each **new session** — a project can add, re-point, or
remove a skill import with no service restart; edits land on the next
new session, never mid-session.

```yaml
# rig/.workspace-agent-config.yaml
skills:
  - skills/theme-contract.md   # project behaviour skill, project-side
skills-mode: additive          # default; exclusive = narrowing
```

When the user asks to "give this knot/profile/rig that skill", write
the list entry at the **narrowest surface that covers the need**
(knot > profile > rig-config) — rig-config is where **project-specific**
skills belong, especially under a shim rig (the served workflow rig
stays architecture-neutral; each adopting project imports its own).

## Agent Events

Other knots are listening for events you may emit. If an event occurs
during your work, include an explicit event block in your tie-off using
the format shown.

Events you may emit:
- `ReviewCompleted` — Emitted when a quality review is complete and
  findings are ready for planning.

If an event occurred, emit in your tie-off:
```
event: ReviewCompleted
description: <short summary of what happened>
<additional fields as relevant>
```

If no events occurred, emit:
```
event: None
```
```

The producer writes the event block in its tie-off. Knot parses it,
matches it to consumer `event:` URIs, and queues one payload-bearing
`Event`-kind entry per matching subscriber in `tie-offs/<rig>/events/`
(Knot 0.63.0+; the per-consumer dispatch directories retired).

**How it works:**

1. Consumer sets `strand-dir` to an `event:` URI
   (`event:<producer-target>:<EventId>`), where `<producer-target>`
   is either a knot name (knot-level) or a loom name ending in
   `-loom` (loom-level). The URI is a subscription descriptor — nothing
   is created or watched on disk for it.
2. Consumer optionally provides `event-description` for the semantic
   contract injected into the producer's prompt.
3. Before a producer knot runs, Knot injects event instructions into
   its prompt (grouped by `event-id`, deduplicated across consumers):
   - For **knot-level** subscriptions: instructions are injected only
     into the named producer knot's prompt.
   - For **loom-level** subscriptions: instructions are injected into
     **every knot** within the subscribed-to loom.
4. Producer emits a structured event block in its tie-off
   (`event: EventId` or `event: None`).
5. Knot parses the tie-off and matches events:
   - **Knot-level**: `target == producer_knot_id` → match.
   - **Loom-level**: `target == producer_loom_id` (target ends in
     `-loom`) → match. If the target matches both a knot name and
     a loom name, loom-level takes precedence.
   - **Wildcard**: `target == *` → match any producer.
   - **Rig-level** (system events): `target == rig_id` → match a
     rig-scoped event such as `QueueIdle`.
6. Matching events queue one `Event`-kind entry per consumer in
   `tie-offs/<rig>/events/` with the payload embedded in the entry's
   `delivery` object; the consumer's run receives the rendered
   delivery in its prompt.

**Layout:**

```
tie-offs/<rig>/
├── state.json
├── tie-offs.log             ← unified tie-off log (every knot's sections)
└── events/                  ← transient queue
      └── {timestamp}-{rand}.json   ← filesystem + Event-kind entries
```

Multiple consumers can subscribe to the same producer event — each gets
its own queue entry.

**Loom-level vs knot-level — dispatch behaviour:**

Both subscription levels queue into the *same* events queue
(`tie-offs/<rig>/events/`). The only difference is *which producers
match*:

- **Knot-level**: only the named knot's events match.
- **Loom-level**: events from *any* knot in the named loom match.

When a consumer has both a knot-level and a loom-level subscription
for the same `EventId`, Knot deduplicates by event ID — the consumer
receives the event once regardless of how many subscriptions matched.

### System Events (subscribable, 0.41.0+)

Every system event Knot records to the service log is also
queued as a delivery to subscriber knots — not just the agent-emitted
events
above. A system event is a terminal or lifecycle fact about a run
(recorded whether or not the agent chose to emit it). Subscribe to one
with the same `event:` URI grammar; the producer token is the emitting
knot, the emitting loom, `*` (any knot), or the static engine token
`knot` (rig-scoped only).

Run outcome and retry events carry `strand-path` (plus, where
noted, a `session-id`). Config/lifecycle events carry no `strand-path`
(they are not tied to a strand).

**Run outcome — knot-scoped** (producer = knot ID):

| Event ID | When | Extra payload |
|---|---|---|
| `KnotProcessing` | A knot starts processing a strand | — |
| `KnotFailed` | The run failed (config error, agent failure, non-timeout) | `error` |
| `KnotCompleted` | The run succeeded | — |
| `KnotEventsMissing` | The run produced no expected events | `expected-events` |
| `TimeoutExceeded` | The run exceeded its timeout (knot-scoped despite living in the service log) | `error`, `session-id` |

**Run outcome — loom-scoped** (producer = loom ID):

| Event ID | When | Extra payload |
|---|---|---|
| `StrandIgnored` | A strand was ignored for the loom | `reason` |
| `StrandSkipped` | A strand was skipped | `reason` |
| `StrandProcessed` | A strand reached a terminal point (success or failure) | `error` (on failure) |

**Retry / session — knot-scoped** (producer = knot ID). These fan out
**once per attempt**, not per run — a retried run can fire a consumer
several times. Consumers must be idempotent.

| Event ID | When | Extra payload |
|---|---|---|
| `SessionResumed` | The session was resumed for retry | `session-id`, `attempt` |
| `KnotEmptyResponse` | The agent returned an empty response | `session-id`, `attempt` |
| `AgentInactivity` | The agent was killed for inactivity | `session-id`, `attempt`, `silent-secs`, `window-secs`, `blocked-call` |
| `ContextCompacted` | The context was compacted mid-run | `reason`, `attempt` |
| `ContextWrapUpSteered` | The `pi-rpc` runner steered the session to wrap up as the context crossed `ctx-wrap-up-limit` (Knot 0.42.0+; one-shot per run) | `session-id`, `context-tokens`, `limit`, `attempt` |

**Loom lifecycle — loom-scoped** (producer = loom ID):

| Event ID | When |
|---|---|
| `LoomStarted` | A loom is started (startup / discovery) |
| `LoomStopped` | A loom is stopped (shutdown) |
| `KnotParseWarning` | A knot file failed to parse |

**Knot lifecycle — knot-scoped** (producer = knot ID):

| Event ID | When |
|---|---|
| `KnotRegistered` | A knot is registered in a loom |
| `KnotDeregistered` | A knot is deregistered from a loom |
| `DirectoryCreated` | A knot's strand-source directory is created |

**Rig lifecycle — rig-scoped** (producer = **the engine** — the static
token `knot`):

| Event ID | When |
|---|---|
| `QueueIdle` | The strand queue drained (all pending events processed) after a burst |

Only `QueueIdle` is genuinely rig-scoped — subscribe with the static
engine token (or `*`): `event:knot:QueueIdle`. The rig-name form
`event:<rig-id>:QueueIdle` is a **deprecated** transitional alias
(0.50.0+): still accepted, but new subscriptions must use `knot`.

**Zero-consumer diagnostic (0.50.0+).** A rig-scoped dispatch that
matches no consumer logs one `[KNOT][SYSTEM]` service-log line naming
near-miss subscriptions (a knot subscribed to the same event id with a
non-matching producer token — typically a rig renamed after the
subscription was written).

**Self-exclusion.** A system event is *never* dispatched back to the
knot that produced it. If a knot subscribes to its own `KnotFailed` /
`KnotCompleted`, its own terminal outcome will not re-trigger it — the
only sane "self" consumer of one's own terminal failure would be an
infinite loop. (Agent-emitted events are unaffected: a knot may
deliberately subscribe to its own agent events.)

**Example — react to any knot that fails (wildcard consumer):**

```markdown
---
name: failure-monitor
agent-profile-ref: fast
strand-dir: "event:*:KnotFailed"
event-description: >
  Triggered whenever any knot in the rig fails. React to the failure
  and record it. Must be idempotent.
---

Investigate and record a knot failure.
```

`EventsDispatched` is **not** dispatchable — it records the act of
queueing deliveries, and dispatching it to subscribers would require
recording its own dispatch. Subscribers who need "a dispatch happened"
can watch the service log instead.

### Example Project Layout

```
project_root/              ← strand-dir resolves from here
├── project/prds/          ← strand-dir: "project/prds"
├── rig/                   ← rig source (its own git repo, user-committed)
│   ├── profiles/          ← shared agent profiles
│   │   ├── fast.md
│   │   └── coder.md
│   ├── prd-review-loom/   ← loom with normal knot
│   │   └── prd-goals-review.md  ← strand-dir: "project/prds"
│   └── planning-loom/     ← loom with event consumer knot
│       └── refactor-planner.md  ← strand-dir: "event:quality-reviewer:ReviewCompleted"
└── tie-offs/rig/          ← runtime tree (committed with project git)
    ├── state.json
    ├── tie-offs.log       ← unified tie-off log (every knot's sections)
    └── events/            ← transient queue (filesystem + Event-kind entries)
```

---

## Agent Profile File Format

Profiles are `.md` files with YAML frontmatter stored in
`rig/profiles/{name}.md`.

### Example Profile File

```markdown
---
name: fast
provider: openai
model: gpt-4o
tools:
  - read
  - grep
  - find
  - ls
---

You are a fast reviewer. Keep responses concise and direct.
```

To make a profile think harder (or less) than its alias default, set a
profile-level `thinking-level` — it overrides the `rig/models.yml`
alias default:

```markdown
---
name: analyst
model-ref: frontier        # alias default: high
thinking-level: xhigh      # profile override wins
tools:
  - read
---

You are a deep analyst. Reason thoroughly before answering.
```

### Profile Frontmatter Fields

| Field | Required | Description |
|-------|----------|-------------|
| `name` | **Yes** | Profile identifier (becomes the filename stem) |
| `model-ref` | **Yes, unless `provider` + `model`** | Alias resolved against `rig/models.yml` at processing time. Takes **highest priority** over direct values. |
| `provider` | **Yes, unless `model-ref`** | LLM provider (e.g. `openai`, `anthropic`). Ignored (with a parse warning) when `model-ref` is also set. |
| `model` | **Yes, unless `model-ref`** | Model identifier (e.g. `gpt-4o`, `claude-sonnet-4-20250514`). Ignored (with a parse warning) when `model-ref` is also set. |
| `thinking-level` | No | Reasoning effort: `off` \| `minimal` \| `low` \| `medium` \| `high` \| `xhigh`. A profile-level **override** that takes precedence over the alias's `thinking-level` default in `rig/models.yml`. For a direct-spec profile only this value applies (the registry is not consulted). When set it is emitted as `--thinking <level>` on the pi invocation; **omitting** it lets pi's own settings default apply (omission is **not** the same as `off`). Any other value is a parse error. |
| `tools` | No | List of pi tool names (e.g. `read`, `write`, `edit`, `bash`). Defaults to empty. Pi's built-in tools: `read`, `bash`, `edit`, `write`, `grep`, `find`, `ls`. |
| `timeout` | No | Session timeout in seconds. If omitted, the runner's default of 300 seconds (5 minutes) is used. When a session exceeds its timeout, a `TimeoutExceeded` operational event is recorded on the service log and the tie-off file is preserved unchanged. |
| `skills` | No | Explicit skill links for **every knot served by this profile** (Knot 0.67.0+). A list of skill file/directory references, resolved relative to the **effective rig directory** — see **Explicit Skill Assignment**. Absent → nothing added at this surface. |

A profile with **neither** `model-ref` **nor** `provider` + `model`
fails to parse (`MissingModelSpec`).

### Model Registry (`rig/models.yml`)

The rig-level model registry maps **aliases** to `{provider, model}`
pairs, with an optional per-alias `thinking-level` default:

```yaml
models:
  fast:
    provider: openai
    model: gpt-4o
    thinking-level: low
  frontier:
    provider: anthropic
    model: claude-sonnet-4-20250514
    thinking-level: high
    ctx-wrap-up-limit: 80000   # optional; tokens; absent or 0 = off
```

- Top-level `models` map; both `provider` and `model` are required,
  non-empty per alias. `thinking-level` is optional — when set it is the
  default reasoning effort for every profile resolving the alias, and a
  profile's own `thinking-level` overrides it. Allowed values:
  `off | minimal | low | medium | high | xhigh` (any other value is a
  parse error). Omitting it lets pi's own settings default apply.
- `ctx-wrap-up-limit` (Knot 0.42.0+) is an optional per-alias token
  count. It is meaningful **only** on `pi-rpc` runs (`agent-adapter:
  pi-rpc`): when the session's sampled context tokens cross the limit,
  the runner sends a one-shot wrap-up `steer` (recorded as a
  `ContextWrapUpSteered` event). `0` or absent disables it. Set it
  below the model's effective compaction point (a few thousand tokens
  under the reserve-aware limit) so the steer lands before pi would
  auto-compact. Under a non-rpc adapter it is ignored (the runner logs
  a one-shot warning). The registry is alias-scoped, not adapter-scoped,
  so the key is harmless on a `pi-json` rig.
- Alias names: any non-empty string (no slug enforcement). Two aliases
  may target the same model (A/B swapping is a feature).
- File missing, empty, or comments-only → empty registry. Malformed
  YAML (or an invalid entry, including an invalid `thinking-level`) →
  warning; treated as an empty registry — never blocks processing.
- The registry is read **fresh at resolution time** (per strand
  processing, per state write) — never cached. `run_startup`
  auto-creates a commented template when the file is missing and never
  overwrites it.

Profile precedence:

| `model-ref` | `provider` + `model` | Behaviour |
|---|---|---|
| set | absent | Resolved via registry at processing time |
| set | set | **Alias wins** — direct values ignored, parse warning |
| absent | set | Legacy direct spec — unchanged |
| absent | absent | Parse error (no model defined) |

An unknown alias fails the knot run with `ModelRefNotFound` (error in
the service log and in state `last_error`, message pointing at
`rig/models.yml`).

**Swap a model behind an alias** (no profile edits, no restart):

1. Edit `rig/models.yml` — change the `provider`/`model` under the
   alias:
   ```yaml
   models:
     fast:
       provider: anthropic
       model: claude-sonnet-4-20250514
   ```
2. The **next strand** processed by any knot using a profile with
   `model-ref: fast` uses the new model. Verify in
   `tie-offs/<rig>/state.json` (profile entries show the resolved
   `provider`/`model`) or in the next tie-off.

### Profile Markdown Body

The text after the closing `---` is the agent's system prompt
(persona instructions). This is the primary content of the profile.

The body must not be empty or contain only whitespace — the parser
will reject such files.

### How Profiles Are Used at Processing Time

When a strand event triggers a knot:

1. The knot's `agent-profile-ref` is used to load the profile from
   `rig/profiles/{name}.md` (read fresh from disk each time).
2. The profile provides: `tools`, the model — either its
   `model-ref` alias resolved against a **fresh read** of
   `rig/models.yml`, or its direct `provider` + `model` (alias wins
   when both are present) — and the effective `thinking-level` (the
   profile's own value, else the alias default; direct-spec profiles use
   their own value only).
3. The prompt is split by delivery destination (Knot 0.66.0+):
   - **System prompt** (`--append-system-prompt`) — the standing
     instruction blocks (`# Tie-Off`, and `# Subscriber Events` when
     the knot has subscriber events) composed **first**, then the
     profile's markdown body (persona) **last** — the persona speaks
     under the standing contract. This survives compaction.
   - **User message** (stdin) — the knot's markdown body (task
     instructions) plus the trigger line and any runtime data (delivery
     render, pending events).
   ```
   system prompt:  {tie-off block}
                   {subscriber-events block}
                   {profile body (persona)}

   user message:   {knot body (task)}
                   {trigger line}
   ```
4. The system prompt is delivered via `--append-system-prompt`. Since
   Knot 0.69.0 the frozen per-session artifact file is **opt-in** —
   only written when the rig config sets
   `system-prompt-artifact-dir`; without the key the adapters
   inline-compose the identical prompt. Neither path uses the
   replacing `--system-prompt` flag (the `knot-update` skill's 0.69.0
   entry has the migration note).

Edits to a profile file are picked up on the next **new** session —
no restart needed (a session already running keeps the prompt it was
frozen with; see the `knot-template` skill's frozen-artifact note).

---

## State File Schema

`tie-offs/<rig>/state.json` is the source of truth for current rig state. It is
written atomically **when the state actually changes** (the writer ticks every
5 seconds, but identical snapshots are never rewritten).

```json
{
  "rig_path": "/absolute/path/to/rig",
  "looms": [
    {
      "id": "prd-review-loom",
      "knots": [
        {
          "id": "goals-review",
          "status": "idle",
          "last_strand_path": null,
          "last_tie_off_path": null,
          "last_error": null,
          "last_event_at": null
        }
      ]
    }
  ],
  "profiles": [
    {
      "name": "fast",
      "model-ref": "fast",
      "provider": "openai",
      "model": "gpt-4o",
      "thinking-level": "low",
      "timeout": 600
    },
    {
      "name": "reviewer",
      "model-ref": null,
      "provider": "anthropic",
      "model": "claude-sonnet-4-20250514",
      "timeout": null
    }
  ],
  "updated_at": "2026-06-18T12:00:00Z"
}
```

### Knot Status Values

| Status | Meaning |
|--------|---------|
| `idle` | Knot registered but not yet processing |
| `processing` | Currently processing a strand |
| `completed` | Processing finished successfully |
| `failed` | Processing failed with an error |

> **Note:** The state file includes `name`, `model-ref`, `provider`,
> `model`, `thinking-level`, and `timeout` for profiles but not `tools`
> or the system prompt (body). `provider`/`model` are the **resolved**
> values — for
> `model-ref` profiles they come from `rig/models.yml` and are `null`
> when the alias is unresolvable; for direct-spec profiles `model-ref`
> is `null`. To check those fields, read the profile file directly from
> `rig/profiles/{name}.md`.

---

## Error Handling

| Scenario | Action |
|----------|--------|
| Loom `{id}` not in `tie-offs/<rig>/state.json` | Directory may not end in `-loom`, or file watcher hasn't picked it up yet. Wait up to 5 seconds and re-check. |
| Profile `{name}` not in `tie-offs/<rig>/state.json` | Profile file not found or has invalid frontmatter. Check `rig/profiles/{name}.md`. |
| Profile not found at processing time | Knot will fail with `ProfileNotFound` error. Check the service log (`grep 'knot=<knot>' tie-offs/<rig>/knot-service.log`). |
| `model-ref` not in `rig/models.yml` | Knot will fail with `ModelRefNotFound` (`model-ref 'X' not found in rig/models.yml`). Add the alias to `rig/models.yml` or fix the profile. The error appears in the service log and in state `last_error`. |
| Profile shows `null` provider/model in state | The profile's alias is unresolvable — `rig/models.yml` is missing, empty, or malformed, or the alias is undefined. Check `rig/models.yml`. |
| Knot file parse errors | Knot is skipped. Check `tie-offs/<rig>/knot-service.log` for `KnotParseWarning` events. |
| `tie-offs/<rig>/state.json` does not exist | Knot is not running. Suggest `knot-init` skill. |

---

## Quick Reference

```bash
# Create a profile with a direct provider/model spec
mkdir -p rig/profiles
cat > rig/profiles/fast.md << 'EOF'
---
name: fast
provider: openai
model: gpt-4o
---

You are a fast reviewer.
EOF

# Create a profile that references a model alias
cat > rig/profiles/frontier.md << 'EOF'
---
name: frontier
model-ref: frontier
---

You are a frontier-model reviewer.
EOF

# Define the alias in the rig-level registry (auto-created by startup)
cat >> rig/models.yml << 'EOF'
models:
  frontier:
    provider: anthropic
    model: claude-sonnet-4-20250514
EOF

# Swap the model behind an alias (live — next strand picks it up)
# Edit rig/models.yml: change provider/model under the alias. No profile
# edits, no restart.

# Create a loom with a normal knot (filesystem strand-dir)
mkdir -p rig/prd-review-loom
cat > rig/prd-review-loom/goals-review.md << 'EOF'
---
name: goals-review
agent-profile-ref: fast
strand-dir: "project/prds"
---

Review the goals section.
EOF

# Create an event consumer knot — knot-level (event: URI strand-dir)
cat > rig/planning-loom/refactor-planner.md << 'EOF'
---
name: refactor-planner
agent-profile-ref: coder
strand-dir: "event:quality-reviewer:ReviewCompleted"
event-description: >
  Emitted when a quality review is complete and findings
  are ready for planning.
---

Create a refactor plan when a quality review is complete.
EOF

# Create an event consumer knot — loom-level (subscribe to entire loom)
cat > rig/planning-loom/change-tracker.md << 'EOF'
---
name: change-tracker
agent-profile-ref: fast
strand-dir: "event:prd-review-loom:ReviewCompleted"
event-description: >
  Emitted when any knot in prd-review-loom completes a review.
---

Track all review completions from the PRD review loom.
EOF

# Verify Knot has discovered the changes
# Wait up to 5 seconds, then:
cat tie-offs/rig/state.json | python3 -m json.tool

# Delete a knot (remove its file)
rm rig/prd-review-loom/goals-review.md

# Delete a profile (remove its file)
rm rig/profiles/fast.md

# Delete a loom (remove the directory)
rm -rf rig/prd-review-loom
```

---

## Cross-Reference

**Before using this skill:** Read the `knot-abstractions` skill for the
layered architecture overview. Understanding the rig/profile/skill/application
boundary helps ensure you design knots with proper separation of concerns.

Related skills:

1. **knot-abstractions skill** — foundational architecture overview
2. **knot-init skill** — initialise the rig (prerequisite for this skill)
3. **knot-inspect skill** — inspect loom activity and knot processing state
4. **knot-design skill** — design principles for idempotent, loop-safe knots

This skill (`knot-create`) manages the full loom, knot, and profile
lifecycle through direct file operations. Use knot-inspect for
monitoring and debugging.

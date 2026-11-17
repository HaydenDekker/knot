# Plan: Skill-First User Documentation

## Problem

`docs/` was built (plan [`user-documentation.md`](user-documentation.md), 2026-06-18)
by extracting skill content and reformatting it for human readers. That
extraction-by-copy has two failure modes, both now visible:

- **Drift** — `docs/getting-started.md`'s skill-deploy loop lists 10
  sub-skills; the canonical loop in `AGENTS.md` lists 14 (`knot-lint`,
  `knot-visualise`, `knot-template`, `knot-software-factory` missing).
  `getting-started.md` still carries the old manual `knot`-with-stderr
  startup instructions that `knot-start` superseded. `configuration/`
  and `design-guide.md` describe formats that only partially match the
  current skills.
- **Wrong reader model** — the docs speak to a human who reads
  procedure and types commands. The actual user interface is the
  agent: a user *asks their agent* to do things, and the skills are
  what the agent does. The docs duplicate what the skills already say
  instead of telling the user what to ask.

## Target

Skill-first documentation. **The user interface is the agent.**

- Every doc step is a *journey step*, not a procedure: **ask your
  agent to …** + one skill + what the user watches + what the agent
  reports.
- Docs contain **zero skill procedure**: no frontmatter field tables,
  no error tables, no deploy bash loops. If a doc step needs a
  procedure, the procedure goes in the skill.
- The repo is **self-documenting at agent level**: `AGENTS.md` is the
  single canonical source for build, install, and skill
  deployment/verification. Users never need a "how to install" doc —
  they point their agent at the repo.
- Narrative-only docs (concepts, release notes) stay; overlapping
  reference docs are retired to a pointer page.

## Implementation Status: ✅ Complete (2026-11-15)

- **Phase 1** — `docs/getting-started.md` rewritten as the six-step
  agent journey (set up from the repo → `knot-init` → `knot-create`
  → `knot-start` → `knot-dispatch` → `knot-visualise`); deploy loop,
  manual-start block, and skill table removed.
- **Phase 2** — `docs/motivation.md` written from the draft below
  (+ "Who it's for"); linked from the README ("Why Knot",
  Documentation list, and the Quick Start reframed as the six asks)
  and from `getting-started.md`.
- **Phase 3** — `docs/configuration/{knots,profiles,rig-structure}.md`
  deleted, replaced by the `docs/configuration.md` pointer page;
  `docs/design-guide.md` reduced to a pointer stub (retaining the
  plan-098 calibration record `knot-design` references);
  `docs/workflows/*.md` rewritten as agent journeys;
  `docs/troubleshooting.md` reworked to symptom prose + skill routing
  (no procedure blocks, no error taxonomy table); inbound links in
  `concepts.md` / `release-notes.md` retargeted.
- **Phase 4** — `knot-lint` gained the K6 docs-drift family (K6A
  deploy-loop copy FAIL, K6B field-table WARN, K6C stale-skill-list
  WARN) with `--docs`/`--no-docs`/`--skills-dir`, the `good-docs` /
  `bad-docs` fixtures, and golden set in `--selftest`; the live docs
  tree lints clean. The rule is recorded in `AGENTS.md` ("Docs are
  the journey; skills are the procedure");
  `project-user-documentation` carries a supersession notice (do not
  re-extract in Knot). Updated `knot-lint` deployed to
  `~/.agents/skills-library/` (diff-verified OK).

## Guiding principles

1. **Docs are the journey; skills are the procedure.** A doc names a
   skill and says what to watch; it never restates what the skill
   does mechanically.
2. **`AGENTS.md` owns install/deploy.** The 14-sub-skill + master +
   `knot-template` companion-file deploy loop and its diff
   verification live only in `AGENTS.md`. Any copy elsewhere is a
   drift bug.
3. **One skill per doc step.** A step that needs two skills is two
   steps.

## Draft motivations content (seed for `docs/motivation.md`, Phase 2)

> Running AI locally is the right trade on security and cost: your
> code and prompts never leave the machine, and there is no per-token
> bill. The catch is hardware — home machines are far from the GPU
> clusters behind the frontier services, so inference is slow, and on
> a large project an interactive chat loop spends your waiting time
> inside single turns, for a session that ends when you close the
> laptop and leaves nothing you can review, resume, or build on. But
> slower inference is not a reason to go back to the cloud — it just
> means the same outcomes take longer wall-clock, and longer runs
> don't fit "developer supervises one prompt at a time". So run it
> overnight. Knot makes that the normal mode: it orchestrates your
> agent CLI into durable, file-triggered workflows that run
> long-horizon — decomposed into small goal-seeking knots, grounded
> in your project's specifications and git history, working unattended
> for hours while you sleep, and leaving an append-only record of
> every turn to review over coffee. Knot's aim is to be the
> number-one orchestrator for local-AI-based projects: the layer that
> turns slow, private, cheap local inference into steady overnight
> productivity.
>
> The design follows from that goal with one test applied to every
> decision: keep things as simple as possible for local AI
> inference. Hence **file-first** — the rig, the workflow
> definitions, the triggers, the event queue, the state, and the
> output logs are all plain files living next to the project (ADR-006
> removed even the HTTP control surface). Files keep the workflow
> *close to the project* — versioned with it, diffable in review,
> readable by any agent without an API — and they make the workflow
> *as reusable as possible*: looms, knots, and profiles are plain
> markdown you copy between projects and share with others; the rig
> itself is your eval (copy it, swap a profile, rerun, compare);
> nothing runs only in one machine's memory. There is no database,
> no daemon protocol, no framework to learn — the simplest interface
> a local agent can read, write, and reason about is the file system,
> so the file system is the entire interface.

## Phases

### Phase 0: Gap audit (done in planning discussion, 2026-11-02)

| Getting-started step | Backing skill | Audit result |
|---|---|---|
| 1. Clone & set up from the repo | *(none — by design)* | ✅ Narrative only: agent clones, reads the repo's `AGENTS.md`, installs. No install skill needed. Kill the duplicated deploy loop in `docs/getting-started.md`. |
| 2. Initialise the project | `knot-init` | ✅ Skill exists; doc delegates. |
| 3. Create a workflow | `knot-create` | ✅ Skill exists; doc delegates. |
| 4. Start Knot | `knot-start` | ✅ Skill exists; doc still carries superseded manual-start instructions — delete. |
| 5. Trigger work | `knot-dispatch` | ✅ Skill exists; not currently a doc step — add. |
| 6. View the rig | `knot-visualise` | ✅ Skill exists; not currently a doc step — add. |

Conclusion: the only doc steps missing are 5 and 6; the only missing
*capability* is none — everything is a doc-side rewrite. No new skill
required.

### Phase 1: Rewrite `docs/getting-started.md` as the six-step journey

- Structure: one section per step. Each section is at most:
  1. the ask (one or two sentences, phrased so a user can paste it
     verbatim to their agent),
  2. the skill the agent will use (named, linked),
  3. what the user watches (files appearing, `tie-offs/<rig>/state.json`,
     service-log lines, the HTML graph) and what the agent reports back.
- Step 1 (setup): "Point your agent at the Knot repository and ask it
  to build and install Knot and install the Knot skills. It will read
  the repository's `AGENTS.md`, which carries the full
  install/deploy procedure." No bash.
- Step 3 keeps "Hello Knot" (or a slimmer successor) as the example
  workflow created via `knot-create`.
- Steps 5–6 are new: dispatch a strand and watch it process
  (`knot-dispatch`); render the topology and open the HTML file
  (`knot-visualise`).
- Remove: the 10-skill deploy loop + verification loop, the manual
  `knot`-with-stderr startup block, the skills-reference table at the
  end (or replace with one-line pointers, since the master router is
  the real index).
- State the floor: Knot version and "skills are versioned per their
  frontmatter; ask your agent to check compatibility" (via
  `knot-update`).

### Phase 2: Write `docs/motivation.md`

- New doc: `docs/motivation.md`, seeded from the draft above (two
  paragraphs: the top-level motivation — local AI inference is slow,
  so knot makes it usable via long-horizon unattended orchestration,
  aiming to be the number-one orchestrator for local-AI projects;
  and the design motivations — simplest-possible for local inference,
  file-first keeping the workflow close to the project and maximally
  reusable).
- Add a third, short section: **who it's for** — one paragraph
  naming the reader (a developer who already runs an agent CLI such
  as `pi` and wants durable, reviewable, composable workflows over
  ad-hoc prompting) and pointing at `getting-started.md` and
  `concepts.md`.
- Link it from the README ("Why Knot" section) and from
  `getting-started.md`'s opening. This is the narrative doc the
  skill-first transform is missing — the skills say *how*, the
  motivations doc says *why*.
- Acceptance: a reader who has never seen Knot reads only
  `motivation.md` and can state, in their own words, why local
  inference needs orchestration and why the workflow lives as files
  next to the project.

### Phase 3: Retire the overlapping reference docs

| Doc | Action |
|---|---|
| `docs/configuration/rig-structure.md`, `knots.md`, `profiles.md` | Collapse into one `docs/configuration.md`: a page of links — file formats and CRUD live in `knot-create`; rig anatomy lives in `concepts.md`. Keep only genuinely narrative content (e.g. how discovery works, in a paragraph). |
| `docs/design-guide.md` | Retire to a pointer: "designing looms and knots is the `knot-design` skill." Keep a one-paragraph summary if it adds anything the skill doesn't. |
| `docs/workflows/review-workflow.md`, `file-generation-workflow.md` | Rewrite as "ask your agent to…" journeys in the Phase-1 voice (agent does the work; user watches). |
| `docs/troubleshooting.md` | Keep, but delete anything that restates a skill's error-handling table; keep only what skills don't cover (observing the rig, reading the service log — `knot-inspect` / `knot-manage` pointers). |
| `docs/concepts.md` | Keep (narrative; no skill source). |
| `docs/release-notes.md` | Keep (plan-derived; feeds `knot-update`). |

Acceptance: after Phase 3, no file under `docs/` contains a frontmatter
field table, an error-handling table, or a multi-line bash block that
reproduces a skill procedure.

### Phase 4: Drift guard (advisory)

The original plan shipped a `project-user-documentation` skill
(extract skills → docs per release). That methodology is superseded by
this plan's model; update or retire it so future agents don't
re-extract.

Concretely:

- Extend `knot-lint` (skill `knot-lint`, script `scripts/knot-lint.py`)
  with a check family **K6 (docs-drift)** that flags, in `docs/`:
  - bash loops iterating over `knot-*` skill names (deploy-loop
    copies),
  - frontmatter field tables for knots/profiles,
  - skill lists (prose or tables) that don't match the skill set
    present in `.agents/skills/`.
- Add the "no skill procedure in docs" rule to
  `knot-design` (or the docs guidance) so future doc edits follow the
  boundary.
- `AGENTS.md`: add a one-line note in its docs/skills area that
  `docs/` is the agent-facing journey and skills are the procedure
  source of truth (keep the deploy loop in `AGENTS.md` as the single
  canonical copy — that part is unchanged and is exactly what makes
  Phase 0's "no install skill" decision hold).

## Out of scope

- No new skills in this plan (Phase 0 found no capability gaps).
- No skill rewrites — this plan touches `docs/`, `AGENTS.md` (additive
  note), the lint script, and the retired `project-user-documentation`
  skill only. No skill content is rewritten (linking the motivations
  doc from the README is allowed).
- No rig execution in this repository (per `AGENTS.md`: verify with
  `cargo test` / `cargo clippy` and the mock-CLI harness; no live rig
  runs here).

## Verification

- Phase 1–3: a fresh-reader walk — paste each "ask" sentence into an
  agent session against a clean checkout; each must resolve to exactly
  one skill and be completable without consulting anything else in
  `docs/`. The `motivation.md` acceptance test (stated above) runs in
  the same walk.
- Phase 4: `python3 scripts/knot-lint.py --selftest` passes with the
  K6 fixtures (one good docs tree, one docs tree containing a
  deploy-loop copy); `cargo test` / `cargo clippy` clean for the
  script's Rust-side changes if any.

## Backwards compatibility

Old doc paths are retired, not renamed in place; README links and any
skill references to `docs/*` paths are updated in the same commit as
each retirement (grep for `docs/` across `.agents/skills/` and the
README before deleting).

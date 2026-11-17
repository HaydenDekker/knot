# Knot — Agent Developer Notes

## What is Knot?

Knot is a **Rust** application that runs as a **local service** on a developer's machine. It orchestrates AI agent workflows, manages file-based configurations, and offers a **file-based control and observability interface** for interaction and monitoring.

## Architecture

- **Local-first** — Designed to run on a single developer workstation, not as a distributed cloud service.
- **File system access** — Knot reads and writes project files directly to manage agent profiles, prompt templates, and workflow state.
- **File interface** — Control and observation are files: strands in a
  knot's `strand-dir` trigger work, and `tie-offs/<rig>/` holds the
  event queue, the unified tie-off log (`tie-offs.log`), the service
  log, and `state.json`. There is no network
  listener in the 0.3x service.

## Building

```bash
cargo build
```

## Running

```bash
cargo run -- start
```

> Since Knot 0.68.0 a bare `cargo run` (bare `knot`) only prints help —
> the service is always explicit (`start`, or an existing rig name),
> and creation is `knot init`.

> Agents should start the service through the `knot-start` skill instead
> of a foreground `cargo run -- start`: it backgrounds the process and **appends**
> its output to `tie-offs/<rig>/knot-service.log`, the durable service
> log (single-line `[KNOT][EVENT]` / `[KNOT][STATE]` records; since
> Knot 0.41.0 there are no per-run log files, and nothing is cleared
> at startup).

> **Do not test-run Knot in this repository.** Agents must not start
> the service or trigger live rig runs (strand dispatch, knot
> executions, empirical checks) here — live rig runs are performed
> elsewhere. Verify changes with `cargo test` / `cargo clippy` and the
> mock-CLI test harness instead.

A foreground `cargo run -- start` opens no network port — the
filesystem is the control and observability interface.

## Installing

After `project-plan-completion` bumps the binary version, reinstall the updated binary:

```bash
cargo install --path .
```

### Skill Installation

Knot skills are developed at the project level (`.agents/skills/` —
tracked here, the home of the Knot skills) and deployed with the
deploy script:

```bash
scripts/deploy-skills.sh             # deploy the working tree
scripts/deploy-skills.sh --status    # dry run — what would change
scripts/deploy-skills.sh --committed # deploy git HEAD instead
```

The script is the **deploy act**: it globs the `knot*` skills (no
hand-maintained name list), copies whole directories (companion files
and glossaries travel with them), and prunes knot-namespace skills the
repo no longer ships. Verification is a clean `--status` after
deploying — no document restates the loop.

The host (`~/.agents/`) is a **deployment target, not a repo** —
direct edits there are dead ends. Layout: the `knot` master router
lands at `~/.agents/skills/` (the only Knot skill pi auto-discovers
into the system prompt); every other sub-skill lands at
`~/.agents/skills-library/<name>/` (not auto-discovered; read on demand
via the router's routing table or explicitly with `pi --skill <path>`).

The `knot-init` skill performs the same deploy automatically (step 4a)
when initialising a rig.

## Agent Skills

This project maintains agent skills in `.agents/skills/`. Pi discovers these as project-local skills, which override any same-named global skills in `~/.agents/skills/`.

> **Docs are the journey; skills are the procedure.** The `docs/`
> tree is the agent-facing user journey (plan
> `project/plans/user-documentation-skill-first.md`): each doc step
> names the ask and the skill — it never restates skill procedure. No
> skill deploy loops, frontmatter field tables, or error-handling
> tables in `docs/` — the deploy act is `scripts/deploy-skills.sh`
> (see Skill Installation above; no document restates it), and the
> knot/profile format reference lives in `knot-create`. The
> `knot-lint` K6 docs-drift check family flags copies.

### Knot Skills

- **knot** — Master router for all Knot work; routes to the sub-skills
  below (the only Knot skill auto-discovered in other projects)
- **knot-abstractions** — Understand the layered architecture (rig, profiles, skills, application)
- **knot-analyst** — Analyse rig productivity and project progress at runtime
- **knot-design** — Design looms and knots (idempotency, naming, loops, responsibility)
- **knot-dispatch** — Trigger knots into action (strand files, manual event deliveries via direct queue writes, `knot step`)
- **knot-init** — Initialise a Knot rig in a directory
- **knot-inspect** — Inspect rig state (looms, knots, profiles, activity)
- **knot-manage** — Review rig work via git and tie-offs, assess interaction quality
- **knot-template** — Customise the two instruction documents Knot
  injects into agent prompts (the tie-off instruction — every knot,
  unconditional — and the event-content guide — only when the knot has
  subscriber events; the hard-coded cores are the universal contract
  sentence and the event acknowledgement/format/rules): ships the two
  default documents (the source of the binary's embedded default
  sections) + the two hard-coded core references, and the procedure to
  add a per-project override (`rig/knot-template/` + the
  `tie-off-instruction-file` / `event-content-instruction-file` links
  in `rig/.workspace-agent-config.yaml`)
- **knot-visualise** — Render the whole-rig producer→consumer topology (knots + event/strand edges) as a self-contained D3 HTML file at a user-specified `--out` path
- **knot-start** — Start/stop/restart the service; append and read `tie-offs/<rig>/knot-service.log`
- **knot-create** — Create, modify, delete looms, knots, and agent profiles
- **knot-software-factory** — Design and build a software-factory rig: the generic process (GProc) layer, the GProc/GP/GA/SA layer model, and the interface documents (`project/arch.md`, `project/sa.md`)

### Workflow

Skills are developed and tested at the project level
(`.agents/skills/`) before being deployed for use by other projects.
Publishing is always `scripts/deploy-skills.sh` (see Skill
Installation above) — never a hand-written copy loop.

## Knot Glossary

Knot domain terms are defined in the Knot glossary at
[.agents/skills/knot-init/knot-glossary.md](.agents/skills/knot-init/knot-glossary.md).

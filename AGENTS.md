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
cargo run
```

> Agents should start the service through the `knot-start` skill instead
> of a foreground `cargo run`: it backgrounds the process and **appends**
> its output to `tie-offs/<rig>/knot-service.log`, the durable service
> log (single-line `[KNOT][EVENT]` / `[KNOT][STATE]` records; since
> Knot 0.41.0 there are no per-run log files, and nothing is cleared
> at startup).

> **Do not test-run Knot in this repository.** Agents must not start
> the service or trigger live rig runs (strand dispatch, knot
> executions, empirical checks) here — live rig runs are performed
> elsewhere. Verify changes with `cargo test` / `cargo clippy` and the
> mock-CLI test harness instead.

A foreground `cargo run` opens no network port — the filesystem is the
control and observability interface.

## Installing

After `project-plan-completion` bumps the binary version, reinstall the updated binary:

```bash
cargo install --path .
```

### Skill Installation

Knot skills are developed at the project level (`.agents/skills/`) and
deployed to the personal skills repository (`~/.agents/`) for use by
other projects. The production layout has two locations:

- `~/.agents/skills/` — **master (router) skills only**. These are the
  only skills pi auto-discovers into the system prompt.
- `~/.agents/skills-library/` — **sub-skills**. Not auto-discovered;
  read on demand via the master's routing table or explicitly with
  `pi --skill <path>`.

After updating a skill at project level, deploy it:

```bash
# Sub-skills -> production library
for skill in knot-init knot-start knot-create knot-dispatch knot-inspect
              knot-manage knot-visualise knot-design knot-analyst knot-update
              knot-abstractions knot-software-factory knot-template; do
  mkdir -p ~/.agents/skills-library/$skill
  cp -r .agents/skills/$skill/. ~/.agents/skills-library/$skill/
done
# (knot-template's whole-dir copy carries its four companion files —
#  knot-tie-off-contract.md / knot-event-contract.md (the hard-coded
#  core references, source of the binary's compiled-in cores) +
#  knot-tie-off-content.md / knot-event-content.md (the two default
#  overridable documents))
# Copy non-SKILL.md files (e.g. glossary)
if [ -f .agents/skills/knot-init/knot-glossary.md ]; then
  cp .agents/skills/knot-init/knot-glossary.md \
     ~/.agents/skills-library/knot-init/knot-glossary.md
fi
# Master router -> auto-discovered skills dir
mkdir -p ~/.agents/skills/knot
cp -r .agents/skills/knot/. ~/.agents/skills/knot/
```

**Always verify after copying** — `cp` can silently fail:

```bash
for skill in knot-init knot-start knot-create knot-dispatch knot-inspect
              knot-manage knot-visualise knot-design knot-analyst knot-update
              knot-abstractions knot-software-factory knot-template; do
  diff .agents/skills/$skill/SKILL.md \
       ~/.agents/skills-library/$skill/SKILL.md > /dev/null 2>&1 && \
    echo "$skill: OK" || echo "$skill: FAILED"
done
# knot-template's companion files (the source of the binary's
# hard-coded instruction defaults — verify them all)
for f in knot-tie-off-contract.md knot-event-contract.md \
         knot-tie-off-content.md knot-event-content.md; do
  diff .agents/skills/knot-template/$f ~/.agents/skills-library/knot-template/$f \
    > /dev/null 2>&1 && echo "knot-template/$f: OK" || echo "knot-template/$f: FAILED"
done
diff .agents/skills/knot/SKILL.md \
     ~/.agents/skills/knot/SKILL.md > /dev/null 2>&1 && \
  echo "knot: OK" || echo "knot: FAILED"
```

The project-level master (`.agents/skills/knot/`) is maintained as a
byte-identical copy of the production master, so deploying is a plain
copy plus diff verification.

The `knot-init` skill also performs this installation automatically
(step 4a) when initialising a rig.

## Agent Skills

This project maintains agent skills in `.agents/skills/`. Pi discovers these as project-local skills, which override any same-named global skills in `~/.agents/skills/`.

> **Docs are the journey; skills are the procedure.** The `docs/`
> tree is the agent-facing user journey (plan
> `project/plans/user-documentation-skill-first.md`): each doc step
> names the ask and the skill — it never restates skill procedure. No
> skill deploy loops, frontmatter field tables, or error-handling
> tables in `docs/` — the skill-deployment section above is the
> single canonical copy of the deploy/verify loop, and the knot/
> profile format reference lives in `knot-create`. The `knot-lint`
> K6 docs-drift check family flags copies.

### Production skill locations (`~/.agents/`)

Deployed skills live in the personal skills repository at `~/.agents/`:

- `~/.agents/skills/<name>/` — master (router) skills; the **only**
  skills auto-discovered by pi into the system prompt.
- `~/.agents/skills-library/<name>/` — sub-skills; **not**
  auto-discovered. They are read on demand via the master's routing
  table or explicitly with `pi --skill <path>`.

To deploy a change, copy the project-level skill into its matching
production location (see Skill Installation above).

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

Skills are developed and tested at the project level (`.agents/skills/`) before being deployed to their production locations in `~/.agents/` for use by other projects. To publish a sub-skill:

```bash
mkdir -p ~/.agents/skills-library/<skill-name>
cp -r .agents/skills/<skill-name>/. ~/.agents/skills-library/<skill-name>/
```

To publish the master router:

```bash
mkdir -p ~/.agents/skills/knot
cp -r .agents/skills/knot/. ~/.agents/skills/knot/
```

## Knot Glossary

Knot domain terms are defined in the Knot glossary at
[.agents/skills/knot-init/knot-glossary.md](.agents/skills/knot-init/knot-glossary.md).

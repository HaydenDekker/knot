# Knot

A file-first agent loop orchestration harness you use with your favorite agent and IDE.

Knot's a bit different. Set sail.

## Why Knot

Knot runs in the background and works with your existing agents as an orchestration layer over the top. The full story — why slow local inference needs orchestration, and why the workflow lives as files next to your project — is in [Motivation](https://knot.hdekker.com/motivation).

Out of the box you get:

- **Version-controlled workflows** — everything is plain text, reviewed through normal git diffs. An agents turn is automatically committed.
- **Goal-seeking agents** — knots read state, compare against a goal, and apply only what's needed (idempotent by design)
- **Composable pipelines** — looms group related tasks, knots wire agents to file-based triggers. You can share them with friends and re-use them accross multiple projects.
- **Token efficiency** — Sure...... it might help? We'll
- **Local Development King** - Knot enables smaller contexts by facilitating decompostion of workflows and the orchestration means you can let it run unatended for hours grounded by your specifications.
- **Long Horizon** - You decompose and tune your workflow iteratively in knot. As it comes together it takes off.
- **Natural Evals** - You rig is standalone, copy it, modify the profiles, rerun, assess and compare.
- **HITL Native** - Human In The Loop grounds you agents, they can't read your mind. Create your knots with HITL strands and they'll keep coming back to your truth as and when needed.

## Concepts

| Term | Description |
|------|-------------|
| **Rig** | Your project's Knot configuration — source-only, lives at `./rig/`, versioned in its own git repo |
| **Runtime tree** | The rig's runtime data (tie-offs, logs, event queue, state) at `tie-offs/<rig>/`, committed with the project |
| **Loom** | A namespace for a domain of responsibility (e.g. `planning-loom`) |
| **Knot** | A single processing task: agent + prompt + input directory |
| **Strand** | An input file that triggers a knot when changed |
| **Tie-off** | The append-only output log of a knot's work, under `tie-offs/<rig>/{loom-id}/` |
| **Profile** | Agent configuration (model, tools, system prompt) |

Read the full [Concepts guide](https://knot.hdekker.com/concepts) for the complete mental model and processing flow.

## Quick Start

The user interface is your agent. Tell it:

1. *"Clone the Knot repo and set it up: build the binary and install the Knot skills"* — the repo's own `AGENTS.md` carries the full procedure
2. *"init a knot rig"* — runs `knot-init` (sets up `rig/` and a default profile)
3. *"create a loom called `<name>-loom` with a knot that …"* — runs `knot-create`
4. *"start knot"* — runs `knot-start` (backgrounded, output appended to the service log)
5. *"trigger the knot"* — runs `knot-dispatch` (strand files start the work; results land in tie-offs and git)
6. *"visualise the rig"* — runs `knot-visualise` (self-contained HTML topology)

See the [Getting Started guide](https://knot.hdekker.com/getting-started) for the complete six-step walkthrough.

## Documentation

Full documentation is available at **[knot.hdekker.com](https://knot.hdekker.com)**. The docs are skill-first: the user interface is your agent, narrative lives in the docs, and every procedure lives in a Knot skill.

- [Motivation](https://knot.hdekker.com/motivation) — why local inference needs orchestration, and why the workflow lives as files
- [Getting Started](https://knot.hdekker.com/getting-started) — the six-step agent journey: set up, init, create, start, dispatch, visualise
- [Concepts](https://knot.hdekker.com/concepts) — looms, knots, strands, profiles, and the processing pipeline
- [Configuration](https://knot.hdekker.com/configuration) — where the file-format reference lives (the skills)
- [Workflows](https://knot.hdekker.com/workflows) — review and file-generation patterns as agent journeys
- [Troubleshooting](https://knot.hdekker.com/troubleshooting) — common issues and fixes
- [Release Notes](https://knot.hdekker.com/release-notes) — feature history and version notes

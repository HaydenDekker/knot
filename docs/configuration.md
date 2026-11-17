# Configuration

Knot's configuration is files: markdown with YAML frontmatter, written
by your agent, hot-reloaded by the service. This page used to hold the
full field-by-field reference — it no longer does, because **the
reference lives in the skills** and a second copy in the docs only
drifts.

## Where the reference lives

| You want to… | The source of truth is |
|---|---|
| Create or modify looms, knots, and profiles (all fields, formats, and examples) | **`knot-create`** — ask your agent to create or change one, and it consults the full format here |
| Design looms and knots well (idempotency, naming, responsibility, loops) | **`knot-design`** |
| Understand what the rig directory looks like and how discovery works | **[Concepts](concepts.md)** — the hierarchy and processing flow |
| Customise the instruction documents injected into agent prompts | **`knot-template`** |
| Migrate configuration after a Knot version bump | **`knot-update`** |

Just ask. *"Add a reviewer profile running my local model"*, *"make
the hello knot skip git commits"* — your agent reads the skill and
edits the files.

## The shape of it, in one paragraph

The rig lives at `rig/` and holds **reusable source only**: profiles in
`rig/profiles/`, looms in `rig/*-loom/` (each first-level `.md` file in
a loom is a knot definition), and the rig's service configuration in
`rig/.workspace-agent-config.yaml`. Everything Knot *produces* — the
service log, the live state, the event queue, tie-off output — lives in
the runtime tree at `tie-offs/<rig>/`, committed with your project.
Knot discovers all of it by convention: `-loom` directory names, `.md`
files, no registration step. Profiles and knot bodies are re-read fresh
at processing time, so an edit lands on the next strand without a
restart; a few service-level settings (`agent-adapter`,
`inactivity-timeout-seconds`) are read at startup and need a restart.

The knot file itself is **wiring, not procedure** — identity, profile
reference, watched directory, and at most a one-line intent. If you
find yourself writing steps into a knot file, the `knot-design` skill
will tell you (and `knot-lint` will flag it): the procedure belongs in
a skill the knot references.

# ISSUE-003 — Unknown first positional is silently treated as a rig name and boots a full service: `knot status` created a fresh `status/` rig (git init + config copy), registered its watch, and started the pipeline — no typo guard, no "no such rig" check, no startup line that would have told the caller this is what happened

**Status:** CLOSED — raised 2026-11-17, ruled and landed the same day. Plan [106-explicit-cli-command-grammar](../plans/106-explicit-cli-command-grammar/explicit-cli-command-grammar-plan.md) shipped in **v0.68.0**: bare `knot` prints help; named rigs must exist (service positional **and** `step --rig` — the hole measured beyond this issue); `knot init` is the single narrated creation act (path hygiene enforced — `..`/absolute refusals close the blind `Path::join`); `./name` escape hatch; the `run_startup` safety-net creation narrates. Verification pane met: `knot status` refuses with exit 1 and writes nothing (`cli_named_rig_missing_refuses_and_creates_nothing`); creation only via `knot init`, narrated. Ruling recorded in §5; skills migrated (`knot-start` 1.3.0, `knot-init` 4.16.0, `knot-update` 1.34.0).
**Raised:** 2026-11-17
**Raised by:** the consulting session — the caller expected a status query and ran `knot status`; the incident is measured from that run (boot log lines below are verbatim).
**Landing target:** CLI grammar + service bootstrap (`src/main.rs` positional resolution; `src/server.rs` rig creation at boot) — plus a `--help` clarification (the "Arguments" block already documents auto-discovery for the *nameless* case; it does not document that *any* other word bootstraps a new rig).
**Severity:** medium — a single-word typo silently (a) creates a new git repository in the project working tree, (b) copies rig config into it, (c) starts a long-lived background-capable service watching the project, and (d) writes `tie-offs/<name>/` state — all indistinguishable from an intentional `knot-init`-then-start sequence, with no warning or confirmation. Recoverable (rm two directories) but exactly the class of side effect a typo should never trigger.

---

## 1. The incident (2026-11-17, consulting project)

```
$ knot status
[2026-11-17T07:55:34+11:00] [KNOT][CONFIG] git_versioner — initialised rig git repository
[2026-11-17T07:55:34+11:00] [KNOT][WATCH] register /home/hayden/workspace/consulting/status (type=Rig)
[2026-11-17T07:55:34+11:00] [KNOT][WATCH] started /home/hayden/workspace/consulting/status (type=Rig)
[2026-11-17T07:55:34+11:00] [KNOT][STATE] initial snapshot looms=0 knots=0 profiles=0 queue=0
```

Left behind: `status/` (`.git/`, `.workspace-agent-config.yaml`,
`models.yml`) and `tie-offs/status/` (`events/`, `state.json`). The
service ran until it was aborted. Both directories were removed by hand.

## 2. The grammar that permits it (measured, 2026-11-17)

- `main.rs` resolves the first positional as a command **only if it is
  `share` or `step`** (`share`/`step`/service-rig, ~L88–L190);
  everything else is taken as the explicit service rig name.
- An explicit rig name is **not validated against the filesystem**: the
  service boot creates the directory, initialises its git repository,
  seeds config, registers the watch, and reaches the `initial snapshot`
  baseline (`status/` showed `looms=0 knots=0 profiles=0`).
- The `--help` Arguments block documents discovery for the *no-arg*
  launch (zero → creates `rig/`; one → used; several → error) and notes
  the named-rig example `knot dev-rig` — but never says that a name that
  matches nothing is **created**, so a reader has no reason to expect
  the failure mode above.

## 3. Why it matters

1. **The typo surface is the whole vocabulary.** Every word a caller
   might reach for — `status`, `start`, `stop`, `restart`, `help`,
   `version`, `--version`-adjacent typos — is one keystroke from
   bootstrapping a rogue rig. `status` and `start` are natural guesses
   for a service binary; neither is rejected.
2. **Side effects outrank the mistake.** A read-only status query,
   mispunched, writes a git repo and config files into the project tree
   and starts a watcher. The caller's first clue is usually "why did my
   command hang" — the service is running in the foreground — not any
   error.
3. **The log doesn't narrate the surprise.** All four lines read as a
   normal boot of a rig named `status`. Nothing says "no existing rig
   matched; created a new empty one". A caller tailing the service log
   after the fact cannot tell an intentional new rig from a typo.

## 4. What is NOT in scope

- Adding `status`/`stop`/`restart` **subcommands** — service lifecycle
  is agent-owned by convention (SIGINT via the recorded pidfile; see the
  `knot-start` skill). Whether Knot should grow a status read is its own
  design question, not this issue's.
- The zero-arg `rig/` creation path — documented and intentional
  (fresh-project bootstrap).
- The multiple-rigs error — already a hard error; fine as is.

## 5. Ruling (owner, 2026-11-17) — the options below are SUPERSEDED

**Ruling: subcommand-shape explicit grammar** — plan
[106-explicit-cli-command-grammar](../plans/106-explicit-cli-command-grammar/explicit-cli-command-grammar-plan.md).
The incident's root is the **invisible default command**: the service
boots from a bare or any-word positional that is never validated.
Options 1–3 patch the symptom; the ruling removes the grammar that
permits it:

- `knot` (bare) → print help, exit 0, touch nothing;
- `knot start [rig-name]` → run the service (nameless = auto-discovery;
  zero `*-rig` matches fall back to `./rig` if it exists, else error →
  `knot init` — the §4 zero-arg-creation carve-out is **explicitly
  superseded** by this ruling);
- `knot <rig-name>` → the service with `./<rig-name>`, **only if it
  exists** — otherwise exit 1, nothing written;
- `knot init [rig-name]` → the **single narrated creation act** (dir +
  config + git init; default name `rig`; does not start the service);
- `knot step --rig <missing>` → same refusal (the hole measured beyond
  this issue: "strict" step passed a blind `Named` into full
  `run_startup`);
- path hygiene: rig names are single path components (absolute, `..`,
  `a/b` refused); `./name` is the launch-side escape hatch past command
  -word shadowing;
- any `run_startup` dir creation still narrates (option 1 kept as the
  safety net).

Breaking change → v0.68.0 with a `knot-update` migration entry. The
deny-list (option 3) survives only as hint text, never as a guard.

### Original options (pre-ruling, for the record)

1. **Narrate, don't block (minimum):** at service boot with an explicit
   positional name whose directory did not exist, print an unmistakable
   line to stderr — e.g. `WARNING: no existing rig './status' — created
   a NEW empty rig (type=Rig); if this was a typo, stop with SIGINT and
   delete ./status and ./tie-offs/status`. One line; zero behaviour
   change; the incident above becomes instantly diagnosable.
2. **Confirm before bootstrap:** an explicit positional matching no
   existing `*-rig` directory exits non-zero with
   `Error: no rig 'status' in this directory (discovery matches none) —
   pass an existing rig name, or re-run with --init-rig to create it`,
   and a new opt-in flag (`--init-rig` or `knot init <name>`) carries the
   creation act. Preserves the fresh-project flow, removes the silent
   side effect. (Slightly bigger change: one test in
   `tests/rig_cli.rs` currently bakes in create-on-name.)
3. **Subcommand-shape refusal:** if the positional matches a small
   deny-list of likely intended subcommands (`status`, `stop`, `start`,
   `restart`, `help`), error with a hint. Cheap but whack-a-mole; pair
   with 1 or 2, not a standalone fix.

**Recommendation (pre-ruling):** 2, with 1 as safety net — see the
ruling above for what landed instead.

**Verification pane:** `knot status` in a project with one or more
existing rigs → non-zero exit, no directory created, no service boot;
`knot <fresh-name>` still bootstraps, but only via the explicit
creation act and with a `WARNING: created new rig` line in stderr.

## 6. Dependencies / relations

- `tests/rig_cli.rs` (positional-grammar tests) — carries the current
  create-on-name behaviour; the rectification amends it.
- `knot-init` skill — owns the "initialise a rig in the current
  directory" act; if option 2 lands, init's create path and the CLI
  flag must not restated-drift (ISSUE-002's K6 family is the yardstick
  for any doc side of this).
- `knot-start` skill — its "launch from the project root" warning
  (stray `rig/` creation) is the same defect class from the zero-arg
  side; this issue is the explicit-name side.

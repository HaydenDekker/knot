# Plan: Explicit CLI Command Grammar — bare `knot` helps, rig names must exist, `init` owns creation

**Issue:** `project/issues/issue-003-unknown-arg-bootstraps-rogue-rig.md` (owner ruling 2026-11-17 supersedes the issue's options 1–3; the ruling is recorded in the issue at phase 0).

## Implementation Status: ✅ Complete (2026-11-17, v0.68.0)

- **Phase 0** — ruling recorded in ISSUE-003 §5 (options 1–3 kept for
  the record, marked superseded).
- **Phase 1** — `parse_args`: bare `knot` → `Help`; `start`/`init`
  command words; `./name` path form; parser stays pure (28 unit tests).
- **Phase 2** — `RigDiscovery::NamedMissing` (the blind join is dead);
  service positional and `step --rig` refuse with nothing written;
  nameless start → `*-rig` discovery, `./rig` fallback, else error →
  `knot init`. `cli_named_rig_does_not_exist_creates_it` inverted into
  `cli_named_rig_missing_refuses_and_creates_nothing` (+ bare-help,
  empty-start, fallback, named-starts, discovery-unit tests).
- **Phase 3** — `knot init`: `run_startup` split into
  `seed_rig_dir` (dir + config/models seeds + compaction self-heal +
  legacy migration — shared, idempotent) / `startup_discovery` /
  `init_rig` (seeds + rig git, narrated); name hygiene (single
  component) refuses `..`, absolute, separators.
- **Phase 4** — `--help` rewrite; `knot-start` 1.3.0, `knot-init`
  4.16.0 (creation step `knot init` before first start), `knot-update`
  1.34.0 (0.68.0 migration table); AGENTS.md running section; docs
  tree lint clean.
- **Final** — 37 suites green, no new clippy warnings; released
  v0.68.0.

Notes: executed directly on `main` per this repo's convention (no
orchestrator branch). No ADR extracted — the decision's durable home
is the ISSUE-003 ruling + the `knot-update` changelog entry; the
grammar itself is stated once in `--help` and pointed at by the
skills (ISSUE-002's K6 discipline).

## Problem

The service is the **invisible default command** of the binary, and its
positional rig name is **never validated against the filesystem**.
`discover_rigs` with an explicit name returns `Named(directory.join(name))`
regardless of what exists (`src/domain/rig_discovery.rs` L39), and
`run_startup` (`src/server.rs` L1174+) auto-creates the rig directory,
seeds `.workspace-agent-config.yaml`, and git-inits it. Measured incident:
`knot status` (a typo for a status query) silently created `./status/`
(git repo + config), registered a watch, and booted the service.

The incident is not the word `status` — it is the grammar. Three defects
share one root:

1. **Any unknown first positional bootstraps.** Every word a caller
   reaches for (`status`, `stop`, `start`, `restart`, `help`) is one
   keystroke from creating a git repo in the project tree.
2. **`step --rig <typo>` has the same hole.** `resolve_step_config`
   passes `Named` through unvalidated and `step_knot` calls the full
   `run_startup` — the "stricter" mode is strict only about
   *discovery*, not about the explicit name.
3. **`Named` is unvalidated path concatenation.** `knot ../foo` escapes
   the project; `knot /tmp/foo` — `Path::join` with an absolute path
   *replaces* — bootstraps a rig anywhere on the machine. Creation with
   no narration and no opt-in.

## Target

One invariant: **only `knot init` writes to disk before the service
starts; every launch path validates what it points at.** The grammar:

```
knot                       → print help, exit 0, touch nothing
knot start [rig-name]      → run the service; auto-discovery when nameless
knot <rig-name>            → service with ./<rig-name> — ONLY if it exists
knot init [rig-name]       → the single creation act (dir + config + git init,
                             default name `rig`); does not start the service
knot step [...]            → unchanged semantics; --rig now validated
knot share <rig>           → unchanged (already fails on a missing rig)
knot <unknown-word>        → exit 1: "no command '<word>' and no rig './<word>'"
                             + the command list; `knot --help` hint
```

Rules of the grammar:

- **Command words win the first slot** (`start`, `step`, `share`,
  `init`). A rig literally named `start` is shadowed; the escape hatch
  is the path form `knot ./start` — any positional starting `./` is a
  rig path, never a command.
- **Named must exist** for `start`/service/`step --rig`: the error names
  the miss and points at the fix ("no rig './status' — run `knot init
  <name>` to create it"). If the word matches an existing `*-rig`
  directory's name typed with a typo-adjacent slip this is indistinguishable
  — the error stays simple: list the discovered rigs in the hint.
- **`knot start` with zero `*-rig` matches**: if `./rig` exists use it
  (keeps existing fresh-project rigs launched — note: `rig/` does not
  match the `*-rig` glob today either; the nameless *fallback* is
  preserved, its *creation* is not); otherwise exit 1 → run `knot init`.
- **Creation is narrated even when explicit**: `knot init` prints
  `created new rig './<name>'` to stderr; the surviving creation path
  in `run_startup` keeps a WARNING line for the case where the rig dir
  vanishes mid-boot (safety net from the issue's option 1).
- **Path hygiene**: `knot init <name>` and rig-name resolution accept a
  single path component — reject absolute paths, `..`, and multi-component
  names (`a/b`), except the `./name` form for launch-side resolution.

This is a **breaking change** → v0.68.0, with a `knot-update` changelog
entry carrying the migration (bare `knot` → `knot start`; implicit
creation → `knot init`). `knot <rig-name>` — the common real launch —
survives unchanged.

## Existing Tests

| Test class | What it covers | Status |
|------------|---------------|--------|
| `parse_args_tests` (`src/main.rs`) | CLI grammar units: positional→service-rig, `step`/`share` slots, flag scoping, global `--help`/`--version` | ✅ Green — encodes the *old* grammar (bare → `Service{None}`, `knot dev-rig` → `Service{Some}`) |
| `tests/rig_cli.rs` | Spawned-binary acceptance: discovery (zero/one/many), named-rig launch, `share` zip + missing-rig error, legacy migration | ✅ Green — includes `cli_named_rig_does_not_exist_creates_it` (L292), which **bakes in the defect** |
| `tests/rig_cli.rs::cli_share_nonexistent_rig_exits_with_error` | `share` validates its rig name — the precedent the service positional must match | ✅ Green |
| `server.rs` startup tests (L2255+) | `run_startup` creates config / inits rig git / does not clobber config | ✅ Green — the creation mechanics `init` will reuse |
| `rig_discovery.rs` | pure discovery scan (`Named` = blind join) | ✅ Green — encodes blind `Named` |

## Test Gaps

- No test that bare `knot` is side-effect-free (today it can create `rig/`).
- No test that an unknown-word positional **refuses** and creates
  nothing (the inverted incident test).
- No test for `knot init`: default name, explicit name, seeded set
  (dir + config + git), non-clobber of an existing rig, name hygiene
  (`..`, absolute, `a/b` refused).
- No test that `step --rig <missing>` errors without creating anything.
- No test for the `./name` path-form escape hatch vs command shadowing.
- No test for `knot start` zero-match → `./rig` fallback vs
  error-when-truly-empty.

## Phases

### Phase 0: Record the ruling (docs)

Record the owner ruling (2026-11-17: subcommand-shape grammar supersedes
options 1–3; `knot <rig-name>` kept with validation; `init` owns
creation) in `project/issues/issue-003-unknown-arg-bootstraps-rogue-rig.md`,
replacing the options section's pending state. Verification pane: the
issue reads as ruled, pointing at this plan. No code.

### Phase 1: Grammar — `parse_args` restructure (unit pane)

`CliCommand` gains `Start { rig }` and `Init { rig }`; bare args →
`Help`; `start` takes an optional positional; `init` takes an optional
positional; `./name` positional is always a rig name (command
precedence skipped). Unknown words still parse to a rig name — the
existence decision is filesystem-side, kept out of the pure parser.
Rewrite the affected `parse_args_tests` rows and add the new ones
(bare→Help, `start` slots, `init` slots, `./start` is a rig path,
`step`/`share` unchanged, globals unchanged). Pane: `cargo test
parse_args` green.

### Phase 2: Validate `Named` — discovery + resolvers (CLI pane)

`rig_discovery.rs`: `Named` split into validated resolution — the
`Named(path)` arm returned only when `path.is_dir()`; otherwise a new
`NamedMissing(name)` variant. `main.rs` resolvers: service `NamedMissing`
→ exit 1 with the issue's error text + discovered-rig hint + `knot init`
pointer; `step --rig` `NamedMissing` → same; `knot start` nameless
zero-match → `./rig` fallback when present, else exit 1 → `knot init`.
Invert `cli_named_rig_does_not_exist_creates_it` into
`cli_named_rig_missing_refuses_and_creates_nothing`; add the `step`
missing-name, `start` fallback, and `start` truly-empty tests. Pane:
`cargo test --test rig_cli` green.

### Phase 3: `knot init` — the creation home (CLI pane)

New `init` path: validate the name (single component, no absolute/`..`/
multi-component; default `rig`), create dir + `.workspace-agent-config.yaml`
seed + `ensure_rig_repo` (reuse the `run_startup` seed pieces, not the
watchers/pipeline), print `created new rig './<name>'` to stderr;
non-clobbering (existing rig → report and exit 0, idempotent, matching
the zero-write idempotency the rig convention expects). Add the
`knot init` acceptance tests (default, named, hygiene refusals,
non-clobber). Pane: `cargo test --test rig_cli` green with the init set.

### Phase 4: Narration + help + migration surface (docs pane)

`--help` rewrite: Commands block gains `start`/`init`; Arguments block
documents *must exist* + `knot init` as the creation act + the `./name`
form; remove the "Zero matches → creates `rig/`" promise. Safety-net
WARNING on any `run_startup` dir-creation that was not preceded by
`init`. Migrate the consumer surface without restating the grammar
(ISSUE-002's K6 yardstick — point, don't restate): `knot-start` skill
(bare-`knot` launch instructions → `knot start`; the `nohup knot
dev-rig` examples survive; error table gains the unknown-word line),
`knot-init` skill (its creation steps gain `knot init` as the binary
act — the skill keeps the rig-content procedure), `knot-update` skill
(v0.68.0 changelog: breaking CLI grammar + migration), and
`docs/getting-started.md` / `docs/troubleshooting.md` raw-`knot`
mentions. Deploy via `scripts/deploy-skills.sh`. Pane: docs tree + K6
lint clean, deploy `--status` clean.

### Final Phase: Full-suite close-out

`cargo test` (all tiers, including the spawned-CLI suite) and
`cargo clippy` green at the plan boundary; ISSUE-003 closed with the
landing record. Version bump + release per `project-plan-completion`
(v0.68.0) and `cargo install --path .`.

## Notes

- **Parser stays pure.** Existence checks live in the resolvers, not
  `parse_args` — the unit pane stays filesystem-free and the CLI pane
  owns the validation behaviour. This keeps `knot status` parseable
  (it *is* a rig-name positional) and refusible with a better message.
- **`rig/` never matches discovery.** The `*-rig` glob excludes the
  default name today (zero-match handles it). Phase 2's `./rig`
  fallback preserves launch for existing default-named rigs without
  widening the glob; widening the glob is explicitly out of scope.
- **Shadowing is total, with an escape.** Command words are reserved
  for the command slot; `./start` (path form) always resolves as a rig
  path. Documented in `--help`, tested once.
- **`knot init` vs the `knot-init` skill.** The skill owns the rig
  *content* procedure (profiles, models.yml seeding, verification via
  `state.json`); the binary's `init` owns only the directory seed set.
  The skill step delegates; no grammar restatement (K6).
- **Zero-arg creation removal** is the intentional behaviour change the
  issue §4 grandfathered *before* this ruling; the owner ruling
  (2026-11-17) supersedes that carve-out. Record this in the issue at
  phase 0 so the journey stays honest.
- **Out of scope** (unchanged from the issue): `knot status`/`stop`/
  `restart` as real subcommands (lifecycle stays agent-owned); the
  deny-list as a guard (hint text only, at most); `share` (already
  validates); the shim-rig `external-rig` resolution path.

# Plan: Frozen system-prompt artifacts opt-in, out of the tie-off tree

**Issue:** owner request 2026-11-20 — the per-session system-prompt
artifacts pollute the workspace: `tie-offs/software-factory-rig/system-prompts/`
holds 575 files. The artifact is a *debugging* surface ("what system
prompt did this session actually get?"); it is not part of the durable
record (the service log and `tie-offs.log` already carry the
`PROMPT-FROZEN`/`PROMPT-DRIFT` events). Disable it by default; enable it
per rig via the rig config, into a directory the rig chooses — never the
tie-off runtime root.

## Implementation Status: ✅ Complete (2026-11-20, v0.69.0)

- **Phase 1** — `RigAgentConfig.system_prompt_artifact_dir`
  (`system-prompt-artifact-dir`, absent → disabled) + the seed
  template's comment block + parse/round-trip tests.
- **Phase 2** — `resolve_prompt_artifact_dir` (pure, `knot_file.rs`):
  absolute / rig-relative / `~` resolution; `http(s)://` and `file://`
  refusals with the `type=CONFIG source=prompt-artifact-dir` warning;
  the freeze block (`process_strand_helpers.rs`) is gated on it —
  absent key → no write, no `--session-id`/`--append-system-prompt`
  args, no `PROMPT-FROZEN`; the adapters take their existing inline
  composition path. `detect_retired_layout_artifacts` gains the
  `system-prompts/` case (returns the narrated details for testability).
- **Phase 3** — the old default test inverted (`run_writes_no_prompt_artifact_without_configured_dir`:
  no file, no spawn args, no `PROMPT-FROZEN`); the configured-dir test
  (`run_freezes_system_prompt_when_artifact_dir_configured`: artifact in
  the configured dir, **not** under the runtime root, `PROMPT-FROZEN`
  carries the new path); resolver units (8); retired-layout tests (3).
- **Phase 4** — `knot-update` 1.35.0 (v0.69.0 changelog entry + the
  0.66.0 entry's frozen-artifact bullet annotated opt-in); `knot-create`
  5.14.0 and `knot-template` 3.3.0 pointers; `docs/release-notes.md`
  v0.69.0; deploy via `scripts/deploy-skills.sh`.
- **Final** — full `cargo test` green, clippy warning count 218 → 216
  (none new); version bump + release notes + master index; `cargo
  install --path .`.

## Problem

Plan 103 Phase 3 froze every session's composed system prompt into a
file and handed it to the adapter via `--append-system-prompt <artifact>`
+ `--session-id <minted-id>`:

- **Write site** — `process_strand_helpers.rs` L474–516: always writes
  `derive_runtime_root(&ps.rig_dir).join("system-prompts")/
  {minted_session_id}.md`, i.e. `tie-offs/<rig>/system-prompts/`, and
  appends the spawn args **only on write success**.
- **Fallback already exists** — on write failure the adapters
  (`pi_stdio.rs` L185–201, `pi_rpc.rs` L385–396) compose the *identical*
  string inline and push their own `--append-system-prompt`. So the
  artifact file is strictly a convenience/debugging copy; the session
  runs correctly without it.
- **Cost** — one file per session, forever, inside the runtime tree that
  holds the queue, the logs, and `state.json`. Measured: 575 files in
  one rig. The directory is runtime output, not a knot product.

## Target

One new rig-config key; absence is the new default:

```yaml
# .workspace-agent-config.yaml
# (absent → no prompt artifacts are written, ever — the adapters compose
#  the same string inline)
system-prompt-artifact-dir: ~/.cache/knot/<rig>/system-prompts
```

- **Key absent/`None`** → the freeze block is skipped entirely: no
  directory created, no file written, no `--session-id` /
  `--append-system-prompt` args pushed by the usecase, no
  `PROMPT-FROZEN` event. The adapters take their existing inline
  composition path — the delivered prompt is byte-identical.
- **Key present** → resolved to a local directory (absolute, `~/...`, or
  relative to the **rig directory**, matching the instruction-link
  resolution conventions; `http(s)://` and `file://` refused — a
  directory key, local-first). Artifacts land there, exactly as today
  (naming, `PROMPT-FROZEN` with the new path, spawn args, retry
  re-supply). An unresolvable/unwritable value →
  `[KNOT][EVENT] type=CONFIG source=prompt-artifact-dir` warning and
  *disabled* (never fails the run).
- **Drift check unchanged** — `PromptDriftDetected` is wired off the
  standing-instruction render, not the file; it works identically with
  the artifact disabled.

Breaking change (default behaviour flips) → **v0.69.0**, with a
`knot-update` changelog entry.

## Existing Tests

| Test class | What it covers | Status |
|------------|---------------|--------|
| `process_strand.rs` L9972–9984 (freeze-artifact test) | Default rig → artifact written under the runtime root, `--append-system-prompt` carries the path | ✅ Green — **bakes in the old default** |
| `pi_stdio.rs` L767–802 / `pi_rpc.rs` L2371–2402 | Adapters push their own `--append-system-prompt` when the usecase did not | ✅ Green — the fallback this plan switches to by default |
| `value_objects.rs` config parse tests (L1799+) | `RigAgentConfig` parse/serialize round-trips | ✅ Green |
| `server.rs` retired-layout detection (L1091+) + tests | One-time warnings for artifacts Knot no longer writes | ✅ Green — the precedent for the legacy-dir notice |
| `session_resume.rs` drift/retry tests | Drift check and frozen-args retry re-supply | ✅ Green — untouched by design |

## Test Gaps

- No test that the **default** rig writes no prompt artifact and pushes
  no `--session-id`/`--append-system-prompt` (the inverted L9984 test).
- No test for a configured directory: artifact lands at the resolved
  path, spawn args carry it, `PROMPT-FROZEN` records it.
- No tests for key resolution (absolute / `~` / relative-to-rig /
  `http(s)` refusal / missing-key → disabled).
- No test for the legacy `tie-offs/<rig>/system-prompts/` notice.

## Phases

### Phase 1: Config key (domain pane)

`value_objects.rs`: `RigAgentConfig` gains
`system_prompt_artifact_dir: Option<String>`
(`#[serde(rename = "system-prompt-artifact-dir",
default = "default_none_string")]`), `None` in `default_config()` and
every struct-literal test site; doc comment states absent → disabled,
local-directory-only, resolved relative to the rig directory. Seed
template in `server.rs` (the `.workspace-agent-config.yaml` seed,
~L1231) gains the key's comment block (documented as off-by-default).
Parse/serialize round-trip tests + absent-key test. Pane:
`cargo test value_objects` green.

### Phase 2: Resolution + freeze skip (application pane)

- New pure resolver (near the instruction-link resolution,
  `adapters/outbound/prompt_instruction_source.rs` conventions):
  `Option<String>` + rig dir + `$HOME` → `Option<PathBuf>` + an optional
  warning string. `http(s)://`/`file://` refused with the CONFIG
  warning; relative resolves against the rig directory.
- `ProcessStrand` gains a builder in the `with_skill_source` pattern —
  `with_prompt_artifact_dir(Option<PathBuf>)` — wired in
  `build_process_strand` (`server.rs` ~L592–613) from
  `ctx.rig_config.system_prompt_artifact_dir`, resolved once per
  build. The freeze block (`process_strand_helpers.rs` L474–516)
  becomes `if let Some(dir) = &ps.prompt_artifact_dir { …existing write
  + args + PROMPT-FROZEN… }` — the `Err` arm keeps the existing inline
  fallback warning.
- `detect_retired_layout_artifacts` (`server.rs` L1091+) gains the
  `system-prompts/` case: a `type=CONFIG source=retired-layout` line
  ("no longer written to the tie-off runtime root — the per-session
  artifacts are opt-in via `system-prompt-artifact-dir`; the existing
  directory can be deleted"). Knot never deletes user data — the
  575-file cleanup is a one-time manual `rm -r` / `git rm`. Pane:
  `cargo test` application tier green.

### Phase 3: Test inversion + new coverage (test pane)

- Invert the L9972–9984 test: default rig → **no** `system-prompts/`
  file under the runtime root, no `--session-id`/`--append-system-prompt`
  in `extra_args` (the mock runner sees the inline fallback).
- New: configured directory → artifact at the resolved path, spawn args
  carry it, `PROMPT-FROZEN` records the new path (mock runner + mock
  log port, the existing harness — no live rig run, per repo rule).
- New: resolution units (absolute, `~`, relative-to-rig, `http(s)`
  refusal, `file://` refusal, absent key).
- New: legacy-directory retired-layout notice fires once and only for a
  directory named `system-prompts` directly under the runtime root.
Pane: `cargo test` green, no new clippy warnings.

### Phase 4: Migration surface (docs/skills pane)

`knot-update` skill: v0.69.0 changelog entry (breaking: per-session
prompt artifacts are opt-in and no longer written to
`tie-offs/<rig>/system-prompts/`; migration — add
`system-prompt-artifact-dir` to the rig config to re-enable debugging,
and delete the stale directory once inspected). Pointers, not
restatements (K6), in the skills whose prose asserts the artifact is
always frozen: `knot-create` (L917–939 — "as a frozen per-session
artifact" → opt-in), `knot-template` (L79–83 — the
`tie-offs/<rig>/system-prompts/<session-id>.md` path is now the
*configured* path), `knot-init/knot-glossary.md` only if its system
prompt entry asserts the artifact (it does not today — verify, touch
only if stale). Deploy via `scripts/deploy-skills.sh`; verification is a
clean `--status`. Pane: docs-tree lint (K6) clean.

### Final Phase: Close-out

`cargo test` (all tiers incl. the spawned-CLI suite) and `cargo clippy`
green at the plan boundary; version bump to v0.69.0 + `cargo install
--path .` per `project-plan-completion`.

## Notes

- **The fallback is the new default, not a new code path.** The adapters
  already inline-compose the composed prompt whenever the usecase did
  not push the artifact flag (today: write failure). Disabling simply
  never pushes it — the delivered prompt is the same string, so
  compaction survival (plan 103's raison d'être) is preserved.
- **Retry semantics unchanged.** With the artifact enabled, the frozen
  args ride `extra_args` into every retry verbatim (unchanged). With it
  disabled, each execute composes fresh inline — and the drift check,
  wired independently of the file, still surfaces divergence as
  `PROMPT-DRIFT`.
- **Resolution is at build time, like the rig config itself.** No
  per-session re-read of the key (the value is a directory, not a
  document; the fresh-per-session precedent applies to instruction
  links, not to this). Edits apply at the next service start.
- **Out of scope:** rotating/pruning enabled artifact directories
  (a rig that opts in owns its directory's lifecycle); a `false`
  boolean form (absence *is* off — no `false` to spell); changes to the
  `PROMPT-FROZEN` event schema (same fields, new path value).

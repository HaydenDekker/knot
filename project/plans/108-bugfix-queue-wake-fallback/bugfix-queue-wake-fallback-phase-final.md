# Phase Final: Full-suite close-out

**Plan:** [Bounded Idle Wake — Live Service Delivers Out-of-Process Queue Writes](bugfix-queue-wake-fallback-plan.md)

## Checklist
- [x] Full `cargo test` green at the plan boundary (1227 lib + all integration tiers; one unrelated `tests/adapters` `Text file busy` mock-spawn flake — green on immediate re-run)
- [x] `cargo clippy` clean — no new findings; all warnings pre-existing lib baseline
- [x] PATCH version bump v0.69.0 → v0.69.1 (`Cargo.toml`; `Cargo.lock` via build) per `project-bugfix`
- [x] `cargo install --path .`; `knot --version` → **knot 0.69.1**
- [x] Knowledge extraction: folded into `project/design/design-queue-identity-and-wake.md` (the existing wake-contract home): updated invariant 2, new *Bounded Idle Wait (Plan 108, ISSUE-004)* section, 076-rejection reconciliation + shape-A re-confirmation, test-inventory rows, flake note — no new design doc
- [x] Release notes: `docs/release-notes.md` v0.69.1 section (per plan 107 precedent)
- [x] Plan file: `Implementation Status: ✅ Complete (2026-11-30)` + completion notes
- [x] Master plan: row 108 → ✅ Complete, draft section deleted **in the same commit** (Section Lifetime); header Last Updated + Prior
- [x] Commit: `docs: complete plan bugfix-queue-wake-fallback, merge to main` (single-branch project — no merge/branch delete)

## Deviations
- Release notes added (plan checklist silent; plan 107 precedent established the section).

## Discoveries
- The final full-suite run caught the `tests/adapters` `Text file busy` flake — documented in the design doc's Known Environmental Note alongside the `thinking_level` class.

## Notes
- `knot-update` skill not touched: no document-format change between 0.69.0 and 0.69.1 (runtime wake behaviour only, covered by knot-dispatch 2.2.0 + release notes).

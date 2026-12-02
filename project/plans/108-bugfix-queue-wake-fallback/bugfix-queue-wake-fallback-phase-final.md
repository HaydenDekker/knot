# Phase Final: Full-suite close-out

**Plan:** [Bounded Idle Wake — Live Service Delivers Out-of-Process Queue Writes](bugfix-queue-wake-fallback-plan.md)

## Checklist
- [ ] Full `cargo test` green at the plan boundary
- [ ] `cargo clippy` clean
- [ ] PATCH version bump v0.69.0 → v0.69.1 (`Cargo.toml`) per `project-bugfix`
- [ ] `cargo install --path .`; `knot --version` reports 0.69.1
- [ ] Knowledge extraction: design note for the wake contract (disk-is-truth, bounded idle wait) in `project/design/`
- [ ] Plan file: `Implementation Status: ✅ Complete (date)` + completion notes
- [ ] Master plan: row 108 → ✅ Complete, draft section deleted **in the same commit** (Section Lifetime); header Last Updated
- [ ] Commit: `docs: complete plan bugfix-queue-wake-fallback, merge to main` (single-branch project — no merge/branch delete)

## Deviations

## Discoveries

## Notes

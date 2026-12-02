# Phase 2: Records and skill alignment

**Plan:** [Bounded Idle Wake — Live Service Delivers Out-of-Process Queue Writes](bugfix-queue-wake-fallback-plan.md)

## Checklist
- [x] ISSUE-004 status → Closed (fix shipped by this plan; Act-log entry for the completion walk) — `project/issues/issue-004-manual-queue-write-never-wakes-live-service.md`
- [x] `knot-dispatch` skill: manual-delivery section states the live-service contract (a running service picks a hand-written entry up within the idle-wake window, ≤ 2 s); frontmatter `version` bumped (Editing Skills rule); no other restatements
- [x] Deploy skills: `scripts/deploy-skills.sh`; verify with `--status` clean
- [x] Verification — deploy `--status` reports no pending changes (exit 0, silent); deployed `knot-dispatch` frontmatter reads 2.2.0; issue closed in this commit

## Deviations
- `knot-dispatch` compatibility bumped `Knot 0.66.0+` → `Knot 0.69.1+`: the skill now asserts the live-wake contract, which is only true from the version this plan ships.

## Discoveries
- The troubleshooting table's manual-entry row was the second place the silent-inert behaviour could strand an agent — it now leads with the version check (pre-0.69.1 → upgrade/restart/step).

## Notes
- The "retire the restart workaround from the consulting notes" item lives in the consulting project, not this repo — this rig's side of the retirement (issue Act log + skill text) landed here; the consulting notes get the update in that project's next walk.
- Contract wording lives once (manual-delivery step 3), echoed at the two places an agent reads in a hurry (canonical-format closer, troubleshooting row) — no new procedure copies.

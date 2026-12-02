# Phase 2: Records and skill alignment

**Plan:** [Bounded Idle Wake — Live Service Delivers Out-of-Process Queue Writes](bugfix-queue-wake-fallback-plan.md)

## Checklist
- [ ] ISSUE-004 status → Closed (fix shipped by this plan; Act-log entry for the completion walk) — `project/issues/issue-004-manual-queue-write-never-wakes-live-service.md`
- [ ] `knot-dispatch` skill: manual-delivery section states the live-service contract (a running service picks a hand-written entry up within the idle-wake window, ≤ 2 s); frontmatter `version` bumped (Editing Skills rule); no other restatements
- [ ] Deploy skills: `scripts/deploy-skills.sh`; verify with `--status` clean
- [ ] Verification — deploy `--status` reports no pending changes; issue closed

## Deviations

## Discoveries

## Notes

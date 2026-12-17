# Issue index — RENDERED, do not edit

> Rendered by `issue-render.sh` from `state.json` (the fold of
> `ledger.jsonl`). This file is a disposable view: the ledger is the
> source of truth, the scripts are the only writers.

| key | tis | route | ci | status | occ | first seen | last seen | title |
|---|---|---|---|---|---|---|---|---|
| knot/capability/knot-init-rig-specific-skill-install | - | architecture | knot | open | 1 | 2026-12-17T23:16:12Z | 2026-12-17T23:16:12Z | knot-init cannot install rig-specific skills: at invocation time the user cannot declare which skills this rig is to use, and knot-init has no act for rig-side skill installation. The supply seam exists (Knot 0.67.0+: skills: in .workspace-agent-config.yaml / profile / knot frontmatter, additive by default, dynamically re-read) but the only installation knot-init performs is the global knot-namespace deploy (scripts/deploy-skills.sh, step 4a) — a project that wants its own behaviour skills imported at init time must hand-edit rig config or rig content afterwards, with no declared-skill intake, no validation that declared paths resolve, and no rig-local copy act. Requested: knot-init asks the user (or reads a declaration) for the rig's skills at invocation time and performs the installation act — writing the skills: declarations (and optionally vendoring the skills rig-side so the rig is self-describing) — so a rig is born declaring its own methodology |
| knot/scope/plan-017-knot-skill-landings | - | architecture | knot | open | 1 | 2026-12-08T20:31:30Z | 2026-12-08T20:31:30Z | Plan 017's knot-skill landings must be completed here: knot-software-factory (coder build-to-declaration contract, norm item 4) + knot-abstractions (the rig-neutrality rule) — both skills live in the knot project, but plan 017 bounded itself to agents/skills-library and never reached them |

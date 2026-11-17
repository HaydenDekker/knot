# Design Guide

Designing looms and knots is the **`knot-design`** skill's job — ask
your agent to design or review a knot and it applies everything this
page used to hold: idempotency (goal-focused, not step-focused),
naming (`<source-domain>-<target-action>`), loom placement by output
domain, responsibility boundaries, loop design and the three
loop-breaking patterns (one-way authority, status-gating, strand
acknowledgement), and the **behaviour-in-skill boundary** — a knot
file is wiring, procedure belongs in a skill.

The measurable form of that boundary is enforced statically by the
**`knot-lint`** skill (check family 1), which is the companion to
design-time guidance:

| Document | Prose limit | Numbered steps | Verdict |
|----------|------------:|---------------:|---------|
| Knot (`*-loom/*.md`) | > 80 words | ≥ 3 | WARN finding |
| Profile (`profiles/*.md`) | > 400 words | ≥ 5 | WARN finding |

*Prose* excludes frontmatter, fenced code, and table lines.
*Calibrated 2026-10-23 (plan 098 phase 1) against the fixture rigs and
the two live calibration rigs — the knot repo's rig (wiring-only
knots, 2 words of prose) and the software-factory rig (rig-document
floor at 425 words): the limits sit in the gap, no threshold moved.
These are the same values recorded in the `knot-design` skill and
applied by `knot-lint`.*

Two companion norms: **single editor** — at most one rig document
holds write rights over a given project document — and **no
format-bootstrap circularity** — a format's source of truth is a skill
or normative document, never the runtime data file it governs.

**This page is a pointer.** The procedure and its full rationale live
in `knot-design` (design time) and `knot-lint` (audit time), not here.

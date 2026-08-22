# Domain Docs

How the engineering skills should consume this repo's domain documentation.

## Before exploring, read these

This repo predates the standard layout and uses its own, declared binding by
CLAUDE.md. Read these, not `CONTEXT.md` / `docs/adr/`:

- **`docs/architecture/OVERVIEW.md`** — the shape and the reasoning. This is
  the context doc.
- **`docs/architecture/DECISIONS.md`** — the decision log. Self-described
  "ADR-lite": numbered entries, one line of decision and one of rationale.
  This is the ADR set.
- **`CLAUDE.md`** — the binding rules themselves. The architecture docs
  explain them; CLAUDE.md is what actually governs. Decisions recorded there
  are records, not suggestions — do not re-derive them.

Also relevant per topic: `docs/legacy/LESSONS.md` (binding lessons harvested
from the decommissioned system) and `PLAN.md` (phased task list).

Do **not** create `CONTEXT.md` or `docs/adr/`. A parallel set would compete
with the files above, and CLAUDE.md rule #3 ("contracts first") plus this
repo's recurring two-sources-of-truth defects make that a real cost.

## Use the established vocabulary

When naming a domain concept, use the term as it appears in
`contracts/registry/instruments.yaml`, `contracts/`, and OVERVIEW.md —
instrument ids like `AAPL.US` / `BTC-USD.X`, topic names like
`md.trades.v1`. Don't drift to synonyms.

## Flag decision conflicts

If your output contradicts a numbered entry in `DECISIONS.md` or a rule in
CLAUDE.md, surface it explicitly rather than silently overriding:

> _Contradicts DECISIONS.md #1 (all-Rust services), but worth reopening
> because…_

Reversing a decision is allowed, but it requires updating `DECISIONS.md`
**and** `CLAUDE.md` in the same change.

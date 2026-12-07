# Archive

Superseded or purely historical. Kept because the evidence in it is real and occasionally settles an
argument; moved out of `docs/` because nobody reads it day to day and its presence made the folder look
like it held five answers to every question.

| File | What it was | Why it moved |
|---|---|---|
| `RECON.md` | The original survey of both machines, 2026-08-13 | Its findings are absorbed into `PROJECT_PLAN.md`, several with corrections. Still the only record of *how* the hardware was measured. |
| `PHASE0_RESULTS.md` | The de-risking phase's report | Phase 0 is closed. Its numbers (USB tethering throughput, virtual-monitor negotiation, the two rules about screencast caps) are quoted where they matter. |
| `orbit-roadmap.html` | An early roadmap | Superseded by `BACKLOG.md`, which is ordered by effort and reflects what was actually built. |
| `LIGHTS_TAB_REDESIGN.md` | The spec for the Lights tab and its dial | The screens exist. Where the built behaviour differs from this document, **the code is right** — the dial was revised repeatedly during the build. |
| `TASKS.md` | "What works, what doesn't", 18 Aug | Replaced by `STATUS.md`. Had drifted optimistically: it listed photo streaming, sticky notes and SMS as unstarted when all three were tested, working plugins. |
| `analysis.md` | Gap analysis, 2026-08-23 | Its findings are split into `STATUS.md` (present) and `BACKLOG.md` (future). |
| `currentAnalysis.md` | The user's screen-by-screen review, 2026-08-24 | **Fully absorbed into `BACKLOG.md`** — every item appears there, including the two it revised and the two that need clarification. Kept here as the original wording, which is more precise about intent than any paraphrase. |

## A note on `currentAnalysis.md` in particular

It is the first document in this project written from the position of *using* the app rather than building
it, and it reads differently as a result: almost every entry is something present and wrong, rather than
something absent. That is a healthier kind of backlog and worth more of them.

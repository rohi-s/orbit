# Orbit — documentation

Reorganised 2026-08-24. Before that there were fifteen files totalling ~480 KB, three of which were all
trying to answer "what is the state of things" and disagreeing with each other and with the code.

## Start here

| If you want to know… | Read |
|---|---|
| What works and what is broken **now** | **`STATUS.md`** |
| What is left to do, and in what order | **`BACKLOG.md`** |
| Why something was built the way it was | `PROJECT_PLAN.md` |
| Whether this trap has already cost someone a day | **`GOTCHAS.md`** — read before touching an area, not after |

## The five living documents

* **`STATUS.md`** — the present. What works, what is broken, what the hardware is running, where each
  phase stands. Nothing is listed as working unless it was exercised against the real devices.
* **`BACKLOG.md`** — everything outstanding, ordered by how long it takes. Includes the items that were
  deferred, the ones that only exist as a name in the original plan, and the decisions that need a person.
* **`PROJECT_PLAN.md`** — the decisions and their reasoning. Deliberately keeps its own corrections inline
  (`❌ CORRECTED`, `⛔`, `🔓`) rather than editing history, because the reversals are the useful part.
* **`GOTCHAS.md`** — traps, each with the measurement that found it. The highest value per byte here.
  Several entries exist because a plausible first diagnosis was believed for a while and was wrong.
* **`WORK_IN_PROGRESS.md`** — long-form detail for work that is parked, in flight, or an accepted
  limitation. Anything in `BACKLOG.md` with a real spec has that spec here.

## Reference — stable, read when you need them

`PROTOCOL.md` (wire format) · `TRANSPORTS.md` (the two-plane split) · `LED_STRIP_LAYOUT.md` (the strip's
real geometry — **authoritative**, and it has caught stale assumptions elsewhere more than once) ·
`bias-lighting-setup-documentation.md` (the physical build).

## History

* **`CHANGELOG.md`** — work already finished, with the mechanism of each fix. Split out of
  `WORK_IN_PROGRESS.md` when that file hit 94 KB. Worth keeping because each entry records what was
  *actually* wrong versus what looked wrong.
* **`archive/`** — superseded or purely historical. Nothing here is wrong, it is just no longer the answer
  to a question anyone asks. See `archive/README.md`.

## One thing that is not documentation

`password.txt` sits in this folder and is a credential, not a document. It has been left untouched
deliberately — something may read it — but it does not belong in a repository.

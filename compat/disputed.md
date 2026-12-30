# Where versions of MySQL answer differently

nadb is measured against three pinned versions (`mysql-versions.json`):

- **9.7.4** is the primary reference for correctness.
- **8.4.13** and **8.0.46** are references for compatibility: applications written for them run on them today.

A newer answer is not right because it is newer. Where the three differ, the case is **disputed**. It is counted apart, as neither
right nor wrong, and all three answers are kept (artifact `disputed` of each run, `GATE_DISPUTED` of a run by hand). It leaves that
state only by a decision written down here: the statement, the three answers, what the manual says and where, and what nadb does.

Three scorecards come out of each run and are never added up (`scorecard.js`):

| Scorecard | Question |
|---|---|
| correctness | Where the three agree: does nadb answer the same? How many cases are disputed, and whom does nadb follow there? |
| compatibility | Beside 8.4.13 and beside 8.0.46, each alone: the same or different? |
| regression | What did nadb 0.1.0 answer right that this one does not, and the other way round? |

`.github/workflows/check.yml` runs all of it every night on `main` and on every finished repair. A release needs a green run of it for
its very commit.

## Decided

| Statement | 9.7.4 | 8.4.13 | 8.0.46 | nadb is to answer | Why |
|---|---|---|---|---|---|
| `CASE` of a `DATE'...'` constant and a `BIT` column, compared with a text | rows 1, 2, 3, 5 | 1, 2 or 2, 5 or 1, 2, 3, 5, by the way of asking | as 8.4.13 | rows 1, 2, 3, 5 | [inconsistent.md](inconsistent.md): derived from the manual before 9.7.4 was asked; 8.x contradicts itself |

Everything else is open.

# Sequelize 6 on nadb: its own MySQL tests

[Sequelize](https://github.com/sequelize/sequelize/releases/tag/v6.37.8) 6.37.8 has 1,815 integration tests for MySQL. We run them unchanged on MySQL 9.7.4 and on nadb, with the same
settings; only the port differs. The newest result is always [on this page](https://github.com/zakery292/nadb/blob/results/sequelize-report.md): a job writes it every night.

To run it yourself (Docker, Node.js, Rust; it starts its own MySQL and its own nadb, and stops only these):

```bash
python3 scripts/sequelize-suite.py
```

## Result

`main` of 1 January 2027 (commit `7f9d0ae`, after 0.1.5, with triggers, procedures and full-text search):

| Outcome | Tests |
|---|---:|
| Passed on both | **1,792** |
| Failed only on nadb | 5 |
| Passed on MySQL, not reached on nadb because the step before them failed | 15 |
| Failed on both, or only on MySQL | 0 |
| Switched off by Sequelize itself (deadlock tests) | 3 |

So nadb passes 1,792 of the 1,812 that MySQL passes. With 0.1.4 it was 1,791: the test with a stored procedure failed there. With 0.1.3 it was 1,743, mostly because table names with a dot in them were not
found ([fixed in 0.1.4](known-faults.md#fixed-in-014)).

## What fails, and why

| Statement | MySQL 9.7.4 | nadb | Tests |
|---|---|---|---:|
| `CREATE TABLE` with `GEOMETRY`, `POINT` and the like | Makes the table | Refuses it (1235): there are no spatial types, and none are planned until somebody asks for them | 2, and the 15 not reached |
| A model with a `FULLTEXT` index among others | Takes it | The test still fails. nadb has one form of [full-text index](19-fulltext.md): one `TEXT` column | 1 |
| A descending index on a MyISAM table | Refuses it | Takes it: `ENGINE` is ignored | 1 |
| `UPDATE` of a row that an open `SERIALIZABLE` transaction has read | Waits for that transaction | Runs at once. The reading transaction is checked at its `COMMIT` and gets 1213 if what it read has changed and it wrote something | 1 |

In the last case nothing wrong is stored: `node scripts/stream-test.js --serializable-only` shows a dependent write that is refused. But a program that counts on waiting behaves otherwise: it has to be
ready to run a transaction again after 1213.

## When the nightly job is red

The failures we know are listed with their reasons in [`sequelize-known-failures.json`](../scripts/sequelize-known-failures.json), each with its error. The job ends with

| Exit | Means |
|---|---|
| 0 | Only known failures |
| 1 | A new failure, a known one with another error, or a known one that now passes and is still on the list |
| 2 | Not complete: tests did not run and the list does not say why |
| 3 | The setup failed |

On 1 January 2027 it ended with 1: the test with the procedure passes and was still on the list, and the one with the full-text index fails with another error than before.

## Review follow-up: foreign keys and older catalogs

Names with a dot, such as `` `archive.users` ``, are one table name since 0.1.4, and not the table `users` of the database `archive`. Foreign keys, grants and views that 0.1.3 stored with such names
keep their meaning after the upgrade, and 0.1.3 reads them again after going back. [`dotted-names-upgrade-test.js`](../scripts/dotted-names-upgrade-test.js) tries that on two data nodes and a witness, with either
version leading. What to mind during that upgrade: [known faults](known-faults.md#upgrading).

## The badge

It shows passed tests of those that MySQL passes, rounded down.
Prisma, Django, Laravel and Hibernate have not been run.

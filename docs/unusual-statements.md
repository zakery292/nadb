# A limitation: statements that nobody writes

**This is a limitation of nadb, not a list of faults to be worked off. We know of no program that sends these statements.**

- **Where they come from.** A generator of ours puts conditions together to be as difficult as possible: a date compared with
  `TRUE + 0`, a text that is no date inside a subquery's `WHERE`, a day of zero beside a number. Nobody wrote them to get an answer.
- **What we looked at.** The code of one large application was read for such conditions: none of the kinds that change too many rows is
  in it. In Sequelize's own 1,812 tests for MySQL none of those that nadb fails is about this.
- **Why it does not end.** Values of unlike kinds can be combined without limit, and for some of these MySQL has no one answer itself: it
  changes with an index on the column, or with the order in which rows are read. To be the same in all of them is not a goal.
- **What we do.** One is repaired when a real program sends it. Tell us if yours does; [`nadb check`](12-check.md) looks for it.

It is written down because the difference is real: in a few of them a `DELETE` removes rows that MySQL would keep. Compare dates with
dates and numbers with numbers, and you do not meet them. What you are likely to meet is in [known faults](known-faults.md).

## Which rows a write changes

Measured against MySQL 9.7.4 with conditions chosen to be difficult. The counts are in [STATUS](STATUS.md); they do not say how
many statements of a program are wrong. Before a `DELETE` with such a condition, run it as a `SELECT` or on a copy.

- **0.1.1 and older: a prepared `DELETE` or `UPDATE` with a value that is no date or time, bound beside a date or time column, can
  change rows where MySQL refuses.** Since 0.1.2 it is refused (1292) by the node that receives it, counts in [STATUS](STATUS.md). Still
  open: values beside a `YEAR` column, in lists and ranges with a second column, and computed ones.
- **On purpose stricter than MySQL, since 0.1.2:** such a bound value is refused also where MySQL takes it: `2024-02-31`, `2024-05-06x`,
  a number that is no date, `2024-05-06T09:30:00` with a small `t`, `2024-05-06Z` without a time, and also if no row would be reached.
  A date and time in UTC (`2024-05-06T09:30:00.000Z`, `2024-05-06 09:30:00Z`, `2024-05-06 09:30:00 UTC`) is taken beside one value,
  in `WHERE` and in the `ON` of an inner join. In a list of several, in `BETWEEN` and in the `ON` of an outer join it is refused, as
  MySQL mostly does. The `Z` is not read, as in MySQL: the time is taken in the session's time zone. Send a date, not a text.
- **Not checked, as in 0.1.1: values and texts in a subquery's own `WHERE`.** `DELETE FROM a WHERE id NOT IN (SELECT id FROM b WHERE
  d < ?)` with `2024-05-06x` or a text ending in `Z`, and `id IN (SELECT id FROM a WHERE m <> '')` on a `DECIMAL`, can remove rows where
  MySQL refuses.
- **A strict write still runs where MySQL refuses (1292)** when the bad value is worked out (`d <> TRUE + 0`, a `CONCAT` in a range),
  stands in a list with a column (`d NOT IN ('24-5-6', other_day)`), or is a computed text beside a number: `IF(g = 1, 'b-7', i) = 0`.
- **Some ranges and lists of dates take too many or too few rows,** mostly a date with a month or day of zero beside a number, a text
  with a time offset in a list, and `NOT BETWEEN` with NULL, or a text that is no date, on a date or time. Compare a date with dates of its own kind: `'2024-01-31'`.
- **Without strict mode more is wrong:** a prepared `DELETE FROM t WHERE d <=> ?` given a text that is no date deletes the rows
  where `d` is NULL; MySQL deletes none.
- **nadb refuses some strict writes that MySQL runs.** Nothing is changed then. One kind: MySQL accepts the value only because the
  column has an index; nadb gives the answer without one.
- **Sorting by an expression that is a date in one row and a BIT or a number in another is refused (1235).** MySQL's order of such rows
  changes with the order they are read in. Cast both to one type.
- **After a change of its own table a prepared `DELETE` can run where MySQL refuses it.** `DELETE FROM t WHERE tm BETWEEN ? AND
  IF(?, ?, ?)`, with `tm` a `TIME` and a text that is no time among the values: MySQL refuses it (1292) for some values, nadb deletes.
  So in 58 of 232 statements we tried, on 0.1.0 and on the version before it. Prepare the statement again after the change. Found 29 December 2026.
  The other way round it refuses `''` beside a number (1292), if a value of another kind was given before the change; MySQL runs it.

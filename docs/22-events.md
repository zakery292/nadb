# 22. Scheduled events

Status: built, new in 0.1.8; **0.1.7 and older have no events** and refuse them. What is said of MySQL here was tried on 9.7.4 on 2 January 2027, unless it says "not tried".

An event is a body of SQL that the server runs by itself, once at a time or again and again. Nothing has to be switched on, but every node with data has to run 0.1.8 and be up when an event is made (section 5). Two examples:

```sql
CREATE EVENT tidy ON SCHEDULE EVERY 1 HOUR DO DELETE FROM sessions WHERE ends < NOW();

DELIMITER //
CREATE EVENT totals ON SCHEDULE EVERY 1 DAY STARTS '2027-02-01 03:00:00' ON COMPLETION PRESERVE COMMENT 'nightly' DO
BEGIN
  START TRANSACTION;
  DELETE FROM day_totals WHERE day = CURDATE() - INTERVAL 1 DAY;
  INSERT INTO day_totals SELECT DATE(made), SUM(total) FROM orders WHERE made >= CURDATE() - INTERVAL 1 DAY AND made < CURDATE() GROUP BY DATE(made);
  COMMIT;
END//
DELIMITER ;
```

## 1. What is in

```sql
CREATE [DEFINER = account] EVENT [IF NOT EXISTS] [db.]name
  ON SCHEDULE {AT time | EVERY n unit [STARTS time] [ENDS time]}
  [ON COMPLETION [NOT] PRESERVE] [ENABLE | DISABLE | DISABLE ON REPLICA] [COMMENT '...'] DO body
ALTER [DEFINER = account] EVENT name [ON SCHEDULE ...] [ON COMPLETION ...] [RENAME TO name] [ENABLE | DISABLE] [COMMENT '...'] [DO body]
DROP EVENT [IF EXISTS] name
SHOW CREATE EVENT name      SHOW EVENTS [FROM db] [LIKE ... | WHERE ...]      information_schema.EVENTS
```

The units are those of MySQL from `SECOND` to `YEAR`, and the compound ones such as `HOUR_MINUTE`. A body holds what the body of a [procedure](20-procedures.md) may hold, `CALL` too. The rows of a `SELECT` in it go nowhere.

| Refused | Error |
|---|---|
| A unit with `MICROSECOND` | 1235, as in MySQL |
| A schedule made in a session with a named `time_zone` such as `'Europe/Paris'` | 1235: use `SYSTEM`, `UTC` or an offset |
| `RETURN` in the body; an event made in the body of an event | 1313; 1576 |
| What a procedure refuses in its body | as in [doc 20](20-procedures.md), section 1 |
| `GRANT EVENT` | 1064, see section 3 |
| `SET GLOBAL event_scheduler = OFF` | 1235: events always run. To stop one: `ALTER EVENT name DISABLE` |

## 2. When an event runs

**Only the Peacekeeper looks at the clock.** When a moment has come it puts a claim in the log: this event, this moment. Only once a majority has the claim does the body start, on a thread of its own, on that node. Each moment is claimed at most once, and the next Peacekeeper knows all claims.

- **No moment runs twice**, also when the Peacekeeper dies, is stopped for a while or hands over.
- **A run can be lost.** A node that ends between the claim and the end of the body does not finish it, and nobody else does it again: what the body had committed stands, the rest is missing. nadb cannot know how far it came. Write a body so that its next run makes good what is missing, as the first example does.
- **Moments missed while no Peacekeeper could be elected:** of a repeated event only the last one is made up for, and only if it is no more than five minutes old. A one-time event runs however late.
- **An event does not overlap itself.** If it still runs at its next moment, that one starts when it is done, and moments in between are left out. MySQL starts a second one beside it. After a change of the Peacekeeper the old node can still be at a body it had begun while the new one starts the next moment, and a `RENAME` while it runs lets the next moment start beside it.
- At most 16 bodies run at once, whosever they are; more wait. So 16 events that never end, also of one account, hold up all others until they are ended with `KILL`.
- `ALTER EVENT` of any kind keeps what ran: a moment at or before the last one that ran does not run again. An event that is dropped and made anew is a new one: made in the same second as a moment of its schedule, it runs that moment again, as in MySQL.
- Months and years are counted from the start by the calendar: from 31 January each month is the last day of the shorter ones.
- `LAST_EXECUTED` is the moment that was due, not when the body began.
- A moment that passes while the event is `DISABLED` is not made up for after `ENABLE`.
- A one-time event, and a repeated one after its `ENDS`, is dropped once it was claimed; with `ON COMPLETION PRESERVE` it stays as `DISABLED`.

**There is no time limit.** A running event stands in `SHOW PROCESSLIST` of the node that leads, and `KILL` there ends it. `DISABLE` and `DROP EVENT` do not end one that runs.

**The body runs as a connection of its own** with the definer's rights and default roles, autocommit on, the `sql_mode` and time zone of the event. `USER()` is `event_scheduler@localhost`. Each statement is confirmed like a client's. What it leaves open is committed, also after an error, as in MySQL.

**An error goes to the log of that node** (`nadb: event shop.tidy of 'app@%' failed: ...`), and to nobody else. The event goes on at its next moment.

## 3. Rights

nadb has no right `EVENT`. To make, change or drop events, or see them, an account needs both `CREATE ROUTINE` and `ALTER ROUTINE` on the database (else 1044). To name another account as definer it needs `CREATE USER` (else 1227). If the definer is dropped, its events fail with 1449 in the log, if its account is locked with 3118.

## 4. Dumps

`mysqldump` leaves events out unless it is given `--events`. Such a dump, from MySQL or from nadb, loads with the `mysql` client, events included; they start at once. `nadb restore` does not make them: they would change the rows while it compares them. It names them and ends with 1. Load them afterwards from a dump of their own: `mysqldump --no-create-info --no-data --skip-triggers --events`.

## 5. Where it is kept, upgrade and going back

One entry of the catalog for each event, and one for its last claimed moment. `DROP DATABASE` takes them along.

| Situation | What happens |
|---|---|
| Some data node runs 0.1.7 or older, or is down | `CREATE EVENT` is refused (1235) and names the node. Events that are there run, and can be changed and dropped |
| All on 0.1.8, an event made, one node put back to 0.1.7 | It follows. As with [functions](21-functions.md) it cannot read the catalog, so it ends when it is elected |
| All are to go back | Drop all events first |

## 6. Where nadb differs from MySQL on purpose

- A run is lost rather than done twice, and an event does not overlap itself (section 2).
- There is one scheduler for the cluster. `ORIGINATOR` is always 1, and `DISABLE ON REPLICA` is the same as `DISABLE`.
- Errors of a body are not in a table, and warnings of it are nowhere.
- Without an `EVENT` right, the rights to routines stand for it.

## 7. Tests

`crates/nadb-sql/src/events.rs` (when a moment is due, claims), `access.rs` (rights), `crates/nadb/tests/events.rs` (three nodes, each killed in turn: no moment twice), `compat/events.js` (beside MySQL 9.7.4: answers, errors, what is shown, and what the bodies wrote).

Tried by hand, not in an automatic run: a cluster with a node of 0.1.7, a stopped process (`SIGSTOP`) as leader, dumps both ways, `KILL`.

Not tried: a clock that jumps, a change to summer time with `SYSTEM`, thousands of events, a node cut off from the others while it runs a body.

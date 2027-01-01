# 19. Full-text search

Status: a first form, comes with 0.1.6. **0.1.5 has no full-text search**: it refuses `FULLTEXT` in `CREATE TABLE` and `MATCH`, and its `ALTER TABLE ... ADD FULLTEXT INDEX` makes an
ordinary index without saying so.

## 0. Using it

```sql
CREATE TABLE messages (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY f (body));
INSERT INTO messages VALUES (1, 'the red fox'), (2, 'a blue foxglove'), (3, 'green');
SELECT id FROM messages WHERE MATCH(body) AGAINST('red fox*' IN BOOLEAN MODE) ORDER BY id;   -- 1 and 2
```

A row is found if it has **any** of the words. `*` after the last word finds all words that begin so. Words of fewer than 3 or more than 84 characters, and the 36 stop words of InnoDB (`the`, `of`, ...; the
list is in section 1), are not in the index and find nothing.

| | Works | Refused (1235) |
|---|---|---|
| The index | On one column of type `TEXT` or `VARCHAR`, as many on a table as you like, with or without `NOT NULL`, in `utf8mb4_0900_ai_ci`. In `CREATE TABLE`, `ALTER TABLE ... ADD FULLTEXT` or `CREATE FULLTEXT INDEX` | `CHAR`, `TINYTEXT`, `MEDIUMTEXT`, `LONGTEXT`, one index over several columns, other collations, `WITH PARSER` |
| The search | `MATCH(column) AGAINST(text or ? IN BOOLEAN MODE)` in the `WHERE` of a `SELECT`, by itself or joined to other conditions with `AND`; also with joins, `COUNT(*)`, `ORDER BY`, `LIMIT` | Natural language mode (what MySQL does when no mode is written), `WITH QUERY EXPANSION`, `MATCH` in the select list or `ORDER BY` (the score), under `OR` or `NOT`, in a derived table or `WITH`, in `UPDATE` and `DELETE` |
| The text | Words, and one `*` at the very end | The operators `+ - ~ < > ( ) @` and quoted phrases |

One search has one `MATCH`, on one column. `MATCH` on a column without such an index is 1191. To change or delete what a search finds, select the keys first and then use them. A search sees what its own transaction has changed; MySQL's does not
before `COMMIT`. nadb never has the stop words in an index. MySQL 9.7.4 keeps them in a second index that is added to a table with rows, so there `the` finds rows that nadb does not find.

**Upgrading from 0.1.5.**

- An index that 0.1.5 or older made from `ADD FULLTEXT` is an ordinary one and stays so. `SHOW INDEX` says `BTREE`. Make it anew: `ALTER TABLE t DROP INDEX f, ADD FULLTEXT f(body)`.
- An `ALTER TABLE ... ADD FULLTEXT` that 0.1.5 took, on several columns, is refused by 0.1.6.
- **Make no full-text index while versions are mixed.** If a node of 0.1.6 leads, it is refused (1235) until every data node is up and has it. If a node of 0.1.5 still leads, `ALTER TABLE ... ADD FULLTEXT`
  is taken, also through a node of 0.1.6, and makes an ordinary index without a word.
- Before you put a node back to 0.1.5, drop the full-text indexes: a node that cannot read them ends as soon as it should lead, and nothing is written until a node of 0.1.6 leads.

What is known to be slow or wrong: [known faults](known-faults.md#open-the-cluster) (writes that make several 100,000 entries at once).

**The rest of this page is the design**: what was measured on MySQL, how it is built, and what may come later. Where it describes other modes, scores and operators, those are targets and not there.

## 1. What was measured on MySQL

**[First test](../compat/fulltext.js).** Run both SELECTs together on `txt TEXT NULL, FULLTEXT f(txt)`.

```sql
FROM messages m INNER JOIN members x ON x.channel=m.channel
 AND x.user_id=? AND x.left_at IS NULL
INNER JOIN channels c ON c.id=m.channel LEFT JOIN people p ON p.id=m.author
WHERE m.org=? AND m.deleted_at IS NULL
 AND MATCH(m.txt) AGAINST('word word last*' IN BOOLEAN MODE) [AND m.channel=?]
```

* `SELECT m.id,m.txt,p.name` … `ORDER BY m.created_at DESC LIMIT 20 OFFSET n` (also 50).
* `SELECT COUNT(*)` with the same joins and filters, unpaged.

Repeat with bound text, unique times, overlaps, absent people, former members and concurrent edits. See §3 for timings. A query with 200,000 absent words took 519 ms to stop after requesting a 50 ms timeout.

**[MySQL 9.7.4](../compat/mysql-versions.json) measurements** (InnoDB, default parser, all stages). [Public test inputs](https://github.com/mysql/mysql-server/tree/4573da3722ad8cb3395b032b06f990226dd2db4d/mysql-test/suite/innodb_fts/t) number rows by insertion. **B(q)** = `MATCH(columns) AGAINST(q IN BOOLEAN MODE)`, **N(q)** omits `IN BOOLEAN MODE`. IDs use `SELECT id FROM t WHERE B(?)`.

**Words.** After `SET GLOBAL innodb_ft_aux_table='db/t'`, `SELECT WORD,POSITION FROM information_schema.INNODB_FT_INDEX_CACHE` gave byte offsets 0 and 8 for `red` in `red fox red`.

| Text inserted into a FULLTEXT column | Words found |
|---|---|
| `te_t`, `green-iguana`, `test's` | `te_t`, `green`, `iguana`, `test`. See §3 for the word rules. |
| `@1255 minute on 2.1Hz Memory 2GB` | `1255 minute 1hz memory 2gb`. `$x😀y😔$` gave none. |
| `数据库是数据的结构化集合`, `うゐのおくやま` | One token each without ngram. `数据库` missed, `数*` and `うゐのおく*` hit. |
| Runs of 2, 3, 84, 85 `b` characters | Only 3 and 84. Count raw characters before folding stored words. |
| `aaCha`, `aaçha` with `B('aacha')` | Both in 0900_ai_ci, first in 0900_as_ci and 0900_as_cs, neither in utf8mb4_bin (`aaCha` hit first). |

`SELECT value FROM information_schema.INNODB_FT_DEFAULT_STOPWORD` gave 36 rows. `THE` drops, `thé` and `fröm` stay. Ignore case only.

    a about an are as at be by com de en for from how i in is it la of on or
    that the this to was what when where who will with und the www

In `stopword.test`, `SET SESSION innodb_ft_user_stopword_table='test/user_stopword_session'` before CREATE used just `session` (InnoDB, `value VARCHAR(30)`). Of two words present, `N('session')` missed, `N('this')` hit.

**Boolean queries.** First six rows of [basic.test](https://github.com/mysql/mysql-server/blob/4573da3722ad8cb3395b032b06f990226dd2db4d/mysql-test/suite/innodb_fts/t/basic.test#L5-L19), `FULLTEXT(title,body)`.

| Input | Observed answer |
|---|---|
| `DBMS Security` · `+MySQL +YourSQL` · `+MySQL -YourSQL` · `-YourSQL` | Either → 1,6. Both → 5. Exclude → all but 5. Negative alone → none. |
| `ru*` · `+ MySQL - (Well stands)` | Short prefix → 4. Exclude either grouped word → 3–6. |
| `+ MySQL + (>Well < stands)` | `>` lifts 2 to 1.60551929, `<` lowers 1 to −0.39448065. Both match. |
| `MySQL ~YourSQL` | Keeps 5 but lowers its score from 0.60551935 to −0.39448065. `~YourSQL` alone found none. |
| `"following database"` · `"following comparison"@3` · same at 2 | 5, 5, none. Phrase or `@0` needs adjacent words in order. `@N` allows either order in N words. |
| `+-VÐƷWİ` · `IN BOOLEAN MODE WITH QUERY EXPANSION` | Both 1064. |

<div style="break-before: page"></div>

## 2. Results and compatibility

`phrase.test` found `"mysql good database"` in one field, never split across two. In `misc.test`, `"the complicated the phrase structure"` hit 3. `"complicated a phrase structure"` missed. Skip leading stopwords but check internal ones.

In `ft`, use `MATCH(b)` below.

```sql
CREATE TABLE m(id INT PRIMARY KEY, b TEXT, FULLTEXT KEY f(b)) ENGINE=InnoDB;
INSERT INTO m VALUES (1,'red fox red'),(2,'red quick fox'),(3,'fox blue'),
                     (4,'fox red'),(5,''),(6,NULL);
```

| Statement (using §1 notation) | MySQL answer |
|---|---|
| `SELECT N('red'), B('red') FROM m ORDER BY id` | Both columns give 0.1812381148338318, 0.0906190574169159, 0, 0.0906190574169159, 0, 0. `B('')` and `B(NULL)` give six zeros. |
| `SELECT id FROM m ORDER BY N('red') DESC,id` | 1,2,4,3,5,6. Projection and ordering keep nonmatches. |
| `SELECT id FROM m WHERE B('+red') AND id>1 ORDER BY id DESC LIMIT 2` | 4,2. `EXPLAIN FORMAT=TRADITIONAL` gives type fulltext, possible PRIMARY,f, key f, length 0, ref const, rows 1, Using where, no_ranking and filesort. |
| `SHOW INDEX FROM m` and `SELECT * FROM information_schema.statistics WHERE table_schema='ft' AND table_name='m'` | f, non_unique 1, seq 1, b, collation and sub_part NULL, nullable YES, FULLTEXT, visible YES. Cardinality here 6. `SHOW CREATE TABLE m` includes ``FULLTEXT KEY `f` (`b`)``. |
| `SELECT MATCH(b) AGAINST('red' WITH QUERY EXPANSION) FROM m ORDER BY id` | 0.21224624, 0.72714657, 0.03100813, 0.12162719, 0, 0. Search again with terms from the first hits. “fox” brings in 3 and “quick” lifts 2. |

**Rank.** For plain words sum `TF × log10(N/DF)²` once per distinct matched term. TF counts occurrences, DF counts documents, N counts all rows including empty and NULL. At DF=N use `log10(1.0001)` for IDF. In `basic.test`, `N('MySQL')` gives 1.8859283e−9, twice that on 6. `B('MY*')` gives 0.00448187254 on 1–5 and twice that on 6. The prefix counts seven postings (MySQL and mysqld), using the first frequency per row. Multiply in double, round each contribution and running sum to binary32, then widen to DOUBLE. [Ranking algorithm](https://github.com/mysql/mysql-server/blob/4573da3722ad8cb3395b032b06f990226dd2db4d/storage/innobase/fts/fts0que.cc#L3207-L3281).

Match red exactly and random scores to one binary32 step (~7 significant digits). Require exact zero, sign, membership and specified order.

**Binding.** In `basic.test`, `MATCH(body,title) AGAINST('Database')` scored 0.2276446968 on 1 and 5, same as declared order. `MATCH(title)` alone or `MATCH(a,b) AGAINST('request')` with no index → 1191. `MATCH(inhalt) AGAINST(t2.inhalt)` → 1210. `FULLTEXT(t,i)` with INT and TEXT or with mixed character sets → 1283.

**Prepared.** Adapting `fulltext_order_by.test` line 28, `SELECT a,B(?) FROM t1 WHERE a IN(2,7,4) AND B(?) ORDER BY a DESC LIMIT 2` on `message` returned (7, 0.2960100472) for `cool` bound twice. Rebinding to `test*` returned none.

**Deliberate difference.** In MySQL’s `transaction.test`, after inserting 4 in BEGIN, `SELECT id,N('request') FROM t1` gave (4,0). WHERE found 4 only after COMMIT. Editing hid both versions until COMMIT. DELETE hid 8 locally. An open REPEATABLE READ can lose hits others changed. NADB uses normal reads in both plans, including own inserts and edits, excluding own deletes, retaining the snapshot for others. No masks. Test `own_writes` and `repeatable_read_external_change` separately from MySQL comparisons.

**Rolling upgrade.** What a user meets is in section 0.
[14 §5](14-triggers.md) applies with bit 51. Creation, copy and restore require every data peer current and connected (1235 otherwise). Avoid FULLTEXT DDL during rollout. A 0.1.4 node elected with a FULLTEXT table exits. Data survived when 0.1.5 returned. Finish copies and drop FULLTEXT indexes before downgrade.

<div style="break-before: page"></div>

## 3. Implementation and acceptance

**Step 1.** One TEXT or VARCHAR for each index, `utf8mb4_0900_ai_ci`, defaults. Boolean WHERE only. Compile literal or bound text once. OR all terms. NULL or no terms misses.

**Words.** [Generator](../compat/fulltext-words.py) measured `qqq<c>zzz` on 9.7.4 for all 63,488 BMP scalars. [Table v1](../crates/nadb-sql/src/weights/fulltext-v1.bin) has 48,109 word characters, including 603/1065 Mn and 149/260 Mc marks, ² and Ⅷ. U+0371 and sampled supplementary letters split them. Treat all above U+FFFF as separators. Record version 1 in the catalog when creating the index. On storage, count 3–84 raw characters. Of equivalent words the first spelling decides the case-only stoplist test. Query `the` matches `thé`, `ab` matches a + U+0301 + b.

Space, LF and `%` separate terms. Tab, CR, FF and VT stay inside. Keep the first word, skip later parts shorter than three characters and star the last retained part. `node.js*` finds node and nodes. `foo.b*` finds foo and food. `foo b*` finds foo, bar and barrel. NUL ends input. `last *` and `last*.` mean `last*`. Lone `*` and `last**` give 1064. Missing or excluded index gives 1191. Empty `USE INDEX()` still answers here (MySQL 1191). Return 1235 for derived tables, CTEs, `*last`, `foo* bar`, `+ - ~ @ < > ( )`, double quotes, scores, natural mode or unsafe policies.

**Writes.** Preserve FULLTEXT in `IdxDef` and DDL, keeping old fingerprints. One empty value per distinct word and row. For 200 ASCII characters and 20 six-byte words each key takes 6 table/index + 1 type + 6 escaped weights + 2 terminator + 9 integer PK = 24 bytes. INSERT adds 20 puts (660 framed bytes), DELETE 20 tombstones (580). Edit only differences, move all on PK change, none on soft delete.

Cascades, triggers, restore and ALTER use the same postings. CHECK verifies keys and totals. Keep them out of ordinary plans, FK and row counts. Retry heavy writes on a worker and recheck conflicts. One atomic [batch](02-write-path.md) per [log entry](07-storage-engine.md), 63 MiB limit (1197). Applying a large entry can still delay heartbeats.

**Storage cost.** At 1M rows, writing prebuilt keys before logging took 33 µs/message foreground, 209 µs including background work (~4,800/s on one core). `KEY(txt(100))` took 4.37 and 28.55 µs. Keep one key per word and row for step 1. Later, grouping many row IDs under one word key could reduce compaction writes.

**Plans.** Cost page and count separately with `Reader::about` or `rough`. Union posting ranges, deduplicate PKs and recheck visible text. For broad prefixes scan by org, optional channel, deletion and time. Preserve join multiplicity. Stop an ordered page after OFFSET + LIMIT hits. COUNT must finish. At 1M messages one hit each means 24 MB of keys, up to 1M fetches and 3M probes. Scanning reads 200 MB of text, or 0.2 MB in one 1,000-row channel.

**Joined timings.** 1M rows through both SQL ports, 100 warm pairs after `775ef01`. Nine samples were unstable. Answers agreed. Only the rare page missed the 2× median target.

    Median / p99 (ms)     NADB                  MySQL 9.7.4
    Rare page             1.734 / 4.989         0.657 / 4.041
    Rare count (20)       1.319 / 4.678         0.988 / 4.018
    Channel page          1.979 / 5.919      2321.313 / 2418.438
    Channel count (334)   9.263 / 13.794     2226.160 / 2397.621
    ma* page              3.681 / 10.708     1998.020 / 2309.010
    ma* count (275757) 1400.900 / 1858.453   2910.097 / 2995.162

First rare page/count after ADD FULLTEXT took 8.906/7.450 ms vs 12.607/12.282. That ALTER took 131.6 s vs 67.3 s. Earlier mixed-version and 1M-row ALTER trials preceded `775ef01`. ADD FULLTEXT then took 113 s vs 23 s for ADD KEY. Worst unrelated write was 69.5 vs 66.3 ms. Parity remains unproven.

**Prototypes.** Early searches used bare storage without SQL or joins against MySQL’s full server. Durable insert targets were at least half MySQL’s rate and at most twice its p99 on the same disk.

At 1/32 clients for 65 s, the 20-key ASCII prototype (one byte less per key) reached 3,673/5,579 inserts/s vs MySQL’s 2,205/5,349. P99 was 0.675/35.436 vs 0.711/67.405 ms. Disk bytes/message through shutdown were 8,659/5,384 vs 20,725/17,518. MySQL also wrote its binlog (`sync_binlog=1`). After 10 s idle NADB had flushed all commits with 814/458 entries awaiting checkpoint. MySQL cached 49,840/600 postings.

**Tests.** Compare plans, results, errors and rebinding on public and seeded inputs. Kill leaders during writes and ALTER. Check replay, snapshot transfer, restore, checksums, absent peers, mixed versions and downgrade.

**Later.** Step 2 adds fields, operators, phrases, natural mode and ranking. Retokenize for phrases and TF. Count DF from postings and N from rows before filters at one snapshot. Step 3 adds expansion, collations and frozen stoplists. Plugin parsers and MATCH in writes stay at 1235.

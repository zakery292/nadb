Word splitting is built. Performance figures come from disposable prototypes.

# 19. Full-text search for 0.1.5

**1. First test.** Run both SELECTs together on `txt TEXT NULL, FULLTEXT f(txt)` with and without channel.

```sql
FROM messages m INNER JOIN members x ON x.channel=m.channel
 AND x.user_id=? AND x.left_at IS NULL
INNER JOIN channels c ON c.id=m.channel LEFT JOIN people p ON p.id=m.author
WHERE m.org=? AND m.deleted_at IS NULL
 AND MATCH(m.txt) AGAINST('word word last*' IN BOOLEAN MODE) [AND m.channel=?]
```

* `SELECT m.id,m.txt,p.name` … `ORDER BY m.created_at DESC LIMIT 20 OFFSET n` (also 50).
* `SELECT COUNT(*)` with the same joins and filters, unpaged.

Repeat with `AGAINST(? IN BOOLEAN MODE)` and unique `created_at`. Include overlaps, former members, missing people and other organisations. Allow separate snapshots during edits, inserts and soft deletes.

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

**Rolling upgrade.** At `9de6dae` inline CREATE returned 1235. Both ALTER ADD and CREATE FULLTEXT INDEX stored ordinary BTREE keys because `alter::index_sql` prints KEY. Their original intent is lost. Keep them ordinary until an explicit `ALTER TABLE t DROP INDEX f, ADD FULLTEXT f(b)` rebuilds them.

Follow [14 §5](14-triggers.md) with bit 51 on each current data connection (exclude witnesses). A 0.1.5 leader returns 1235 before FULLTEXT creation, copy or restore if any data peer is old or absent. Existing indexes keep working. A 0.1.4 leader can still strip the kind, so issue no new FULLTEXT DDL during rollout. Keep an incompatible catalog marker from copy start or creation through the last index and pending copy, atomically. Old nodes fail before serving SQL. Finish copies and drop these indexes before downgrade.

<div style="break-before: page"></div>

## 3. Implementation and acceptance

**Step 1.** One nullable TEXT, `utf8mb4_0900_ai_ci`, default parser/settings. CREATE, ALTER, DROP, SHOW, STATISTICS and EXPLAIN. Boolean WHERE conjunct only. Compile literal or bound text per execution. OR all terms. NULL or no terms misses.

**Words.** [Generator](../compat/fulltext-words.py) measured `qqq<c>zzz` on 9.7.4 for all 63,488 BMP scalars. [Table v1](../crates/nadb-sql/src/weights/fulltext-v1.bin) has 48,109 word characters, including 603/1065 Mn and 149/260 Mc marks, ² and Ⅷ. U+0371 and sampled supplementary letters split them. Treat all above U+FFFF as separators. Record version 1 in the catalog when creating the index. On storage, count 3–84 raw characters. Of equivalent words the first spelling decides the case-only stoplist test. Query `the` matches `thé`, `ab` matches a + U+0301 + b.

Split at spaces first. Keep the first word, discard later parts shorter than three characters and star the last retained part. `node.js*` finds node and nodes, excludes json. `foo.b*` finds foo and food. `bar.foo.b*` adds bar. Standalone short prefixes survive, including one letter. `foo b*` finds foo, bar and barrel. NUL ends input. `last *` means `last*`. Return 1064 for `last**` or lone `*`, 1191 for missing index, 1235 for `*last`, `foo* bar`, other deferred operators (`+ - ~ @ < > ( )`), double quotes, projected or ordered scores, natural mode or unsafe policies. Never strip operators on the server.

**Writes.** Keep `IndexKind::Fulltext` in `IdxDef` and DDL. Preserve old fingerprints. Each distinct word gets an empty value under table/index prefix, escaped collation weights, terminator and PK (including hidden keys). No positions or shared counters.

For 200 ASCII characters assume 20 distinct indexed words averaging six encoded bytes. Integer PK gives 6 + 6 + 2 + 9 = 23 bytes per key. INSERT adds **20 puts, 640 bytes** including batch framing. DELETE adds 20 tombstones (560 bytes). Edit only the difference. Move all on PK change. Soft deletes leave postings intact.

Generalize `exec::index_entry` across all writes, cascades, triggers, `entries_moved`, restore and ALTER copy. Force rebuild in `rows_stay`. Check keys and totals in `upkeep`. Exclude FULLTEXT from ordinary ranges, ordering, FK and `count_range`. Use the row’s batch and log ([02](02-write-path.md), [07](07-storage-engine.md)). Followers apply bytes. Backup keeps its format. Tokenize on workers. Reject oversized batches atomically (63 MiB, 1197).

**Plan page and count independently.** Extend `plan_for_cost` and `join::first`. Estimate the entire union with `Reader::about`, falling back to `rough` for recording readers returning None. Cost fetches, joins, tokenization, sort and OFFSET + LIMIT. Show the choice in EXPLAIN.

* For selective searches union exact and `form_start` prefix ranges. Deduplicate PKs before joins. Verify visible text through the same tokenizer. Track SERIALIZABLE dependencies. At the memory cap switch to scanning before emitting rows.
* For broad prefixes try `(org,channel,deleted_at,created_at)` or its channel-free variant backwards. Test each text. Preserve LEFT JOIN and multiplicity. Stop after enough ordered, filtered, joined rows. Otherwise sort with bounded top-k or spill.
* COUNT finishes all joins. At 1M messages, one matching word each means 23 MB of keys, up to 1M fetches and 3M unique probes. All 20 matching means 460 MB. Scanning reads 200 MB of text or 0.2 MB for 1,000 channel rows, plus overhead.

**Budget.** At 1M 200-character messages on one warm machine, page and COUNT each ≤2× MySQL’s median for a rare word, a common word in one 1,000-row channel and a common prefix across all channels. At 1 and 32 clients require ≥½ MySQL’s insert rate and ≤2× its p99. Use the MySQL port, one distinct message per autocommit, full-text indexing on both sides, durable commits on the same disk and at least a minute per run. Record pending work and disk bytes per message.

**First measurements.** 1M 198-character rows, same IDs and counts. Bare posting walk, fetch and page sort vs MySQL page/count medians (ms, nine warm runs) were 0.06/0.06 vs 0.87/0.52 for rare, 275/267 vs 1,455/1,367 for channel and 345/320 vs 1,353/1,302 for prefix. No joins or NADB SQL. The channel index cut 333,333 fetches to 60/1,000.

**Verification.** Compare public cases and seeded random texts and Boolean queries on 9.7.4. Force both plans. Check IDs, order, errors, metadata, rebinding, rollback, concurrent edits, one- and two-character prefixes and later scores. Kill leaders during writes and ALTER. After replay, snapshot transfer and restores, CHECK and compare checksums and searches at one log position. Test both leaders with real 0.1.4, absent peers, refused restore, legacy rebuild and downgrade.

**Later.** Step 2 adds fields, operators, phrases, natural mode and ranking. Retokenize each field for phrases and TF. Count DF from postings and N from rows before filters at one snapshot. Step 3 adds expansion, collations and frozen stoplists. Keep plugin parsers and MATCH in writes at 1235.

Nothing of this design is built.

# 19. Full-text search for 0.1.5

## 1. What MySQL returned

Measured on **MySQL 9.7.4** ([image](../compat/mysql-versions.json)), InnoDB, default parser. [Public test inputs](https://github.com/mysql/mysql-server/tree/4573da3722ad8cb3395b032b06f990226dd2db4d/mysql-test/suite/innodb_fts/t) use insertion order for row numbers. Write **B(q)** for `MATCH(columns) AGAINST(q IN BOOLEAN MODE)` and **N(q)** for natural mode, omitting `IN BOOLEAN MODE`. Search examples give IDs from `SELECT id FROM t WHERE B(?)` unless marked N. Ignore tie order.

**Words.** After `SET GLOBAL innodb_ft_aux_table='db/t'`, `SELECT WORD,POSITION FROM information_schema.INNODB_FT_INDEX_CACHE` (also `…INDEX_TABLE` after flush) shows words and byte offsets. In `red fox red`, `red` starts at 0 and 8.

| Text inserted into a FULLTEXT column | Words found |
|---|---|
| `te_t`, `green-iguana`, `test's` | `te_t`, `green`, `iguana`, `test`. Runs of letters, digits and underscore. Hyphens, emoji and apostrophes split words. |
| `@1255 minute on 2.1Hz Memory 2GB` | `1255 minute 1hz memory 2gb`. `$x😀y😔$` gave none. |
| `数据库是数据的结构化集合`, `うゐのおくやま` | One token each without ngram. `数据库` missed, `数*` and `うゐのおく*` hit. |
| Runs of 2, 3, 84, 85 `b` characters | Only 3 and 84. `SELECT @@innodb_ft_min_token_size,@@innodb_ft_max_token_size` → 3, 84 characters. |
| `aaCha`, `aaçha` with `B('aacha')` | Both under utf8mb4_0900_ai_ci, first under 0900_as_ci **and** 0900_as_cs, neither under utf8mb4_bin. Binary `aaCha` hit the first. |

`SELECT value FROM information_schema.INNODB_FT_DEFAULT_STOPWORD` returned 36 rows, including the second `the` below. `B('+from')` found nothing in “MySQL from Tutorial”.

    a about an are as at be by com de en for from how i in is it la of on or
    that the this to was what when where who will with und the www

`stopword.test` put just `session` in `test.user_stopword_session(value VARCHAR(30))` (InnoDB). `SET SESSION innodb_ft_user_stopword_table='test/user_stopword_session'` before index creation replaced the default list. On a row containing both, `N('session')` missed and `N('this')` hit. An absent server list gave 1231.

**Boolean queries.** First six rows of [basic.test](https://github.com/mysql/mysql-server/blob/4573da3722ad8cb3395b032b06f990226dd2db4d/mysql-test/suite/innodb_fts/t/basic.test#L5-L19), `FULLTEXT(title,body)`.

| Input | Observed answer |
|---|---|
| `DBMS Security` · `+MySQL +YourSQL` · `+MySQL -YourSQL` · `-YourSQL` | Either → 1,6. Both → 5. Exclude → all except 5. Negative alone → none. |
| `ru*` · `+ MySQL - (Well stands)` | Short prefix → 4. Exclude either grouped word → 3–6. |
| `+ MySQL + (>Well < stands)` | 2 scores 1.60551929, 1 scores −0.39448065. `>` raises, `<` lowers. Negative still matches. |
| `MySQL ~YourSQL` | Keeps 5 but lowers its score from 0.60551935 to −0.39448065. `~YourSQL` alone found none. |
| `"following database"` · `"following comparison"@3` · same at 2 | 5, 5, none. A phrase needs adjacent words in order. `@N` permits either order in N words. `@0` means phrase. |
| `+-VÐƷWİ` · `IN BOOLEAN MODE WITH QUERY EXPANSION` | Both 1064. |

`phrase.test` found `"mysql good database"` in one field, never split across two. In `misc.test`, `"the complicated the phrase structure"` hit 3. `"complicated a phrase structure"` missed. Skip leading stopwords but check internal ones.

<div style="break-before: page"></div>

## 2. Results and compatibility

On the pinned server in database `ft`, use `MATCH(b)` for the following six rows.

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

**Comparison rule.** Match the red example exactly. Allow one binary32 step (about seven significant digits) for random scores. Require exact zero, sign, membership and specified order. Break ties in LIMIT tests.

**Binding.** In `basic.test`, `MATCH(body,title) AGAINST('Database')` scored 0.2276446968 on 1 and 5, same as declared order. `MATCH(title)` alone or `MATCH(a,b) AGAINST('request')` with no index → 1191. `MATCH(inhalt) AGAINST(t2.inhalt)` → 1210. `FULLTEXT(t,i)` with INT and TEXT or with mixed character sets → 1283.

**Prepared search.** In `fulltext_order_by.test` line 28 with parameters and LIMIT added, `SELECT a,B(?) FROM t1 WHERE a IN(2,7,4) AND B(?) ORDER BY a DESC LIMIT 2` on `message` returned (7, 0.2960100472) for `cool` bound twice. Rebinding to `test*` returned none.

**Visibility.** In `transaction.test` (`a,b`), after inserting row 4 containing “request” inside BEGIN, `SELECT id,N('request') FROM t1` showed (4,0). WHERE found none until COMMIT, then 4. Updating the text to “query performace …” (fixture spelling) hid 4 for both searches until COMMIT, then only the new words hit. In the two-session DELETE case, `B('+Mне')` gave the deleting session 4, the other 4 and 8, then the other just 4 after COMMIT.

**Rolling upgrade.** At `9de6dae` inline CREATE returned 1235. Both ALTER ADD and CREATE FULLTEXT INDEX stored ordinary BTREE keys because `alter::index_sql` prints KEY. Their original intent is lost. Keep them ordinary until an explicit `ALTER TABLE t DROP INDEX f, ADD FULLTEXT f(b)` rebuilds them.

Follow [14 §5](14-triggers.md) with a new feature bit on the current connection from every data node, excluding witnesses. A 0.1.5 leader returns 1235 before FULLTEXT creation, copy or restore if any data peer is old or absent. Existing indexes keep working. A 0.1.4 leader can still strip the kind, so issue no new FULLTEXT DDL during rollout. Include an incompatible catalog marker atomically from copy start or creation until the last index and pending copy are gone. Old nodes must fail catalog load before serving SQL. Finish copies and drop these indexes before downgrade.

<div style="break-before: page"></div>

## 3. How to build it

**Writes.** Preserve `IndexKind::Fulltext` in `IdxDef`, stored CREATE and ALTER output. Under the usual six-byte table/index prefix store `00 | PK → empty` for every document and `01 | escaped word | PK → varint TF` once per distinct word across fields. Use the encoded PK (including hidden keys) and escaped collation weights. Version tokenization and folding in the catalog. Preserve older fingerprints. Omit positions. For phrases retokenize each candidate field separately, retaining skipped words.

For 200 characters, assume 20 distinct indexed words averaging six ASCII bytes, one-byte counts and an integer PK. Budget **21 extra puts, 705 bytes** in `Batch::encode` before replication or compaction. Each word costs 34 (6 prefix + 1 tag + 6 word + 2 terminator + 9 PK + 1 TF + 9 framing), the marker 25. DELETE costs 601 bytes (21 tombstones). UPDATE writes the difference, moving every entry if the PK changes.

Generalize `exec::index_entry` to emit zero or more entries for every write path, including prepared batches, cascades, triggers, `entries_moved`, dump restore and ALTER copy. Compare kinds in `rows_stay` so ALTER rebuilds under the copy protocol, blocking writes only to that table. Count expected entries and check their values in `upkeep`. Exclude FULLTEXT from ordinary access, ordering, FK and `count_range`. Use the row’s own batch, log position, rollback and snapshot ([02](02-write-path.md), [07](07-storage-engine.md)). Followers apply bytes. Raw backup and restore keep the same format. Tokenize large inputs on workers. Reject oversized batches atomically (63 MiB, 1197).

**Read.** Bind MATCH to a complete indexed column set. Type `?` as text at prepare. Compile one tree per distinct expression per execution. In `plan_for_cost` compare posting and ordinary ranges by estimated bytes (`rough`), row fetches, sorting and LIMIT. Trace the choice in EXPLAIN without reading rows.

For `WHERE room=? AND MATCH(b) AGAINST(? IN BOOLEAN MODE) ORDER BY id DESC LIMIT ?`, scan the rarest required word in reverse PK order. Probe other required words by PK and subtract exclusions. With no required word, merge alternatives once per PK. Use `form_start` and verify prefixes. Merge expanded lists by PK or fall back to scanning rows at the memory cap. Never narrow SQL OR to one branch.

For a word in millions of rows, prefer scanning a `(room,id)` index backwards and testing each row. Filter before LIMIT. Stop early only in proven order. Otherwise use bounded top-k or spill sort. Skip scoring when only membership affects the result. When rank matters, count markers and term postings once per statement at the same snapshot before filtering. A cold common term can take a full pass. No shared counter to lock.

**Transactions.** Read committed postings at the isolation snapshot. In every plan, hide this transaction’s new, deleted or text-edited PKs from MATCH, even for unchanged terms. Restore the mask on rollback to savepoint. Read rows through the normal policy and transaction reader. Track SERIALIZABLE dependencies. Publish together at COMMIT.

### Steps and acceptance

1. One FULLTEXT on one or more CHAR/VARCHAR/TEXT columns under `utf8mb4_0900_ai_ci`. CREATE, ALTER, DROP, SHOW, STATISTICS, EXPLAIN and single-table Boolean SELECT (literal and prepared). Include optional words, `+`, `-`, suffix `*`, phrases, scores, ordinary filters, ORDER BY and LIMIT. Return 1235 for valid deferred forms, including policy-bound searches until counts respect visibility. Preserve §1–2 errors.
2. Add natural mode, weights, groups, proximity, other measured collations and multiple indexes.
3. Add expansion and versioned custom stoplists frozen at build. Still refuse plugin parsers and MATCH in joins or writes (1235).

Replay public cases and compare seeded random texts and Boolean trees on both engines, literal and prepared. Include punctuation, Unicode, stops, bounds, NULL, invalid syntax and changed bindings. Compare keys, order, scores, errors and metadata through concurrent edits, deletes, savepoints and rollback. Measure insert p99 and rows read for rare/common terms at a million rows. Kill leaders during writes and ALTER. After replay, snapshot transfer and each restore path, run CHECK and compare row checksums and searches across data nodes at one log position. Test both versions leading, an absent node, refused restore, upgrade, legacy rebuild and downgrade.

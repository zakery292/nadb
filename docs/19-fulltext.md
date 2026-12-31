Nothing of this design is built.

# 19. Full-text search for 0.1.5

**1. First test.** Run both SELECTs together, with and without channel, with `txt TEXT NULL, FULLTEXT f(txt)`.

```sql
FROM messages m INNER JOIN members x ON x.channel=m.channel
 AND x.user_id=? AND x.left_at IS NULL
INNER JOIN channels c ON c.id=m.channel LEFT JOIN people p ON p.id=m.author
WHERE m.org=? AND m.deleted_at IS NULL
 AND MATCH(m.txt) AGAINST('word word last*' IN BOOLEAN MODE) [AND m.channel=?]
```

* `SELECT m.id,m.txt,p.name` … `ORDER BY m.created_at DESC LIMIT 20 OFFSET n` (also 50).
* `SELECT COUNT(*)` with the same joins and filters, unpaged.

Repeat with `AGAINST(? IN BOOLEAN MODE)`. Compare with MySQL on fixed data with unique `created_at`. Include overlapping hits, former members, missing people and other organisations. Allow separate snapshots during inserts, edits and soft deletes.

**[MySQL 9.7.4](../compat/mysql-versions.json) measurements** (InnoDB, default parser, all stages). [Public test inputs](https://github.com/mysql/mysql-server/tree/4573da3722ad8cb3395b032b06f990226dd2db4d/mysql-test/suite/innodb_fts/t) number rows by insertion. **B(q)** = `MATCH(columns) AGAINST(q IN BOOLEAN MODE)`, **N(q)** omits `IN BOOLEAN MODE`. IDs use `SELECT id FROM t WHERE B(?)`.

**Words.** After `SET GLOBAL innodb_ft_aux_table='db/t'`, `SELECT WORD,POSITION FROM information_schema.INNODB_FT_INDEX_CACHE` gave byte offsets 0 and 8 for `red` in `red fox red`.

| Text inserted into a FULLTEXT column | Words found |
|---|---|
| `te_t`, `green-iguana`, `test's` | `te_t`, `green`, `iguana`, `test`. Letters, digits, `_` form words. Hyphens, apostrophes and emoji split them. |
| `@1255 minute on 2.1Hz Memory 2GB` | `1255 minute 1hz memory 2gb`. `$x😀y😔$` gave none. |
| `数据库是数据的结构化集合`, `うゐのおくやま` | One token each without ngram. `数据库` missed, `数*` and `うゐのおく*` hit. |
| Runs of 2, 3, 84, 85 `b` characters | Only 3 and 84. These are the inclusive limits. |
| `aaCha`, `aaçha` with `B('aacha')` | Both in 0900_ai_ci, first in 0900_as_ci and 0900_as_cs, neither in utf8mb4_bin (`aaCha` hit first). |

`SELECT value FROM information_schema.INNODB_FT_DEFAULT_STOPWORD` gave 36 rows. `B('+from')` missed “MySQL from Tutorial”.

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

**Visibility.** In `transaction.test` (`a,b`), after inserting row 4 containing “request” inside BEGIN, `SELECT id,N('request') FROM t1` showed (4,0). WHERE found none until COMMIT, then 4. Updating the text to “query performace …” (fixture spelling) hid 4 for both searches until COMMIT, then only the new words hit. In the two-session DELETE case, `B('+Mне')` gave the deleting session 4, the other 4 and 8, then the other just 4 after COMMIT.

**Rolling upgrade.** At `9de6dae` inline CREATE returned 1235. Both ALTER ADD and CREATE FULLTEXT INDEX stored ordinary BTREE keys because `alter::index_sql` prints KEY. Their original intent is lost. Keep them ordinary until an explicit `ALTER TABLE t DROP INDEX f, ADD FULLTEXT f(b)` rebuilds them.

Follow [14 §5](14-triggers.md) with a new feature bit on the current connection from every data node, excluding witnesses. A 0.1.5 leader returns 1235 before FULLTEXT creation, copy or restore if any data peer is old or absent. Existing indexes keep working. A 0.1.4 leader can still strip the kind, so issue no new FULLTEXT DDL during rollout. Include an incompatible catalog marker atomically from copy start or creation until the last index and pending copy are gone. Old nodes must fail catalog load before serving SQL. Finish copies and drop these indexes before downgrade.

<div style="break-before: page"></div>

## 3. Implementation and acceptance

**Step 1 covers §1’s two queries.** One FULLTEXT on nullable TEXT, `utf8mb4_0900_ai_ci`, default parser, lengths and stopwords. Support CREATE, ALTER, DROP, SHOW, STATISTICS and EXPLAIN. Accept MATCH only as a Boolean WHERE conjunct. Bind `?` as text. Compile once per execution. Any exact word OR the final prefix suffices. Keep a starred prefix even at one or two characters or a stopword. Only indexed words can match. NULL text or no searchable terms yield no hits.

The caller removes operators and adds the final star. Never strip operators on the server. Return 1235 for every unsupported form, including `+ - ~ @ < > ( )`, double quotes, other wildcards, projected or ordered scores and natural mode. Preserve 1064 for malformed syntax and 1191 for no matching index. Reject unsafe policy contexts with 1235.

**Writes.** Preserve `IndexKind::Fulltext` in `IdxDef` and emitted DDL. Version word rules and folding in the catalog. Preserve old fingerprints. Under the six-byte table/index prefix store one empty value per distinct indexed word keyed by escaped collation weights, terminator and encoded PK (including hidden keys). No positions or shared counters.

For 200 ASCII characters assume 20 distinct indexed words averaging six encoded bytes. With integer PK each key costs 6 + 6 + 2 + 9 = 23 bytes. INSERT adds **20 puts, 640 bytes** including 9 bytes each in `Batch::encode`, before replication or compaction. DELETE adds 20 tombstones (560 bytes). Edit only the difference. A PK change moves all words. Changing only `deleted_at` leaves postings intact.

Generalize `exec::index_entry` to emit zero or more entries across ordinary and prepared writes, cascades, triggers, `entries_moved`, restore and ALTER copy. Check kind in `rows_stay` to force rebuild. Check expected keys and totals in `upkeep`. Exclude FULLTEXT from ordinary ranges, ordering, FK and `count_range`. Use the row’s batch and log ([02](02-write-path.md), [07](07-storage-engine.md)). Followers apply bytes. Backup and restore need no new format. Tokenize on workers. Reject oversized batches atomically (63 MiB, 1197).

**Choose separately for page and count.** Extend `plan_for_cost` and join planning including `join::first`. Compare range bytes (`Reader::about`), distinct row fetches, join probes, tokenization, sorting and OFFSET + LIMIT. Estimate the whole union, even when one term is rare. Show the chosen path in EXPLAIN.

* For a selective search, union all exact ranges and the `form_start` prefix range. Deduplicate message PKs before joins. Verify against visible text. If candidates exceed memory, switch to scanning before emitting anything.
* For a broad prefix in a small channel, scan `(org,channel,deleted_at,created_at)` backwards and test each text with the same tokenizer. Consider `(org,deleted_at,created_at)` without channel. Apply all filters and joins, preserving LEFT JOIN and multiplicity. Stop only after enough joined rows in proven order. Otherwise sort with bounded top-k or spill.
* COUNT must finish every qualifying join. At one million 200-byte messages, one matching word each means 1M postings (23 MB of keys), up to 1M row fetches and up to 3M join probes assuming unique lookups. All 20 words matching means 20M postings (460 MB). Prefer scanning up to 200 MB of text, or 0.2 MB for 1,000 channel rows. Estimates exclude storage overhead.

**Visibility.** Use committed postings at the isolation snapshot. In both paths mask own inserts, deletes and text edits even for unchanged terms. Undo on savepoint rollback. Read through normal transaction and policy checks, track SERIALIZABLE dependencies and publish together at COMMIT.

**Step 2.** Add multiple columns, operators, phrases (retokenize each field separately), natural mode and ranking. Compute TF per hit from text. Count DF from postings and N from base rows at the same snapshot before filters.

**Step 3.** Add expansion, more collations and frozen custom stoplists. Keep plugin parsers and MATCH in writes at 1235.

**Verification.** After §1 compare public cases and seeded random texts and Boolean queries with 9.7.4. Check keys, order, errors, metadata and later scores. Force both plans on the same data. Check one- and two-character prefixes, NULL, stopwords, Unicode, boundaries, rebinding, rollback and concurrent edits. Measure insert p99 and reads per plan at 1M rows. Kill leaders during writes and ALTER. After replay, snapshot transfer and restores, CHECK and compare checksums and searches across nodes at one log position. Exercise both versions leading, absent peers, refused restore, legacy rebuild and downgrade.

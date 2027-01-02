# 19. Full-text search

Status: Boolean search without operators since 0.1.6. **In 0.1.8**: natural language mode, scores, the operators of the Boolean mode, and one index over several columns. **0.1.5 has no full-text search**: it refuses `FULLTEXT` in
`CREATE TABLE` and `MATCH`, and its `ALTER TABLE ... ADD FULLTEXT INDEX` makes an ordinary index without saying so.

## 0. Using it

```sql
CREATE TABLE messages (id INT PRIMARY KEY, title VARCHAR(80), body TEXT, FULLTEXT KEY f (body), FULLTEXT KEY both_of (title, body));
INSERT INTO messages VALUES (1, 'Seen', 'the red fox'), (2, 'Red', 'a blue foxglove'), (3, NULL, 'green');
SELECT id FROM messages WHERE MATCH(body) AGAINST('red fox*' IN BOOLEAN MODE) ORDER BY id;   -- 1 and 2
SELECT id, MATCH(body) AGAINST('red fox') AS score FROM messages
 WHERE MATCH(body) AGAINST('red fox') ORDER BY score DESC LIMIT 10;                           -- the best first
SELECT id FROM messages WHERE MATCH(title, body) AGAINST('+red +blue' IN BOOLEAN MODE);      -- 2
```

Without a mode, or with `IN NATURAL LANGUAGE MODE`, a row is found if it has **any** of the words, and its score says how well it fits. Words of fewer than 3 or more than 84 characters, and the 36 stop words of
InnoDB (`the`, `of`, ...; the list is in section 1), are not in the index and find nothing.

`IN BOOLEAN MODE` takes operators:

| | |
|---|---|
| `red fox` | Any of the words |
| `+red -fox` | With `red`, without `fox` |
| `fox*` | Every word that begins so |
| `"red fox"` · `"red fox"@5` | These words in this order, side by side · all of them within 5 words, in any order |
| `+red +(fox bird)` | `red`, and one of the two |
| `+red >fox <bird ~old` | Found by `red`. `fox` adds 1 to the score, `bird` and `old` take 1 from it |

| | Works | Refused (1235) |
|---|---|---|
| The index | On one to 16 columns of type `TEXT` or `VARCHAR`, as many on a table as you like, with or without `NOT NULL`, in `utf8mb4_0900_ai_ci`. In `CREATE TABLE`, `ALTER TABLE ... ADD FULLTEXT` or `CREATE FULLTEXT INDEX` | `CHAR`, `TINYTEXT`, `MEDIUMTEXT`, `LONGTEXT`, other collations, `WITH PARSER` |
| The search | `MATCH(columns) AGAINST(text or ?)` anywhere in a `SELECT`: in the select list, `WHERE` (also `MATCH ... > 0.5`, under `OR` and `NOT`), `ORDER BY`, `HAVING`, `GROUP BY` and `ON`, in joins, subqueries, derived tables and `WITH` | `WITH QUERY EXPANSION`. `MATCH` in `UPDATE`, `DELETE`, `INSERT ... SELECT`, `CREATE TABLE ... SELECT`, `SELECT ... FOR UPDATE` (also in a subquery of these) and views, on the columns of a derived table, and on a table with a row policy |

`MATCH` names just the columns of one index, in any order; without such an index it is 1191. The columns are one text, but a phrase must stand within one of them, as in MySQL. To change or delete what a search finds, select the keys first and then use them. nadb never has the stop words in an index. MySQL 9.7.4 keeps them in a second
index that is added to a table with rows, so there `the` finds rows that nadb does not find.

**A search sees what its own transaction has changed**, and the score counts it; MySQL's does not before `COMMIT`.

**The order without `ORDER BY`** is that of MySQL: the best score first. A Boolean search with a `LIMIT`, where nothing else asks for the score, gives the first rows of the table instead, in both. Rows of one
score come in the order of the primary key here, and in the order they were inserted in MySQL. After `DISTINCT` or `UNION` nadb does not sort by the score. Say `ORDER BY` where it matters.

How near the scores are to MySQL's, and what a search costs: section 4.

**Upgrading from 0.1.5.**

- An index that 0.1.5 or older made from `ADD FULLTEXT` is an ordinary one and stays so. `SHOW INDEX` says `BTREE`. Make it anew: `ALTER TABLE t DROP INDEX f, ADD FULLTEXT f(body)`.
- An `ALTER TABLE ... ADD FULLTEXT` that 0.1.5 took, on several columns, is refused by 0.1.6.
- **Make no full-text index while versions are mixed.** If a node of 0.1.6 leads, it is refused (1235) until every data node is up and has it. If a node of 0.1.5 still leads, `ALTER TABLE ... ADD FULLTEXT`
  is taken, also through a node of 0.1.6, and makes an ordinary index without a word.
- Before you put a node back to 0.1.5, drop the full-text indexes: a node that cannot read them ends as soon as it should lead, and nothing is written until a node of 0.1.6 leads.

**Upgrading from 0.1.6 or 0.1.7.** The indexes stay as they are. While versions are mixed a node of 0.1.7 or older that leads refuses the new forms of `MATCH` (1235). An index over several columns, `CREATE PROCEDURE` and
`CREATE TRIGGER` with a `MATCH` inside, and a restore of one of these, are refused (1235) until every data node has 0.1.8: older ones would end over them ([test](../scripts/fulltext-mixed.js)). Drop them before you put a node back to an older version.

What is known to be slow or wrong: [known faults](known-faults.md#open-the-cluster) (writes that make several 100,000 entries at once).

**The rest of this page is the design**: what was measured on MySQL, how it is built (section 3 as it was for 0.1.6), the scores (section 4), and what may come later.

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

**Later.** Query expansion, other collations and frozen stoplists. Plugin parsers and MATCH in writes stay at 1235.

## 4. Scores and operators (0.1.8)

**Nothing new is stored.** The index still has one entry for each word and row, also over several columns (one entry for a word that is in two of them). How often a word stands in a text is counted in the text when the row is read. Writes cost what they did.

**The counts.** A score is the sum of `TF × log10(N/DF)²` over the words (section 2). N is the number of rows of the table, DF that of the rows with the word. Both are counted for each search, by the same reader that then
reads the rows: they belong to one state, with the transaction's own changes in it. As InnoDB, a word that is named twice has twice its DF, a prefix has the entries of all its words, and each addition is rounded to
`FLOAT`.

**The operators** are run for one text at a time, in InnoDB's order: first what has no operator, then `+`, then `-`. `>` adds 1, `<` and `~` take 1, and the result stays between −1 and 1. The grammar was measured
([generator](../compat/fulltext-scores.py)), with its surprises: a lone `-word` finds nothing, `foo@3` and `+-foo` are errors (1064), and natural language mode reads quotes and a `*` after a word too. At most 32 brackets
inside each other (an error in MySQL too) and 128 words in a phrase, 1235 otherwise.

**How far off.** 18,000 random queries on random tables of 5 to 30 rows, in both modes and over one and two columns, against MySQL 9.7.4 (313,500 scores):

- Natural language mode: every score equal to 2 parts in 10 million, which is the last digit of a `FLOAT`. Most are the same bit for bit.
- Boolean mode: 23 queries differ. 22 are nested groups with several operators, where what InnoDB counts depends on what it has already found. One is a fault of MySQL: after `ALTER TABLE ... ADD FULLTEXT(a,b)` it does not
  find a phrase in `b` where `a` is an empty text.
- **N is exact here, and an estimate in MySQL**: it takes the row count of its table statistics, which `ANALYZE TABLE` sets right. Until then its own scores are off. In the comparison each table was analysed. A rare difference in
  order can come from this: with one word all scores change together, with several they can change places.

**What a search costs.** One data node beside MySQL 9.7.4 on one shared, busy machine (an indication, not a benchmark). 100,000 rows of 10 to 50 words, one word in 27,627 of them, another in 100. Median of 11, in ms:

| | nadb | MySQL 9.7.4 |
|---|---|---|
| The common word, score, best 10 | 130 | 28 |
| The common word and two more, best 10 | 136 | 115 |
| `COUNT(*)` of the common word | 90 to 100 | 17 |
| The rare word, score, best 10 | 9 | 0.7 |
| `+common +rareword`, best 10 | 14 | 24 |
| Phrase with both words | 0.9 | 16 |
| First 20 by key, Boolean, common word | 0.7 | 99 |
| Every row of the common word, Boolean, no `LIMIT` | 190 (0.1.7: 105, unsorted) | 100 |
| The score of every row, best 10, no `WHERE` | 316 | 24 |

With 1,000,000 rows and the common word in 276,271 of them: best 10 by score 1,060 to 1,580 (MySQL 324), with two more words 1,170 (MySQL 2,001), `COUNT(*)` 748 (MySQL 239), first 20 by key in Boolean mode 0.7
(MySQL 1,800).

nadb reads every row it finds, to count the words in it. MySQL has the counts in its index. And each scored search that finds a word counts the rows of the table: 7 to 8 ms for 100,000, about 47 ms for 1,000,000 (108 ms
inside a transaction). Where only the presence of a word matters,
Boolean mode with an `ORDER BY` of your own and a `LIMIT` asks for no score and counts nothing.

An `INSERT` of one such row took 0.46 ms with the index and 0.40 without, as in 0.1.7 (MySQL: 0.38 and 0.33).



#!/usr/bin/env python3
"""Ask MySQL for the scores of made-up searches over made-up texts, for the
test `as_mysql_answers` of crates/nadb-sql/src/fulltext.rs:

  python3 fulltext-scores.py DATABASE SEED 'mysql command' > answers
  FT_ORACLE=answers cargo test -p nadb-sql as_mysql_answers -- --ignored --nocapture

What MySQL answers depends a little on where InnoDB has the words. Where the
index is added to a table with rows it keeps the stop words, so those tables have
none. Where the index was there first (the words are in memory) the count of
`red*` is that of any word that begins so, and no `*` counts after a phrase, so
those are not asked for `*`.
"""
import random, subprocess, sys

db, seed, mysql = sys.argv[1], int(sys.argv[2]), sys.argv[3].split()
R = random.Random(seed)
ALL = WORDS = ['red', 'reds', 'redder', 'fox', 'foxes', 'the', 'this', 'ab', 'blue', 'quick', 'thé', 'RED', 'Fox', 'a']


def sql(text):
    p = subprocess.run(mysql + ['-N', '--force', db], input=text.encode(), capture_output=True)
    return p.stdout.decode(), p.stderr.decode()


def quote(s):
    return "'" + s.replace('\\', '\\\\').replace("'", "''").replace('\n', '\\n').replace('\t', '\\t') + "'"


def text(n):
    if R.random() < .05:
        return None
    return ''.join(R.choice(WORDS) + R.choice([' ', ' ', ' ', ', ', '-', '.', '\n']) for _ in range(R.randint(0, n)))


def word():
    w = R.choice(WORDS)
    return w if R.random() < .9 else w + R.choice(['.', '_', "'"]) + R.choice(WORDS)


def phrase():
    return '"' + ' '.join(R.choice(WORDS) for _ in range(R.randint(1, 3))) + '"'


def query(deep=0):
    out = []
    for _ in range(R.randint(1, 3 if deep else 4)):
        x = R.random()
        if x < .18 and deep < 2:
            one = '(' + query(deep + 1) + ')'
        elif x < .33:
            one = phrase() + (R.choice(['@2', '@3', ' @4', '@0']) if R.random() < .4 else '')
        else:
            one = word() + ('*' if R.random() < .2 and disk else '')
        out.append((R.choice(['', '', '+', '+', '-', '~', '<', '>'])) + one)
    return R.choice([' ', ' ', '  ', '']).join(out) if R.random() < .1 else ' '.join(out)


def plain():
    return ' '.join(R.choice([word, word, word, phrase])() + R.choice(['', '', '', '*', '+', ',']) for _ in range(R.randint(1, 4)))


for disk in [True, False] * 3:
    WORDS = [w for w in ALL if not disk or w not in ('the', 'this', 'a')]
    two = R.random() < .5
    rows = [(text(12), text(5)) for _ in range(R.randint(5, 30))]
    vals = ','.join('(%d,%s,%s)' % (i, *('NULL' if t is None else quote(t) for t in r)) for i, r in enumerate(rows))
    cols = 'a,b' if two else 'a'
    print(sql(f"DROP TABLE IF EXISTS o; CREATE TABLE o(id INT PRIMARY KEY, a TEXT, b VARCHAR(200){'' if disk else f', FULLTEXT({cols})'}); INSERT INTO o VALUES {vals};{f'ALTER TABLE o ADD FULLTEXT({cols});' if disk else ''} ANALYZE TABLE o;")[1], end='', file=sys.stderr)
    print('N')
    enc = lambda t: '\\N' if t is None else t.replace('\t', '\\t').replace('\n', '\\n')
    for r in rows:
        print('\t'.join(['D'] + [enc(t) for t in (r if two else r[:1])]))
    asks = [('B', query()) for _ in range(250)] + [('N', plain()) for _ in range(80)]
    for kind, q in asks:
        mode = ' IN BOOLEAN MODE' if kind == 'B' else ''
        ask = f"SELECT GROUP_CONCAT(s ORDER BY id) FROM (SELECT id, MATCH({cols}) AGAINST({quote(q)}{mode}) s FROM o) x;"
        asks[asks.index((kind, q))] = (kind, q, ask)
    # One connection for all: an error is told by a line of its own.
    out, err = sql(''.join(f"SELECT 'Q{i}';{a[2]}" for i, a in enumerate(asks)))
    got = {}
    for line in out.splitlines():
        if line.startswith('Q'):
            at = int(line[1:])
        else:
            got[at] = line
    for i, (kind, q, _) in enumerate(asks):
        print('\t'.join([kind, enc(q)] + (got[i].split(',') if i in got else ['ERR', '?'])))

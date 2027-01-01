"""Measure InnoDB's default parser on the MySQL target in mysql-versions.json.

Run python3 compat/fulltext-words.py CONTAINER [--check] against a disposable
local target container with an empty root password. Uses only its Unix socket.
In fulltext-v1.bin, bit n % 8 (low bit first) of byte n // 8 is set if scalar n
joins adjacent letters. Surrogates have zero bits.
Never replace a published version in place. A new table needs a catalog version.
"""

import argparse
import json
from pathlib import Path
import subprocess
import uuid

HERE = Path(__file__).resolve().parent
TABLE = HERE.parent / "crates/nadb-sql/src/weights/fulltext-v1.bin"
BMP = [n for n in range(65536) if not 0xD800 <= n <= 0xDFFF]
# Linear B, Deseret, mathematical letters, emoji, CJK extension B and plane ends.
SAMPLE = [0x10000, 0x10400, 0x1D400, 0x1F600, 0x20000, 0x30000, 0x10FFFF]


def measure(container):
    def mysql(sql):
        return subprocess.run(
            ["docker", "exec", "-i", "--", container, "mysql", "--protocol=socket",
             "-uroot", "-NB", "--default-character-set=utf8mb4"],
            input=sql, text=True, stdout=subprocess.PIPE, check=True,
        ).stdout.splitlines()

    versions = json.loads((HERE / "mysql-versions.json").read_text())
    target = next(v["version"] for v in versions if v["role"] == "target")
    settings = mysql("SELECT VERSION(), @@innodb_ft_min_token_size,"
                     " @@innodb_ft_max_token_size, @@innodb_ft_enable_stopword")
    if settings != [f"{target}\t3\t84\t1"]:
        raise ValueError(f"expected MySQL {target} with default word settings, got {settings}")

    db = "ft_words_" + uuid.uuid4().hex
    mysql(f"CREATE DATABASE {db}")
    try:
        # Hex preserves NUL, quotes, backslashes and line breaks in the driver.
        points = BMP + SAMPLE
        rows = [f"({n},0x{('qqq' + chr(n) + 'zzz').encode().hex()})" for n in points]
        mysql(f"USE {db}; CREATE TABLE t (n INT PRIMARY KEY, "
              "txt TEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci, "
              "FULLTEXT(txt)) ENGINE=InnoDB; INSERT INTO t VALUES " + ",".join(rows))
        if mysql(f"SELECT COUNT(*) FROM {db}.t WHERE CHAR_LENGTH(txt)=7") != [str(len(points))]:
            raise ValueError("incomplete or altered corpus")

        def hits(term):
            return set(map(int, mysql(f"SELECT n FROM {db}.t WHERE "
                                      f"MATCH(txt) AGAINST('{term}' IN BOOLEAN MODE)")))

        # Split words match both exact halves. Every row must match the prefix.
        split = hits("qqq")
        if split != hits("zzz") or hits("qqq*") != set(points):
            raise ValueError("inconsistent matches for the two halves or missing rows")
        if not split.issuperset(SAMPLE):
            raise ValueError("unexpected supplementary word character")
        bitmap = bytearray(8192)
        for n in BMP:
            if n not in split:
                bitmap[n // 8] |= 1 << (n % 8)
        return bitmap
    finally:
        mysql(f"DROP DATABASE {db}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("container")
    parser.add_argument("--check", action="store_true", help="compare without writing")
    args = parser.parse_args()
    bitmap = measure(args.container)
    count = sum(b.bit_count() for b in bitmap)
    print(f"{count} word characters among {len(BMP)} BMP scalars, {len(SAMPLE)} supplementary separators")
    if args.check:
        if TABLE.read_bytes() != bitmap:
            raise SystemExit("word table differs from MySQL")
    else:
        with TABLE.open("xb") as out:
            out.write(bitmap)


if __name__ == "__main__":
    main()

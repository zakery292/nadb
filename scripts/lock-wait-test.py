#!/usr/bin/env python3
"""Hold the directory lock briefly, then indefinitely, across real starts on Linux.

  python3 scripts/lock-wait-test.py [path/to/nadb] [first port]
"""
import fcntl
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

binary = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "target/release/nadb")
port = int(sys.argv[2]) if len(sys.argv) > 2 else 18620
env = {k: v for k, v in os.environ.items() if not k.startswith("NADB_")}
env["NADB_CLUSTER"] = f"0=D@127.0.0.1:{port}:{port + 1}"
running = Path(__file__).with_name("running.sh")

with tempfile.TemporaryDirectory(prefix="nadb-lock-") as tmp:
    data = Path(tmp) / "data"
    data.mkdir()
    serve = [binary, "serve", "--new-cluster", "--id", "0", "--dir", data]
    busy = f"a node is running with {data}"
    with (data / "running.lock").open("a") as lock, (Path(tmp) / "log").open("w+") as log:
        fcntl.flock(lock, fcntl.LOCK_EX)
        node = subprocess.Popen(serve, env=env, stderr=log)
        try:
            time.sleep(1)
            assert node.poll() is None, Path(log.name).read_text()
            fcntl.flock(lock, fcntl.LOCK_UN)
            subprocess.run([running, "0", str(node.pid), log.name, str(port), str(port + 1)], check=True)
            assert Path(log.name).read_text().count("waiting for the lock on") == 1, Path(log.name).read_text()
            cut = subprocess.run([binary, "log", "cut", "--dir", data, "--drop", "1..1"],
                                 env=env, capture_output=True, text=True, timeout=2)
            assert cut.returncode != 0 and busy in cut.stderr, cut
            print("ok   serve started after release, log cut refused immediately")
        finally:
            node.kill()
            node.wait()

        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        start = time.monotonic()
        result = subprocess.run(serve, env=env, capture_output=True, text=True, timeout=15)
        elapsed = time.monotonic() - start
        assert result.returncode != 0 and busy in result.stderr, result
        assert result.stderr.count("waiting for the lock on") == 1 and 10 <= elapsed < 12, (elapsed, result)
        print(f"ok   serve refused after {elapsed:.2f} s with the lock still held")

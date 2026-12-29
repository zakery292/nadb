#!/usr/bin/env python3
"""An oversized dump through a MySQL port. Start a temporary one-node group.
Pass the server binary, loopback address, and first of three unused ports.
The optional --narrow adds 5,000,001 small rows.
"""
import hashlib, ipaddress, json, os, pathlib, shutil, socket, subprocess, sys, tempfile, time

binary, host, port = sys.argv[1:4]
assert ipaddress.ip_address(host).is_loopback
p = int(port)
env = {k:v for k,v in os.environ.items() if not k.startswith(("NADB_", "MYSQL_"))}
env["NADB_CLUSTER"] = f"0=D@{host}:{p}:{p+1}"
login = ["--no-defaults", "--ssl-mode=DISABLED", "-uroot", "-h"+host, "-P"+str(p+2)]
cmd = ["mysql", *login, "--quick", "--max-allowed-packet=64M", "-BN"]
def sql(q):
    return subprocess.check_output([*cmd, "-e", q], env=env, timeout=90).strip()
def digest(table):
    with subprocess.Popen([*cmd, "-e", f"SELECT * FROM {table} ORDER BY id"], env=env, stdout=subprocess.PIPE) as client:
        h, rows = hashlib.sha256(), 0
        for line in client.stdout:
            h.update(line)
            rows += 1
        assert client.wait() == 0
    return rows, h.hexdigest()
def status():
    with socket.create_connection((host,p+1), timeout=3) as link:
        link.sendall(b"STATUS\n")
        return json.loads(link.makefile().readline())
def run(d, server):
    for _ in range(90):
        try:
            sql("CREATE DATABASE test; CREATE DATABASE restored")
            break
        except subprocess.CalledProcessError:
            time.sleep(.25)
    sql("CREATE TABLE test.big(id INT PRIMARY KEY, v MEDIUMTEXT)")
    count, width = 264, 1 << 20
    h = hashlib.sha256()
    for i in range(count):
        c = str(i % 10)
        sql(f"INSERT INTO test.big VALUES ({i},REPEAT('{c}',{width}))")
        h.update(f"{i}\t".encode()+c.encode()*width+b"\n")
    dump = ["mysqldump", *login, "--quick", "--single-transaction", "--no-tablespaces", "--set-gtid-purged=OFF", "--column-statistics=0", "--skip-extended-insert", "test", "big"]
    with tempfile.TemporaryFile(dir=d) as saved:
        with subprocess.Popen(dump, env=env, stdout=subprocess.PIPE) as child:
            # Hold the pipe after real row data arrives. Keep writing until
            # a compaction unlinks at least one file used by the snapshot.
            early = child.stdout.read(width)
            assert len(early) == width, "dump ended without delivering an early row"
            saved.write(early)
            sql("INSERT INTO test.big VALUES (900,'after the snapshot')")
            for i in range(96):
                sql(f"UPDATE test.big SET v=REPEAT('z',{width}) WHERE id={i}")
                held = status()
                if held["retained_files"] > 0:
                    break
            print("retained during dump",held["retained_files"],held["retained_bytes"],flush=True)
            assert held["retained_bytes"] > 0
            shutil.copyfileobj(child.stdout,saved)
            assert child.wait(timeout=180)==0
        assert status()["retained_bytes"]==0
        print("dump bytes",saved.tell(),flush=True)
        saved.seek(0)
        subprocess.run([*cmd, "restored"], stdin=saved, env=env, timeout=240, check=True)
    got = digest("restored.big")
    print("restored",got,flush=True)
    assert got == (count,h.hexdigest()) and sql("SELECT COUNT(*) FROM test.big")==str(count+1).encode()
    if "--narrow" in sys.argv:
        sql("CREATE TABLE test.small(id INT PRIMARY KEY); INSERT INTO test.small VALUES(0)")
        n=1
        while n<5000001:
            k=min(n,5000001-n,50000)
            sql(f"INSERT INTO test.small SELECT id+{n} FROM test.small WHERE id<{k}")
            n+=k
        got=digest("test.small")
        print("narrow",got,flush=True)
        ref=hashlib.sha256()
        for i in range(n):
            ref.update(f"{i}\n".encode())
        assert got==(n,ref.hexdigest())

    # A closed result without EOF must also fail in a real dump client.
    with subprocess.Popen(dump, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        assert len(child.stdout.read(width)) == width
        server.terminate()
        _, err = child.communicate(timeout=30)
        print("interrupted dump",child.returncode,err[:180],flush=True)
        assert child.returncode != 0

with tempfile.TemporaryDirectory(prefix="nadb-dump-") as d:
    with open(pathlib.Path(d)/"log","w") as log:
        child=subprocess.Popen([binary,"serve","--id","0","--dir",d+"/data","--new-cluster","--mysql",f"{host}:{p+2}"],env=env,stdout=log,stderr=log)
        try:
            run(d,child)
        finally:
            child.terminate()
            child.wait(timeout=30)

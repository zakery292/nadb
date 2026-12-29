#!/usr/bin/env python3
"""An oversized dump through a MySQL port. Start a temporary one-node group.
Pass the server binary, loopback address, and first of three unused ports.
The optional --narrow adds 5,000,001 small rows.
"""
import hashlib, ipaddress, os, pathlib, subprocess, sys, tempfile, time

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
def run(d):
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
        with subprocess.Popen(dump, env=env, stdout=saved) as child:
            # Insert only after real row data has reached the client.
            while os.fstat(saved.fileno()).st_size < width and child.poll() is None:
                time.sleep(.01)
            assert child.poll() is None, "dump ended without delivering an early row"
            sql("INSERT INTO test.big VALUES (900,'after the snapshot')")
            assert child.wait(timeout=180)==0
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

with tempfile.TemporaryDirectory(prefix="nadb-dump-") as d:
    with open(pathlib.Path(d)/"log","w") as log:
        child=subprocess.Popen([binary,"serve","--id","0","--dir",d+"/data","--new-cluster","--mysql",f"{host}:{p+2}"],env=env,stdout=log,stderr=log)
        try:
            run(d)
        finally:
            child.terminate()
            child.wait(timeout=30)

"""A recovered peer's warning survives a local save failure.
Pass the binary, loopback address and first of seven consecutive ports.
"""
import ipaddress, json, os, pathlib, socket, subprocess, sys, tempfile, time

binary, host, port = sys.argv[1:]
assert ipaddress.ip_address(host).is_loopback
p = int(port)
cluster = [f"{i}={kind}@{host}:{p+i}:{p+3+i}" for i,kind in enumerate("DDW")]
env = {"NADB_CLUSTER": ",".join(cluster), "PATH": os.environ["PATH"]}


def status():
    with socket.create_connection((host,p+4),timeout=3) as s:
        s.sendall(b"STATUS\n")
        return json.loads(s.makefile().readline())


def cli(*more, alone=False):
    where = dict(env, NADB_CLUSTER=cluster[1]) if alone else env
    return subprocess.run([binary,"status",*more],env=where,capture_output=True,text=True,timeout=10)


def wait_for(test):
    for _ in range(80):
        try:
            if test():
                return
        except OSError:
            pass
        time.sleep(.15)
    raise AssertionError(status())


with tempfile.TemporaryDirectory(prefix="nadb-warning-") as work:
    root = pathlib.Path(work)
    nodes = []
    at = int(time.time()) - 300
    for i in range(3):
        (root/str(i)).mkdir()
    block = root/"1"/"went-on.tmp"
    saved = root/"1"/"went-on"
    block.mkdir()
    try:
        for i in range(3):
            more = ["--mysql",f"{host}:{p+6}"] if i==1 else []
            with open(root/f"{i}.log","w") as log:
                nodes.append(subprocess.Popen([binary,"serve","--new-cluster","--id",str(i),
                    "--dir",str(root/str(i)),*more],env=env,stdout=log,stderr=log))
        wait_for(lambda: status()["leader"] is not None)
        nodes[0].terminate()
        assert nodes[0].wait(timeout=15) == 0
        (root/"0"/"went-on").write_text(f"{at} UTC\n")
        with open(root/"0.log","a") as log:
            nodes[0] = subprocess.Popen([binary,"serve","--id","0","--dir",str(root/"0")],
                                        env=env,stdout=log,stderr=log)
        wait_for(lambda: "went-on:" in (root/"1.log").read_text())
        state = status()
        print("during obstruction", state["went_on"], state.get("went_on_error"),flush=True)
        assert state["went_on"] == at and state["went_on_times"] == 1 and not saved.exists()
        error = state["went_on_error"]
        assert error.startswith("not saved on this node: ") and len(error.split(": ",1)[1]) > 0
        text = cli().stdout
        assert f"node 1: {error}" in text and "went on with what was on the disks" in text
        assert subprocess.run(["mysql","--no-defaults","--ssl-mode=DISABLED","-h"+host,
            "-P"+str(p+6),"-uroot","-BN","-e","SELECT 1"],capture_output=True,timeout=8).stdout.strip() == b"1"
        failed = cli("--seen",alone=True)
        assert failed.returncode != 0 and "node 1: not told" in failed.stdout
        assert status()["went_on"]==at and not saved.exists()
        block.rmdir()
        wait_for(lambda: saved.read_text().startswith(str(at)+" ") and not status().get("went_on_error"))
        assert status()["went_on"]==at and status()["went_on_times"]==1
        print("retried after repair, earlier failed --seen did not clear the warning",flush=True)
        block.mkdir()
        assert "node 1: not told" in cli("--seen").stdout
        wait_for(lambda: status().get("went_on_error"))
        assert status()["went_on"] == at and status()["went_on_seen"] == 0
        assert saved.read_text().startswith(str(at)+" ")
        for i in (0, 2):
            nodes[i].terminate()
            nodes[i].wait(timeout=15)
        assert status()["went_on"] == at
        block.rmdir()
        wait_for(lambda: status()["went_on"]==0 and saved.read_text().startswith("seen "))
        print("peer acknowledgement took effect only after local persistence",flush=True)
    finally:
        for child in nodes:
            child.terminate()
        for child in nodes:
            child.wait(timeout=15)

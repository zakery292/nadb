#!/bin/bash
# `nadb upgrade` of a node that was installed from the .deb: dpkg puts the new
# program there, and a package whose program does not start leads back.
#   scripts/upgrade-deb-test.sh NEW_BINARY NEW_VERSION OLD.deb OLD_VERSION
# In a throwaway container without a network. There is no systemd in it: a small
# script stands for systemctl, so this is about dpkg only (systemd itself:
# upgrade-command-test.js).
set -euo pipefail
if [ "${1:-}" != inside ]; then
  [ $# = 4 ] || { sed -n '4p' "$0" | cut -c5- >&2; exit 2; }
  here=$(cd "$(dirname "$0")" && pwd)
  d=$(mktemp -d)
  trap 'rm -rf "$d"' EXIT
  cp "$1" "$d/new"
  cp "$3" "$d/old.deb"
  "$here/make-deb.sh" "$1" "$2" "$(uname -m)" "$d" >/dev/null
  # (The same version, with a program that ends at once.)
  mkdir "$d/broken"
  { echo '#!/bin/bash'; echo "[ \$1 != version ] || { echo 'nadb $2 ($(uname -m))'; exit; }"; echo exit 1; } > "$d/broken/nadb"
  "$here/make-deb.sh" "$d/broken/nadb" "$2" "$(uname -m)" "$d/broken" >/dev/null 2>&1
  (cd "$d" && sha256sum nadb_*.deb > SHA256SUMS)
  chmod -R a+rX "$d"
  docker run --rm --init --network none --memory 2g --memory-swap 2g --cpus 3 -v "$d:/in:ro" -v "$here/$(basename "$0"):/test.sh:ro" ubuntu:24.04 bash /test.sh inside "$2" "$4"
  exit
fi

set +e
new=$2 old=$3 bad=0
ok() { if eval "$2"; then echo "ok    $1"; else echo "BAD   $1"; bad=1; fi; }
cat > /usr/bin/systemctl <<'END'
#!/bin/bash
# Stands for systemd: one service, started again when it fails.
runs() { [ -s /run/s.pid ] && kill -0 "$(cat /run/s.pid)" 2>/dev/null; }
case $1 in
  start)
    echo 0 > /run/s.n; rm -f /run/s.stop
    (while :; do
      /usr/bin/nadb serve --config /etc/nadb/nadb.conf >> /var/log/nadb.log 2>&1 & echo $! > /run/s.pid
      wait $!; r=$?
      [ $r != 0 ] && [ ! -e /run/s.stop ] || break
      sleep 0.5; [ ! -e /run/s.stop ] || break; echo $(($(cat /run/s.n) + 1)) > /run/s.n
    done; rm -f /run/s.pid) > /dev/null 2>&1 &
    sleep 0.2 ;;
  stop) touch /run/s.stop; ! runs || kill "$(cat /run/s.pid)"; while [ -e /run/s.pid ]; do sleep 0.05; done ;;
  show)
    pid=0; ! runs || pid=$(cat /run/s.pid)
    echo LoadState=loaded; echo ActiveState=active; echo "MainPID=$pid"; echo "NRestarts=$(cat /run/s.n)"
    echo 'ExecStart={ path=/usr/bin/nadb ; argv[]=/usr/bin/nadb serve ; ignore_errors=no }' ;;
esac
END
chmod 755 /usr/bin/systemctl
dpkg -i --force-depends /in/old.deb > /dev/null 2>&1
mkdir -p /etc/nadb /d0 /d1 /d2; touch /d0/new-cluster /d1/new-cluster /d2/new-cluster
cp /in/new /usr/local/bin/other
for i in 0 1 2; do
  printf 'node.0 = data 127.0.0.1:27000:27003\nnode.1 = data 127.0.0.1:27001:27004\nnode.2 = witness 127.0.0.1:27002:27005\nid = %s\ndir = /d%s\ncache-mb = 64\n' $i $i > /etc/nadb/$i.conf
done
mv /etc/nadb/1.conf /etc/nadb/nadb.conf
for i in 0 2; do /usr/local/bin/other serve --config /etc/nadb/$i.conf 2> /d$i.log & done
systemctl start
/usr/local/bin/other wait --config /etc/nadb/nadb.conf --write
/usr/local/bin/other put before there --config /etc/nadb/nadb.conf > /dev/null

up() { /usr/local/bin/other upgrade "$@" 2>&1 | tee /out | sed 's/^/      | /'; r=${PIPESTATUS[0]}; }
is() { dpkg-query -W -f '${Version}' nadb; }
chmod o+w /usr/bin/nadb
up --check --file /in/nadb_${new}_*.deb
ok 'root runs no program that others could have written' '[ $r = 1 ] && grep -q "somebody other than root" /out'
chmod o-w /usr/bin/nadb
up --file /in/new
ok 'the bare program for a node from a package: refused' '[ $r = 1 ] && grep -q "the .deb of the new version" /out && [ "$(is)" = $old ]'
up --file /in/broken/nadb_${new}_*.deb
ok 'a package whose program does not start: back to the old one' '[ $r = 1 ] && grep -q "It runs nadb $old again" /out && [ "$(/usr/bin/nadb version | cut -d" " -f2)" = $old ]'
sleep 1
dpkg -i --force-depends /in/old.deb > /dev/null 2>&1
up --file /in/nadb_${new}_*.deb
ok 'the package: upgraded by dpkg' '[ $r = 0 ] && grep -q "All is well" /out && [ "$(is)" = $new ] && [ "$(/usr/bin/nadb version | cut -d" " -f2)" = $new ] && dpkg --verify nadb'
ok 'what was written before is there' '/usr/local/bin/other get before --config /etc/nadb/nadb.conf | grep -q there'
exit $bad

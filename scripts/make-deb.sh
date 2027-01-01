#!/bin/bash
# A Debian package of a built nadb: the program and its unit, not started and
# not enabled (nadb install makes the machine a node).
#   scripts/make-deb.sh BINARY VERSION x86_64|aarch64 FOLDER
set -euo pipefail
[ $# = 4 ] || { echo "usage: $0 BINARY VERSION x86_64|aarch64 FOLDER" >&2; exit 2; }
here=$(cd "$(dirname "$0")/.." && pwd)
case $3 in x86_64) arch=amd64 ;; aarch64) arch=arm64 ;; *) echo "$0: $3 is neither x86_64 nor aarch64" >&2; exit 2 ;; esac
# (A program that needs a C library says which, or it would not start elsewhere.)
depends=""
if readelf -lW "$1" | grep -q INTERP; then
  least=$(readelf -VW "$1" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1)
  depends="Depends: libc6 (>= ${least#GLIBC_}), libgcc-s1"
fi

d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
chmod 755 "$d"
install -Dm755 "$1" "$d/usr/bin/nadb"
install -Dm644 "$here/packaging/nadb.service" "$d/usr/lib/systemd/system/nadb.service"
install -Dm644 "$here/LICENSE" "$d/usr/share/doc/nadb/copyright"
install -Dm644 "$here/NOTICE" "$d/usr/share/doc/nadb/NOTICE"
mkdir -m755 "$d/DEBIAN"
{
  echo "Package: nadb"
  echo "Version: $2"
  echo "Architecture: $arch"
  echo "Maintainer: The nadb project <nadb@example.com>"
  echo "Section: database"
  echo "Priority: optional"
  echo "Installed-Size: $(du -sk "$d/usr" | cut -f1)"
  [ -z "$depends" ] || echo "$depends"
  echo "Description: Not Another Database, a replicated SQL database (experimental)"
  echo " Three machines hold one database: when one fails, the others go on. MySQL programs can connect."
  echo " Make this machine a node with: nadb install --new-cluster --id N --config FILE (without --new-cluster if other nodes have data)"
} > "$d/DEBIAN/control"
# (So that the next version can tell whether its unit was changed.)
# All files: with a list of its own, dpkg-deb makes none, and `dpkg --verify` looks at no more than it names.
(cd "$d" && find usr -type f -print0 | LC_ALL=C sort -z | xargs -0 md5sum > DEBIAN/md5sums)
cat > "$d/DEBIAN/preinst" <<'END'
#!/bin/sh
set -e
# A unit of the package that was changed in place goes on, from the folder
# where no package writes. (Changes there and in nadb.service.d stay anyway.)
unit=/usr/lib/systemd/system/nadb.service own=/etc/systemd/system/nadb.service
if [ "$1" = upgrade ] && [ -f $unit ] && [ ! -e $own ] && [ ! -L $own ]; then
  was=$(sed -n 's| .*usr/lib/systemd/system/nadb.service$||p' /var/lib/dpkg/info/nadb.md5sums 2>/dev/null || true)
  # (0.1.5 and before did not say.)
  [ "$(md5sum < $unit | cut -d' ' -f1)" = "${was:-deab45bb30dcfcd943a973efd3f29984}" ] || {
    mkdir -p /etc/systemd/system
    cp -p $unit $own
    echo "nadb: $unit was changed here: it is kept as $own"
  }
fi
END
cat > "$d/DEBIAN/postinst" <<'END'
#!/bin/sh
set -e
[ ! -d /run/systemd/system ] || systemctl daemon-reload
# A new version is not started by itself: nodes are restarted one after the other.
if [ "$1" = configure ] && [ -n "$2" ] && [ -f /etc/nadb/nadb.conf ]; then
  echo "nadb: this node still runs the old version. Restart one node at a time: systemctl restart nadb"
fi
END
cat > "$d/DEBIAN/prerm" <<'END'
#!/bin/sh
set -e
# (Its data, settings and key stay. To delete those: nadb uninstall --data, before this.)
if [ "$1" = remove ] && [ -d /run/systemd/system ]; then
  systemctl disable --now nadb.service >/dev/null 2>&1 || true
fi
# (What nadb upgrade kept.)
[ "$1" != remove ] || rm -f /usr/bin/nadb.old
END
chmod 755 "$d/DEBIAN/preinst" "$d/DEBIAN/postinst" "$d/DEBIAN/prerm"
dpkg-deb --build --root-owner-group "$d" "$4/nadb_$2_$arch.deb"

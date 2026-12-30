#!/bin/bash
# Fetches what the tests need into this folder, each file checked against the
# checksum written here; installs nothing on the machine. Does nothing twice.
#   bin/setup.sh          x86_64 Linux; needs curl, tar, xz, git, python3, sudo,
#                         iproute2, iptables, systemd
set -eu
cd "$(dirname "$0")/.."; H=$PWD
[ "$(uname -m)" = x86_64 ] || { echo "only x86_64 here" >&2; exit 1; }
for c in curl tar xz git python3 sudo ip iptables iptables-restore systemd-run setpriv; do
  command -v $c >/dev/null || [ -x /usr/sbin/$c ] || { echo "missing: $c" >&2; exit 1; }
done
sudo -n true || { echo "sudo has to work without a password (network namespaces)" >&2; exit 1; }
mkdir -p dl
get() { # URL SUM-PROGRAM SUM FILE
  [ -s "$4" ] && echo "$3  $4" | $2 --check --quiet 2>/dev/null && return
  curl -fsSL --retry 3 -o "$4.part" "$1"
  echo "$3  $4.part" | $2 --check --quiet || { echo "$1: not the file it should be" >&2; rm -f "$4.part"; exit 1; }
  mv "$4.part" "$4"
}
if [ ! -x jdk/bin/java ]; then
  get https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.13.1%2B2/OpenJDK21U-jdk_x64_linux_hotspot_21.0.13.1_2.tar.gz \
    sha256sum bb8a93f9ae6e7a693b2b721e85dbeff26ae1a77447985a8d7afcdd9c7cf6222e dl/jdk.tar.gz
  mkdir -p jdk; tar xzf dl/jdk.tar.gz -C jdk --strip-components=1; rm dl/jdk.tar.gz
fi
L=https://codeberg.org/leiningen/leiningen
get $L/raw/tag/2.13.1/bin/lein sha256sum 84b26b4b15a41bc8516f61e9a35f0b5276c171871020b650f10214fa8d33ba06 bin/lein
chmod +x bin/lein; mkdir -p lein/self-installs
get $L/releases/download/2.13.1/leiningen-2.13.1-standalone.jar \
  sha256sum 2e4c36cbaef717d0fa589a1f95e4c526a1cb6c35b48dc92e6dbb30d6f8595b5c lein/self-installs/leiningen-2.13.1-standalone.jar
echo "{:user {:local-repo \"$H/m2\"}}" > lein/profiles.clj
if [ ! -x mysql8/bin/mysqld ]; then
  # (Oracle publishes MD5 for these.)
  get https://cdn.mysql.com/Downloads/MySQL-8.0/mysql-8.0.46-linux-glibc2.17-x86_64-minimal.tar.xz \
    md5sum d8ec6c48d02e88759eef61c51a6da07d dl/mysql.tar.xz
  mkdir -p mysql8; tar xJf dl/mysql.tar.xz -C mysql8 --strip-components=1; rm dl/mysql.tar.xz
fi
if [ ! -e mysql8/lib/aio/libaio.so.1 ]; then
  # mysqld wants libaio.so.1; newer Debians and Ubuntus call it otherwise.
  mkdir -p mysql8/lib/aio
  so=$(ldconfig -p | awk '/libaio\.so\.1/{print $NF; exit}')
  if [ -z "$so" ]; then
    (cd dl && { apt-get download libaio1t64 || apt-get download libaio1; } >/dev/null 2>&1 && mkdir -p aio && dpkg -x libaio1*.deb aio) || { echo "install libaio" >&2; exit 1; }
    so=$(find "$H/dl/aio" -type f -name 'libaio.so.1*' | head -1)
  fi
  cp -L "$so" mysql8/lib/aio/libaio.so.1
fi
[ -s .cp ] || bin/run.sh build
echo "ready"

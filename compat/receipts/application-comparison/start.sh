#!/bin/bash
set -eu
docker run --rm -d --name bapp-mysql -p 127.0.0.1:29306:3306 -e MYSQL_ALLOW_EMPTY_PASSWORD=yes -e MYSQL_ROOT_HOST=% mysql@sha256:5f4a2cb7e07ec00c119d129fea05b4f6013017ff1967eec9754c33dbb076be96 --skip-log-bin --default-time-zone=+00:00
docker network create bapp-isolated
docker create --name bapp-nadb --network bapp-isolated -p 127.0.0.1:29404:3306 -e NADB_CLUSTER=0=D@127.0.0.1:29401:29402 --entrypoint /tmp/nadb mysql@sha256:5f4a2cb7e07ec00c119d129fea05b4f6013017ff1967eec9754c33dbb076be96 serve --new-cluster --id 0 --dir /tmp/data --mysql 0.0.0.0:3306 --durability instant --insecure-lan
docker cp -L "$1" bapp-nadb:/tmp/nadb
docker start bapp-nadb

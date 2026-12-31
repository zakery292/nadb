#!/bin/bash
set -e
case $1 in
pg) docker run --rm -d --name review-pg -p 127.0.0.1:19432:5432 -e POSTGRES_HOST_AUTH_METHOD=trust postgres:17-alpine -c log_min_error_statement=panic -c log_min_messages=panic ;;
my) docker run --rm -d --name review-my -p 127.0.0.1:19306:3306 -e MYSQL_ALLOW_EMPTY_PASSWORD=yes -e MYSQL_ROOT_HOST=% mysql:9.7.4 --skip-log-bin --innodb-flush-log-at-trx-commit=0 --default-time-zone=+00:00 ;;
ma) docker run --rm -d --name review-ma -p 127.0.0.1:19307:3306 -e MARIADB_ALLOW_EMPTY_ROOT_PASSWORD=yes mariadb:11.8 --innodb-flush-log-at-trx-commit=0 ;;
ti) docker run --rm -d --name review-ti -p 127.0.0.1:19400:4000 pingcap/tidb:v8.5.3 --store=unistore --path=/tmp/testdb -L error ;;
na) NADB_CLUSTER='0=D@127.0.0.1:19401:19402' ./nadb serve --new-cluster --id 0 --dir /tmp/compare/fixture --mysql 127.0.0.1:19403 ;;
esac

#!/bin/bash
set -eu
docker stop bapp-mysql bapp-nadb
docker rm -v bapp-nadb
docker network rm bapp-isolated

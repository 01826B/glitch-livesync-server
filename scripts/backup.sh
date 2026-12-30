#!/bin/sh
set -eu
umask 077
cd "$(dirname "$0")/.."
test "$#" = 1 || { echo 'Usage: scripts/backup.sh /absolute/path/database.dump' >&2; exit 2; }
case "$1" in /*) ;; *) echo 'Use an absolute backup path' >&2; exit 2 ;; esac
set -C
: > "$1"
set +C
trap 'rm -f "$1"' EXIT HUP INT TERM
database=$(docker compose config --format json | python3 -c 'import json,sys,urllib.parse; print(urllib.parse.urlparse(json.load(sys.stdin)["services"]["server"]["environment"]["DATABASE_URL"]).path.lstrip("/"))')
docker compose exec -T db pg_dump -U livesync -d "$database" -Fc > "$1"
trap - EXIT HUP INT TERM
echo "Backup saved: $1"

#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
test "$#" = 2 || { echo 'Usage: scripts/restore.sh /absolute/path/database.dump restore_new_database' >&2; exit 2; }
test -f "$1"
case "$2" in restore_*) ;; *) echo 'New database must start with restore_' >&2; exit 2 ;; esac
case "$2" in *[!a-z0-9_]*) echo 'Use lowercase letters, digits and underscores' >&2; exit 2 ;; esac
docker compose exec -T db createdb -U livesync "$2"
trap 'echo "Restore failed. Removing incomplete database $2." >&2; docker compose exec -T db dropdb -U livesync --force "$2" || echo "$2 is incomplete. Do not use it." >&2' EXIT
trap 'exit 1' HUP INT TERM
docker compose exec -T db pg_restore -U livesync -d "$2" --exit-on-error --single-transaction --no-owner --no-privileges < "$1"
docker compose exec -T db psql -U livesync -d "$2" -v ON_ERROR_STOP=1 <<'SQL'
BEGIN;
UPDATE devices SET revoked=true;
UPDATE sync_accounts SET epoch=gen_random_uuid()::text,cursor_key=gen_random_uuid()::text;
COMMIT;
SQL
trap - EXIT HUP INT TERM
echo "Restored to $2. Verify it before changing DATABASE_URL. All sessions require sign-in."

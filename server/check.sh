#!/bin/sh
# Disposable, Unix-socket-only database. Never reuse an application database for tests.
set -eu
cd "$(dirname "$0")"
work=$(mktemp -d /tmp/cwallet-check.XXXXXXXX)
trap 'pg_ctl -D "$work/db" -m fast stop >/dev/null 2>&1 || true; rm -rf "$work"' EXIT
initdb -U cwallet -A trust -D "$work/db" --no-locale -E UTF8 >/dev/null
pg_ctl -D "$work/db" -l "$work/log" -o "-h '' -k $work" start >/dev/null
export CWALLET_TEST_DATABASE_URL="postgresql://cwallet@localhost/postgres?host=$work"
cargo test --locked -- "$@" --test-threads=1

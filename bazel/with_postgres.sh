#!/bin/sh
# with_postgres.sh TEST [ARGS...]: run TEST with a Postgres of its own, whose address is in CONFORM_ENGINE_PG_DSN.
# CONFORM_POSTGRES and CONFORM_POSTGRES_TEMPLATE (PG_ENV in bazel/rust_tests.bzl) name the server and the empty database.
# It listens on a socket in a new directory, so there is no port that two tests could want.
set -eu
dir=$(mktemp -d /tmp/conform-pg.XXXXXX) # short: the path of a socket has at most 103 bytes
server= test=
finish() {
  trap - EXIT TERM INT
  [ -z "$test" ] || kill "$test" 2>/dev/null || true
  # INT: disconnect the clients and stop. More than once, since `&` starts it with INT ignored until it has its own handler.
  tries=0
  while [ -n "$server" ] && kill -INT "$server" 2>/dev/null; do
    tries=$((tries + 1))
    [ "$tries" -lt 600 ] || { echo "Postgres did not stop: killed" >&2; kill -KILL "$server" 2>/dev/null || true; }
    sleep 0.05
  done
  rm -rf "$dir"
}
trap finish EXIT
trap 'exit 143' TERM INT
tar -xf "$CONFORM_POSTGRES_TEMPLATE" -C "$dir"
"$CONFORM_POSTGRES" -D "$dir/data" -k "$dir" >"$dir/log" 2>&1 &
server=$!
until grep -q '^ready' "$dir/data/postmaster.pid" 2>/dev/null; do
  kill -0 "$server" 2>/dev/null || { cat "$dir/log" >&2; exit 1; }
  sleep 0.05
done
CONFORM_ENGINE_PG_DSN="postgres://postgres@$(printf %s "$dir" | sed 's,/,%2F,g')/postgres"
export CONFORM_ENGINE_PG_DSN
"$@" &
test=$!
code=0
wait "$test" || code=$?
test=
exit "$code"

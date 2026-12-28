#!/bin/sh
# with_tools.sh PROTOC TEST [ARGS...]: run TEST with the directory of PROTOC (the hermetic protoc
# from //bazel:tools) first on an absolute PATH. Tests change cwd, so PATH entries must be absolute;
# the test never sees the runner's own protoc. CONFORM_LEAN, when set, is made absolute for the same reason.
set -eu
PATH="$(cd "$(dirname "$1")" && pwd):/usr/bin:/bin"
export PATH
if [ -n "${CONFORM_LEAN:-}" ]; then
  CONFORM_LEAN="$(cd "$(dirname "$CONFORM_LEAN")" && pwd)/$(basename "$CONFORM_LEAN")"
  export CONFORM_LEAN
fi
shift
exec "$@"

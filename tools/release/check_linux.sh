#!/bin/sh
# The released Linux programs must run with glibc 2.28 and the libstdc++ of that time (GLIBCXX 3.4.25).
set -eu
[ "$#" -gt 0 ] || { echo "No binaries to check" >&2; exit 1; }
for binary do
    [ "$(dd if="$binary" bs=1 skip=1 count=3 2>/dev/null)" = ELF ] || { echo "$binary: not a Linux program" >&2; exit 1; }
    # The names of the versions that a program asks for stand in it as text; a static one has none.
    LC_ALL=C grep -aoE 'GLIBC(XX)?_[0-9]+(\.[0-9]+)+' "$binary" | sort -u | awk -F_ -v binary="$binary" '
        { split($2, v, "."); n = v[1] * 1000000 + v[2] * 1000 + v[3] }
        ($1 == "GLIBC" && n > 2028000) || ($1 == "GLIBCXX" && n > 3004025) { print binary ": needs " $0 > "/dev/stderr"; bad = 1 }
        { print binary ": " $0 }
        END { exit bad }'
done

#!/bin/sh
set -eu
[ "$#" -gt 0 ] || { echo "No binaries to check" >&2; exit 1; }
for binary do
    loads=$(otool -l "$binary") || exit 1
    printf '%s\n' "$loads" | awk -v binary="$binary" '
        $1 == "cmd" { command = $2 }
        (command == "LC_BUILD_VERSION" && $1 == "minos") ||
        (command == "LC_VERSION_MIN_MACOSX" && $1 == "version") {
            found++
            count = split($2, version, ".")
            if (count < 1 || $2 !~ /^[0-9]+(\.[0-9]+)*$/) {
                print binary ": invalid macOS minimum " $2 > "/dev/stderr"
                bad = 1
            } else {
                print binary ": macOS " $2
                if (version[1] > 14 || (version[1] == 14 && version[2] > 0) ||
                    (version[1] == 14 && version[2] == 0 && version[3] > 0)) {
                    print binary ": requires newer than macOS 14.0" > "/dev/stderr"
                    bad = 1
                }
            }
        }
        END {
            if (!found) { print binary ": no macOS minimum found" > "/dev/stderr"; exit 1 }
            if (bad) exit 1
        }
    '
done

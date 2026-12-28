#!/usr/bin/env sh
main() {
    set -eu
    repo=${CONFORM_REPO:-jt05610/conform}
    prefix=${CONFORM_PREFIX:-"$HOME/.conform"}
    bin_dir=${CONFORM_BIN_DIR:-"$HOME/.local/bin"}
    from_dir=
    skip_lean=${CONFORM_SKIP_LEAN:-0}
    while [ "$#" -gt 0 ]; do
        case $1 in
            --no-lean) skip_lean=1; shift ;;
            --from-dir) [ "$#" -ge 2 ] || { echo "Missing directory for --from-dir" >&2; exit 2; }; from_dir=$2; shift 2 ;;
            *) echo "Usage: $0 [--no-lean] [--from-dir LOCAL_DIST_DIR]" >&2; exit 2 ;;
        esac
    done
    case "$(uname -s)/$(uname -m)" in
        Darwin/arm64) platform=macos_arm64; lean_arch=darwin_aarch64 ;;
        Linux/x86_64) platform=linux_x86_64; lean_arch=linux ;;
        *) echo "Unsupported platform. Supported platforms: Linux/x86_64 and Darwin/arm64" >&2; exit 1 ;;
    esac
    missing=
    for tool in curl tar gzip unzip; do
        command -v "$tool" >/dev/null 2>&1 || missing="$missing $tool"
    done
    if command -v sha256sum >/dev/null 2>&1; then hash=sha256sum
    elif command -v shasum >/dev/null 2>&1; then hash=shasum
    else missing="$missing sha256sum or shasum"
    fi
    if [ "$platform" = macos_arm64 ] && ! command -v sw_vers >/dev/null 2>&1; then missing="$missing sw_vers"; fi
    [ -z "$missing" ] || { echo "Missing programs:$missing" >&2; exit 1; }
    if [ "$platform" = macos_arm64 ]; then
        mac_version=$(sw_vers -productVersion)
        mac_major=${mac_version%%.*}
        case $mac_major in ''|*[!0-9]*) echo "Cannot determine macOS version" >&2; exit 1 ;; esac
        [ "$mac_major" -ge 14 ] || { echo "macOS 14 or newer is required" >&2; exit 1; }
    fi
    checksum() {
        if [ "$hash" = shasum ]; then shasum -a 256 "$1"; else sha256sum "$1"; fi
    }
    if [ -t 2 ]; then show="-fL --progress-bar"; else show=-fsSL; fi
    case $prefix in /*) ;; *) prefix="$PWD/$prefix" ;; esac
    case $bin_dir in /*) ;; *) bin_dir="$PWD/$bin_dir" ;; esac
    while [ "${prefix%/}" != "$prefix" ]; do prefix=${prefix%/}; done
    while [ "${bin_dir%/}" != "$bin_dir" ]; do bin_dir=${bin_dir%/}; done
    [ -n "$prefix" ] && [ -n "$bin_dir" ] || { echo "Invalid installation path" >&2; exit 1; }
    [ ! -L "$prefix" ] || { echo "Refusing symlink prefix: $prefix" >&2; exit 1; }
    mkdir -p "${prefix%/*}/"
    # The stage folder is also the lock: its owner is the file owner.PID inside it.
    stage=$prefix.installing
    running() {
        echo "Another install (process $1) is running. If it is not, delete $stage and run this again." >&2
        exit 1
    }
    restore() {
        [ -d "$stage/old" ] || return 0
        [ -e "$prefix" ] || { mv "$stage/old" "$prefix"; return; }
        [ -f "$prefix/.conform-install" ] || { echo "$prefix is not a Conform install; the previous one is saved in $stage/old" >&2; return 1; }
    }
    empty() {
        for item in "$stage"/*; do [ "$item" = "$stage/owner.$$" ] || rm -rf "$item"; done
    }
    attempts=0
    while :; do
        attempts=$((attempts + 1))
        [ "$attempts" -le 3 ] || { echo "Cannot create or take over $stage; delete it and run this again." >&2; exit 1; }
        if mkdir "$stage" 2>/dev/null; then
            : > "$stage/owner.$$"
            set -- "$stage"/owner.*
            [ "$#" -eq 1 ] || { rm -f "$stage/owner.$$"; running "${1##*.}"; }
            break
        fi
        if [ -d "$stage" ] && [ ! -L "$stage" ] && [ -O "$stage" ]; then
            set -- "$stage"/owner.*
            if [ -e "$1" ]; then
                owner=${1##*.}
                if [ "$owner" != "$$" ]; then
                    if kill -0 "$owner" 2>/dev/null; then running "$owner"; fi
                    # Renaming the dead owner's file succeeds for one run only.
                    mv "$1" "$stage/owner.$$" 2>/dev/null || continue
                fi
                restore
                empty
                break
            fi
            # Its maker may not have written the owner file yet. rmdir only removes an empty folder.
            sleep 3
            rmdir "$stage" 2>/dev/null || :
        elif [ -e "$stage" ] || [ -L "$stage" ]; then
            echo "Refusing $stage; it is not a folder you own" >&2; exit 1
        fi
    done
    swapped=0
    committed=0
    cleanup() {
        if [ "$committed" = 0 ] && [ "$swapped" = 1 ] && [ ! -d "$stage/new" ]; then mv "$prefix" "$stage/new"; fi
        # The owner file goes last, so that a killed cleanup can still be taken over.
        restore && { empty; rm -f "$stage/owner.$$"; rmdir "$stage" 2>/dev/null || :; }
    }
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM
    if [ -e "$prefix" ] && [ ! -f "$prefix/.conform-install" ]; then
        echo "Refusing unowned prefix: $prefix" >&2; exit 1
    fi
    if [ -e "$bin_dir/conform" ] || [ -L "$bin_dir/conform" ]; then
        owned_link=0
        if [ -L "$bin_dir/conform" ]; then
            target=$(readlink "$bin_dir/conform")
            case $target in /*) ;; *) target="$bin_dir/$target" ;; esac
            if [ -d "$prefix" ] && target_dir=$(cd "${target%/*}" 2>/dev/null && pwd -P); then
                prefix_dir=$(cd "$prefix" && pwd -P)
                case "$target_dir/" in "$prefix_dir/"*) owned_link=1 ;; esac
            elif [ "$target" = "$prefix/bin/conform" ]; then
                owned_link=1
            fi
        fi
        if [ "$owned_link" != 1 ]; then
            if [ -L "$bin_dir/conform" ]; then
                echo "$bin_dir/conform points to $(readlink "$bin_dir/conform"); remove that link or choose another CONFORM_BIN_DIR" >&2
            else
                echo "Refusing $bin_dir/conform; remove it or choose another CONFORM_BIN_DIR" >&2
            fi
            exit 1
        fi
    fi
    mkdir "$stage/new"
    if [ -n "$from_dir" ]; then
        set -- "$from_dir"/conform-*"$platform".tar.gz
        [ "$#" -eq 1 ] && [ -f "$1" ] || { echo "Expected one matching tarball" >&2; exit 1; }
        asset=${1##*/}
        cp "$1" "$stage/archive.tar.gz"
        cp "$from_dir/SHA256SUMS" "$stage/release-sums"
    else
        requested=${CONFORM_VERSION:-}
        requested=${requested#v}
        if [ -n "$requested" ]; then
            case $requested in *[!A-Za-z0-9.-]*|.*|-*) echo "Invalid version: $requested" >&2; exit 1 ;; esac
            base="https://github.com/$repo/releases/download/v$requested"
        else
            base="https://github.com/$repo/releases/latest/download"
        fi
        printf 'Downloading the checksums of release %s\n' "${requested:-latest}"
        if ! curl -fsSL "$base/SHA256SUMS" -o "$stage/release-sums"; then
            echo "Cannot download release ${requested:-latest}" >&2; exit 1
        fi
        asset=$(awk -v suffix="-$platform.tar.gz" '$2 ~ "^conform-" && substr($2, length($2)-length(suffix)+1) == suffix { print $2 }' "$stage/release-sums")
        case $asset in ''|*[!a-zA-Z0-9._-]*) echo "No matching archive in release ${requested:-latest}" >&2; exit 1;; esac
        if [ -n "$requested" ] && [ "$asset" != "conform-$requested-$platform.tar.gz" ]; then
            echo "Release $requested has no matching archive" >&2; exit 1
        fi
        printf 'Downloading %s\n' "$asset"
        curl $show "$base/$asset" -o "$stage/archive.tar.gz" || { echo "Cannot download release ${requested:-latest}" >&2; exit 1; }
    fi
    version=${asset#conform-}
    version=${version%-"$platform".tar.gz}
    [ "$version" != "$asset" ] && [ -n "$version" ] || { echo "Invalid archive name" >&2; exit 1; }
    expected=$(awk -v name="$asset" '$2 == name { print $1 }' "$stage/release-sums")
    actual=$(checksum "$stage/archive.tar.gz"); actual=${actual%% *}
    [ "$actual" = "$expected" ] || { echo "Checksum verification failed: $asset" >&2; exit 1; }
    tar -xzf "$stage/archive.tar.gz" -C "$stage/new"
    [ -f "$stage/new/SHA256SUMS" ] || { echo "Missing checksums" >&2; exit 1; }
    while IFS= read -r line; do
        expected=${line%% *}; name=${line#*  }
        case $name in ''|/*|../*|*/../*|*/..) echo "Invalid checksum path" >&2; exit 1;; esac
        [ -f "$stage/new/$name" ] || { echo "Missing file: $name" >&2; exit 1; }
        actual=$(checksum "$stage/new/$name"); actual=${actual%% *}
        [ "$actual" = "$expected" ] || { echo "Checksum verification failed: $name" >&2; exit 1; }
    done < "$stage/new/SHA256SUMS"
    if [ -d "$prefix/lean" ] && { [ "$skip_lean" = 1 ] || { [ -x "$prefix/lean/bin/lean" ] && [ -f "$prefix/lean/.version" ] && [ "$(cat "$prefix/lean/.version")" = v4.37.1 ]; }; }; then
        cp -R -l "$prefix/lean" "$stage/new/lean"
    elif [ "$skip_lean" != 1 ]; then
        lean_asset="lean-4.37.1-$lean_arch.zip"
        if [ -n "$from_dir" ]; then
            [ -f "$from_dir/$lean_asset" ] || { echo "Missing $lean_asset" >&2; exit 1; }
            cp "$from_dir/$lean_asset" "$stage/$lean_asset"
        else
            printf 'Downloading Lean 4.37.1 (about 1 GB)\n'
            curl $show "$base/$lean_asset" -o "$stage/$lean_asset" || { echo "Cannot download $lean_asset from release ${requested:-latest}" >&2; exit 1; }
        fi
        expected=$(awk -v name="$lean_asset" '$2 == name { print $1 }' "$stage/release-sums")
        actual=$(checksum "$stage/$lean_asset"); actual=${actual%% *}
        [ "$actual" = "$expected" ] || { echo "Checksum verification failed: $lean_asset" >&2; exit 1; }
        mkdir "$stage/lean-unpack"
        unzip -q "$stage/$lean_asset" -d "$stage/lean-unpack"
        [ -x "$stage/lean-unpack/lean-4.37.1-$lean_arch/bin/lean" ] || { echo "Invalid Lean archive" >&2; exit 1; }
        mv "$stage/lean-unpack/lean-4.37.1-$lean_arch" "$stage/new/lean"
        printf '%s\n' v4.37.1 > "$stage/new/lean/.version"
    fi
    "$stage/new/bin/conform" --version >/dev/null
    printf '%s\n' "$version" > "$stage/new/.conform-install"
    mkdir -p "$bin_dir"
    [ ! -d "$prefix" ] || mv "$prefix" "$stage/old"
    swapped=1
    [ ! -e "$prefix" ] || { echo "$prefix appeared during the install" >&2; exit 1; }
    mv "$stage/new" "$prefix"
    [ "$(readlink "$bin_dir/conform" 2>/dev/null)" = "$prefix/bin/conform" ] || ln -sfn "$prefix/bin/conform" "$bin_dir/conform"
    committed=1
    printf 'Installed conform %s in %s\n' "$version" "$prefix"
    case :$PATH: in
        *:"$bin_dir":*) ;;
        *) printf 'export PATH="%s:$PATH"\n' "$bin_dir" ;;
    esac
}
main "$@"

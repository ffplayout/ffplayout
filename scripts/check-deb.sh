#!/usr/bin/env bash
set -euo pipefail

package=${1:?Usage: check-deb.sh PACKAGE dynamic|static VERSION ARCHITECTURE [ALLOCATOR]}
linkage=${2:?Missing FFmpeg linkage mode}
version=${3:?Missing expected version}
architecture=${4:?Missing expected architecture}
expected_allocator=${5:-}

case "$linkage" in
    dynamic|static) ;;
    *) echo "Unknown FFmpeg linkage mode: $linkage" >&2; exit 1 ;;
esac

[[ $(dpkg-deb -f "$package" Package) == ffplayout ]]
[[ $(dpkg-deb -f "$package" Version) == "$version" ]]
[[ $(dpkg-deb -f "$package" Architecture) == "$architecture" ]]

directory=$(mktemp -d)
trap 'rm -rf -- "$directory"' EXIT
dpkg-deb -x "$package" "$directory"
binary="$directory/usr/bin/ffplayout"
needed=$(readelf -d "$binary")
dependencies=$(dpkg-deb -f "$package" Depends)
ffmpeg_libraries='lib(avcodec|avformat|avutil|avfilter|avdevice|swscale|swresample)'

printf 'Package: %s\nDepends: %s\n' "$package" "$dependencies"

if [[ $linkage == static ]]; then
    if grep -Eq "$ffmpeg_libraries" <<< "$needed $dependencies"; then
        echo 'Static FFmpeg package unexpectedly depends on FFmpeg shared libraries.' >&2
        exit 1
    fi
else
    # These five libraries are required by every dynamically linked engine build.
    for library in avcodec avformat avutil swscale swresample; do
        grep -Eq "Shared library: \[lib${library}\.so\." <<< "$needed"
        grep -Eq "(^|[ ,])lib${library}[0-9]+([ :,(]|$)" <<< "$dependencies"
    done
fi

if [[ -n $expected_allocator ]]; then
    # Run the locally built binary with allocator diagnostics enabled. Ignore
    # allocator interposition from the packaging shell's environment.
    if ! startup=$(env -u LD_PRELOAD -u LD_AUDIT MIMALLOC_VERBOSE=1 \
        MALLOC_CONF=confirm_conf:true "$binary" --version 2>&1); then
        printf 'Could not start the packaged ffplayout binary:\n%s\n' "$startup" >&2
        exit 1
    fi

    if grep -q '^mimalloc:' <<< "$startup"; then
        allocator=mimalloc
    elif grep -q '^<jemalloc>:' <<< "$startup"; then
        allocator=jemalloc
    else
        symbols=$(readelf --dyn-syms --wide "$binary")
        if awk '$7 != "UND" && $8 ~ /^malloc(@|$)/ { found = 1 } END { exit !found }' <<< "$symbols"; then
            allocator=unknown
        else
            allocator=system
        fi
    fi

    if [[ $allocator != "$expected_allocator" ]]; then
        printf 'Allocator mismatch: CARGO_FEATURES selects %s but the binary uses %s.\n' \
            "$expected_allocator" "$allocator" >&2
        exit 1
    fi
    printf 'Allocator: %s\n' "$allocator"
fi

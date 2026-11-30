#!/usr/bin/env bash
set -euo pipefail

package=${1:?Usage: test-deb-install.sh PACKAGE [CONTAINER_CLI] [IMAGE] [ALLOCATOR]}
container_cli=${2:-docker}
image=${3:-debian:trixie}
allocator=${4:-}
package=$(realpath "$package")

"$container_cli" run --rm --security-opt label=disable \
    -v "$package:/tmp/ffplayout.deb:ro" "$image" sh -ec '
        apt-get update
        DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends /tmp/ffplayout.deb
        if [ "$1" = mimalloc ]; then
            version=$(MIMALLOC_VERBOSE=1 /usr/bin/ffplayout --version 2>&1)
            printf "%s\n" "$version"
            printf "%s\n" "$version" | grep -q "^mimalloc:"
        else
            /usr/bin/ffplayout --version
        fi
    ' sh "$allocator"

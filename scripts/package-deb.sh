#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
source scripts/lib/deb-package.sh

output_directory=${1:?Usage: package-deb.sh OUTPUT_DIRECTORY dynamic|static [VERSION]}
linkage=${2:?Missing FFmpeg linkage mode}
version=${3:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}
distribution=$(deb_distribution_suffix /etc/os-release)
package_version=$(deb_package_version "$version" "$distribution" "$linkage" "${CARGO_FEATURES:-}")
allocator=$(allocator_from_features "${CARGO_FEATURES:-}")
architecture=$(dpkg --print-architecture)
filename="ffplayout_${package_version}_${architecture}.deb"
mkdir -p "$output_directory"
stage=$(mktemp -d "$output_directory/.ffplayout-deb.XXXXXXXX")
package="$stage/$filename"
trap 'rm -f -- "$package"; rmdir -- "$stage"' EXIT
args=(--no-build -p ffplayout --manifest-path crates/app/Cargo.toml --deb-version "$package_version" -o "$package")

if [[ ${CARGO_PROFILE_RELEASE_STRIP:-} == false ]]; then
    args+=(--no-strip)
fi

if [[ $architecture == arm64 ]]; then
    args+=(--variant arm64)
fi

cargo deb "${args[@]}"
bash scripts/check-deb.sh "$package" "$linkage" "$package_version" "$architecture" "$allocator"
mv -- "$package" "$output_directory/$filename"

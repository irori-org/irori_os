#!/usr/bin/env bash
# Puts a release's files in it, making it as a draft first when there is none:
#
#   GH_TOKEN=… GH_REPO=<owner>/<repo> \
#     .github/scripts/upload-release.sh <tag> <dist> <flags of `gh release create`>...
#
# The packages, SHA256SUMS and install.sh in <dist> go up, then `extensions.json` on its own, so a
# release that has that file is complete, and one that was cut short is filled in by running this
# again. A complete one is left alone: homes hold the checksums of its files from the index.
# Whoever calls this publishes the draft.
set -euo pipefail

usage="usage: upload-release.sh <tag> <dist> <flags of gh release create>..."
tag="${1:?$usage}"
dist="${2:?$usage}"
shift 2

why="$(mktemp)"
uploaded() {
    gh release view "$tag" --json assets \
        --jq '.assets[] | select(.state == "uploaded") | .name' 2>"$why"
}

if ! assets="$(uploaded)"; then
    # Only when there is none: after any other failure a second release could be made.
    grep -qi "release not found" "$why" || { cat "$why" >&2; exit 1; }
    gh release create "$tag" --draft "$@"
    assets=""
fi
if grep -qx extensions.json <<<"$assets"; then
    echo "$tag has all its files already; they stay as they are"
    exit 0
fi
files=("$dist"/*.tar.gz "$dist/SHA256SUMS")
# Only a release of Irori has the installer.
[[ ! -e "$dist/install.sh" ]] || files+=("$dist/install.sh")
gh release upload "$tag" "${files[@]}" --clobber
gh release upload "$tag" "$dist/extensions.json" --clobber

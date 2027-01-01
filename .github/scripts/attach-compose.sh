#!/usr/bin/env bash
# Adds compose.yaml to a release, naming that release's image instead of `latest`:
#
#   GH_TOKEN=… GH_REPO=<owner>/<repo> .github/scripts/attach-compose.sh <tag>
#
# Run it after the image is published: whoever downloads the file pulls that image. Running it
# again replaces the file with the same one.
set -euo pipefail

tag="${1:?usage: attach-compose.sh <tag>}"
source="$(dirname "$0")/../../install/docker/compose.yaml"
image="    image: ghcr.io/irori-org/irori"

found="$(grep -cFx "$image:latest" "$source" || true)"
if [[ "$found" != 1 ]]; then
    echo "::error::install/docker/compose.yaml should have the line '$image:latest' once, not $found times"
    exit 1
fi
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
sed "s|^$image:latest\$|$image:${tag#v}|" "$source" >"$work/compose.yaml"
gh release upload "$tag" "$work/compose.yaml" --clobber
echo "attached compose.yaml for ${tag#v} to $tag"

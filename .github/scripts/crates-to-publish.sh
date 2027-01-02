#!/usr/bin/env bash
# The crates whose version in this checkout isn't on crates.io, on one line, such as
# `irori-types irori-protocol`, or nothing:
#
#   .github/scripts/crates-to-publish.sh
#
# Nothing too while either crate has never been published: crates.io takes a crate's first version
# only from a person (CONTRIBUTING.md, "Publishing the crates"). A withdrawn version counts as
# published, because its number can't be used again. Failing to ask is an error, not a no.
set -euo pipefail

# In this order: irori-protocol depends on irori-types.
crates=(irori-types irori-protocol)
metadata="$(cargo metadata --locked --no-deps --format-version 1)"
answer="$(mktemp)"
trap 'rm -f "$answer"' EXIT

missing=()
for name in "${crates[@]}"; do
    version="$(jq -er --arg name "$name" \
        '.packages[] | select(.name == $name) | .version' <<<"$metadata")"
    url="https://index.crates.io/${name:0:2}/${name:2:2}/$name"
    status="$(curl --silent --show-error --retry 3 --max-time 30 \
        --output "$answer" --write-out '%{http_code}' "$url")"
    case "$status" in
        200) ;;
        404)
            echo "::warning::$name has never been published, so no crate is published now; see \"Publishing the crates\" in CONTRIBUTING.md" >&2
            exit 0
            ;;
        *)
            echo "::error::crates.io answered $status for $url" >&2
            exit 1
            ;;
    esac
    listed="$(jq -s --arg version "$version" 'any(.[]; .vers == $version)' "$answer")"
    if [[ "$listed" == true ]]; then
        echo "$name $version is on crates.io already" >&2
    else
        echo "$name $version is new" >&2
        missing+=("$name")
    fi
done
echo "${missing[*]-}"

#!/usr/bin/env bash
# The tag of the newest release of Irori by version, such as v1.10.0, or nothing when there is none:
#
#   GH_TOKEN=… GH_REPO=<owner>/<repo> .github/scripts/newest-irori.sh [<tag>]
#
# With a tag, the newest one before it. By version and not by date, because a patch of an older
# version (v1.9.1) can come out after v1.10.0. Drafts, pre-releases and extensions' releases don't
# count.
set -euo pipefail

before="${1:-}"
tags="$(gh api --paginate "repos/$GH_REPO/releases?per_page=100" --jq '
    .[] | select((.draft or .prerelease) | not) | .tag_name
        | select(test("^v[0-9]+[.][0-9]+[.][0-9]+$"))')"
if [[ -n "$before" ]]; then
    # A pre-release comes before its release, so it starts where that would.
    before="${before%%-*}"
    tags="$tags"$'\n'"$before"
fi
sort -Vu <<<"$tags" | awk -v before="$before" '
    before != "" && $0 == before { exit }
    NF { newest = $0 }
    END { if (newest != "") print newest }'

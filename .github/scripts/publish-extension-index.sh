#!/usr/bin/env bash
# Makes the index of extension releases again and publishes it, for both release workflows:
#
#   GH_TOKEN=… GH_REPO=<owner>/<repo> .github/scripts/publish-extension-index.sh
#
# Every published release that carries `extensions.json` (`cargo xtask extension-index describe`)
# is read, oldest first, and merged into `index.json` on the release `extension-index`, which is
# the one address Irori reads (`crates/irori/src/extension_index.rs`). A deleted release drops
# out the next time this runs.
set -euo pipefail

tag="extension-index"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Drafts and pre-releases are left out: nobody is offered one.
gh api --paginate "repos/$GH_REPO/releases?per_page=100" --jq '
    .[] | select((.draft or .prerelease) | not)
        | select(any(.assets[]; .name == "extensions.json"))
        | [.published_at, .tag_name] | @tsv' | sort >"$work/releases"

files=()
while IFS=$'\t' read -r _ release; do
    file="$work/$(printf '%06d' "${#files[@]}").json"
    gh release download "$release" --pattern extensions.json --output "$file"
    files+=("$file")
done <"$work/releases"
if [[ ${#files[@]} -eq 0 ]]; then
    echo "no published release has an extensions.json; nothing to index"
    exit 0
fi
cargo xtask extension-index merge --out "$work/index.json" "${files[@]}"

# A pre-release is never GitHub's "latest", which the installer and Irori's own update follow.
if ! gh release view "$tag" >/dev/null 2>&1; then
    gh release create "$tag" --prerelease --latest=false \
        --title "Index of extension releases" \
        --notes "Irori reads this file to find extension updates. It is written by the release workflows and is not a version of anything."
fi
# Replacing an asset deletes the old one first, so a failed upload is tried again rather than
# leaving none.
for attempt in 1 2 3 4 5; do
    if gh release upload "$tag" "$work/index.json" --clobber; then
        echo "published the index of ${#files[@]} releases"
        exit 0
    fi
    sleep $((attempt * ${RETRY_SECONDS:-5}))
done
echo "::error::could not upload the index; run the 'Extension index' workflow again"
exit 1

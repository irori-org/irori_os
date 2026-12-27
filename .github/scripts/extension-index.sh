#!/usr/bin/env bash
# The index of extension releases, made and published in two steps (extension-index.yml), so that
# the step that compiles code never holds a token that can write:
#
#   GH_TOKEN=… GH_REPO=<owner>/<repo> .github/scripts/extension-index.sh make <index.json>
#   GH_TOKEN=… GH_REPO=<owner>/<repo> .github/scripts/extension-index.sh publish <index.json>
#
# `make` reads every published release that carries `extensions.json` (`cargo xtask
# extension-index describe`), oldest first, and merges them. `publish` puts the result on the
# release `extension-index`, which is the one address Irori reads
# (`crates/irori/src/extension_index.rs`). A deleted release, and a version withdrawn in
# extensions/withdrawn.toml, drops out the next time this runs.
set -euo pipefail

usage="usage: extension-index.sh make|publish <index.json>"
step="${1:?$usage}"
index="${2:?$usage}"
tag="extension-index"

make_index() {
    local work release file
    local files=()
    work="$(mktemp -d)"
    # Drafts and pre-releases are left out: nobody is offered one.
    gh api --paginate "repos/$GH_REPO/releases?per_page=100" --jq '
        .[] | select((.draft or .prerelease) | not)
            | select(any(.assets[]; .name == "extensions.json"))
            | [.published_at, .tag_name] | @tsv' | sort >"$work/releases"
    while IFS=$'\t' read -r _ release; do
        file="$work/$(printf '%06d' "${#files[@]}").json"
        gh release download "$release" --pattern extensions.json --output "$file"
        files+=("$file")
    done <"$work/releases"
    # With no release left this is an empty index, which withdraws the last one.
    cargo xtask extension-index merge --out "$index" ${files[@]+"${files[@]}"}
    rm -rf "$work"
}

publish_index() {
    local attempt
    if ! gh release view "$tag" >/dev/null 2>&1; then
        if [[ "$(jq '.extensions | length' "$index")" == 0 ]]; then
            echo "no release has extensions and there is no index yet; nothing to publish"
            return
        fi
        # A pre-release is never GitHub's "latest", which the installer and Irori's own update
        # follow.
        gh release create "$tag" --prerelease --latest=false \
            --title "Index of extension releases" \
            --notes "Irori reads this file to find extension updates. It is written by the release workflows and is not a version of anything."
    fi
    # Replacing an asset deletes the old one first, so a failed upload is tried again rather than
    # leaving none.
    for attempt in 1 2 3 4 5; do
        if gh release upload "$tag" "$index" --clobber; then
            echo "published the index"
            return
        fi
        sleep $((attempt * ${RETRY_SECONDS:-5}))
    done
    echo "::error::could not upload the index; run the 'Extension index' workflow again"
    exit 1
}

case "$step" in
    make) make_index ;;
    publish) publish_index ;;
    *) echo "$usage" >&2; exit 2 ;;
esac

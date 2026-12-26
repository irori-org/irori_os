#!/usr/bin/env bash
# Runs Cargo for this extension, as `scripts/cargo.sh <command> [options]`.
#
# With IRORI_SOURCE set to a checkout of irori_os, the extension is built against the crates in
# that checkout instead of the published ones. This shows whether a change in Irori breaks it.
# Cargo.lock is put back afterwards, because it would name the checkout.
set -euo pipefail
cd "$(dirname "$0")/.."

if (($# == 0)); then
  echo "usage: scripts/cargo.sh <command> [options], such as scripts/cargo.sh test" >&2
  exit 2
fi
command="$1"
shift
if [[ -z "${IRORI_SOURCE:-}" ]]; then
  # CI builds exactly what the committed lock file names. On your own computer Cargo updates that
  # file after a change of name, version or dependency.
  if [[ -n "${CI:-}" && -f Cargo.lock ]]; then
    exec cargo "$command" --locked "$@"
  fi
  exec cargo "$command" "$@"
fi

crates="$(cd "$IRORI_SOURCE" && pwd)/crates"
saved="$(mktemp -d)"
[[ ! -f Cargo.lock ]] || cp Cargo.lock "$saved/"
restore() {
  rm -f Cargo.lock
  [[ ! -f "$saved/Cargo.lock" ]] || cp "$saved/Cargo.lock" .
  rm -rf "$saved"
}
trap restore EXIT
patch=(
  --config "patch.crates-io.irori-types.path=\"$crates/irori-types\""
  --config "patch.crates-io.irori-protocol.path=\"$crates/irori-protocol\""
)
# A lock file that names a published version would keep it.
[[ ! -f Cargo.lock ]] || cargo update --quiet "${patch[@]}" irori-types irori-protocol
status=0
cargo "$command" "${patch[@]}" "$@" || status=$?
# Cargo only warns when the checkout's crates do not fit the version in Cargo.toml, and then builds
# against the published ones, which would test nothing.
if grep -q '^\[\[patch.unused\]\]' Cargo.lock 2>/dev/null; then
  echo "error: Cargo.toml does not accept the version of the crates in $crates." >&2
  echo "Set irori-types and irori-protocol in Cargo.toml to that version, and update the code." >&2
  exit 1
fi
exit "$status"

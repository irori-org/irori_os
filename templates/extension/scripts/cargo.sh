#!/usr/bin/env bash
# Runs Cargo for this extension, as `scripts/cargo.sh <command> [options]`.
#
# With IRORI_SOURCE set to a checkout of irori_os, the extension is built against the crates in
# that checkout instead of the published ones. This shows whether a change in Irori breaks it.
# Cargo.lock is put back afterwards, because it would name the checkout.
set -euo pipefail
cd "$(dirname "$0")/.."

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
cargo "$command" \
  --config "patch.crates-io.irori-types.path=\"$crates/irori-types\"" \
  --config "patch.crates-io.irori-protocol.path=\"$crates/irori-protocol\"" \
  "$@"

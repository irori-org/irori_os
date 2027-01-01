#!/usr/bin/env bash
# Builds the extension for one kind of computer and packs it as Irori installs it:
#
#   scripts/package.sh [target] [build|zigbuild]
#
# writes dist/<program>-<target>.tar.gz. Without a target it is for this computer. `zigbuild`
# (cargo-zigbuild) builds the static Linux programs on a computer of another kind.
set -euo pipefail
cd "$(dirname "$0")/.."

target="${1:-$(rustc -vV | sed -n 's/^host: //p')}"
tool="${2:-build}"

# What the package holds is what the manifest names.
named() { sed -n "s/^$1 = \"\(.*\)\"\$/\1/p" irori-extension.toml; }
program="$(sed -n 's/^run = .*command = "bin\/\([^"]*\)".*/\1/p' irori-extension.toml)"
[[ -n "$program" ]] || { echo "irori-extension.toml has no run = { command = \"bin/…\" }" >&2; exit 1; }

scripts/cargo.sh "$tool" --release --target "$target"
built="$(cargo metadata --no-deps --format-version 1 | sed 's/.*"target_directory":"\([^"]*\)".*/\1/')"

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/bin" dist
install -m 755 "$built/$target/release/$program" "$stage/bin/$program"
for file in irori-extension.toml LICENSE "$(named icon)" "$(named config_schema)"; do
  [[ -n "$file" ]] || continue
  mkdir -p "$stage/$(dirname "$file")"
  install -m 644 "$file" "$stage/$file"
done

# The licence texts of the libraries in the program, when you have put them in this file.
[[ ! -f THIRD-PARTY-LICENSES ]] || install -m 644 THIRD-PARTY-LICENSES "$stage/"

# Pack `.`, not the names: Irori 1.9 keeps the program executable only when the archive's entries
# start with `./`. COPYFILE_DISABLE keeps macOS from adding files of its own.
package="dist/$program-$target.tar.gz"
COPYFILE_DISABLE=1 tar -czf "$package" -C "$stage" .
echo "$package"

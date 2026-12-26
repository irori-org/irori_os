#!/usr/bin/env bash
# Installs a package into a new, temporary Irori by its address, as a person would, and checks
# that the extension runs and finds a made-up monitor:
#
#   scripts/smoke.sh <irori program> <package.tar.gz>
#
# Everything is on this computer, on free ports, and is removed at the end.
set -euo pipefail
if (($# != 2)); then
  echo "usage: scripts/smoke.sh <irori program> <package.tar.gz>" >&2
  echo "Given $# arguments. If dist/ holds several packages, name one or delete the others." >&2
  exit 2
fi
irori="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
package="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
cd "$(dirname "$0")/.."

id="$(sed -n 's/^id = "\(.*\)"$/\1/p' irori-extension.toml)"
work="$(mktemp -d)"
pids=()
finish() {
  status=$?
  for pid in ${pids[@]+"${pids[@]}"}; do kill "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
  if ((status != 0)); then
    echo "--- Irori's log" >&2
    tail -n 40 "$work/irori.log" >&2 || true
  fi
  rm -rf "$work"
}
trap finish EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

read -r web files monitor < <(python3 - <<'PY'
import socket
held = [socket.socket() for _ in range(3)]
for s in held:
    s.bind(("127.0.0.1", 0))
print(*(s.getsockname()[1] for s in held))
PY
)

# Built before anything is started, so that the wait below is only for the extension.
scripts/cargo.sh build --example fake_monitor
built="$(cargo metadata --no-deps --format-version 1 | sed 's/.*"target_directory":"\([^"]*\)".*/\1/')"
"$built/debug/examples/fake_monitor" "$monitor" >/dev/null &
pids+=($!)
python3 -m http.server "$files" --bind 127.0.0.1 --directory "$(dirname "$package")" >/dev/null 2>&1 &
pids+=($!)

# The settings are in place before the install, so the extension starts with them.
mkdir -p "$work/config/extensions" "$work/data"
printf 'monitors = ["127.0.0.1:%s"]\n' "$monitor" >"$work/config/extensions/$id.toml"
url="http://127.0.0.1:$web"
"$irori" serve --data "$work/data" --config "$work/config" --bind "127.0.0.1:$web" \
  >"$work/irori.log" 2>&1 &
pids+=($!)

for _ in $(seq 100); do
  [[ -s "$work/data/setup.code" ]] && curl -fsS "$url/api/health" >/dev/null 2>&1 && break
  sleep 0.2
done
code="$(tr -d '[:space:]' <"$work/data/setup.code")" || fail "Irori did not start"

# Through the API: in Irori 1.9 the command for this, `irori extensions install-url`, fails.
answer="$(curl -sS -w ' (status %{http_code})' -X POST "$url/api/extensions/install" \
  -H "x-irori-setup-code: $code" -H 'content-type: application/json' \
  -d "{\"url\":\"http://127.0.0.1:$files/$(basename "$package")\",\"approve_full_access\":true}")"
[[ "$answer" == *"(status 204)" ]] || fail "the package was not installed: $answer"

extensions="" home=""
for _ in $(seq 100); do
  extensions="$(curl -fsS -H "x-irori-setup-code: $code" "$url/api/extensions")"
  home="$(curl -fsS -H "x-irori-setup-code: $code" "$url/api/home")"
  # The serial number of the made-up monitor: its device was found and described.
  if python3 - "$id" "$extensions" "$home" <<'PY'
import json, sys
id, extensions, home = sys.argv[1], json.loads(sys.argv[2]), sys.argv[3]
running = extensions.get(id, {}).get("state") == "running"
sys.exit(0 if running and "0a1b2c3d4e5f" in home else 1)
PY
  then
    echo "the extension runs in $("$irori" version | head -n 1) and found its device"
    exit 0
  fi
  sleep 0.2
done
echo "$extensions" >&2
fail "the extension did not start, or did not find its device"

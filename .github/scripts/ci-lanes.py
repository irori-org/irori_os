#!/usr/bin/env python3
"""Classify changed files into CI lanes for `.github/workflows/ci.yml`.

Fails open: any unrecognized path or non-pull-request event enables all lanes.
Stdlib only so it runs in under a second on ubuntu-latest.
"""

from __future__ import annotations

import os
import subprocess
import sys

ALL_LANES = {"check": True, "crates": True, "ui": True, "cross": True}
NO_LANES = {"check": False, "crates": False, "ui": False, "cross": False}

NON_CODE_FILES = {
    "LICENSE",
    "LICENSE.md",
    "LICENSE-MIT",
    "deny.toml",
    ".gitignore",
    ".github/CODEOWNERS",
    ".github/dependabot.yml",
    ".github/FUNDING.yml",
    ".github/PULL_REQUEST_TEMPLATE.md",
}

NON_CODE_PREFIXES = (
    "docs/",
    "assets/",
    "android/",
    ".github/ISSUE_TEMPLATE/",
)

ALL_LANE_FILES = {
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    ".github/workflows/ci.yml",
    ".github/scripts/ci-lanes.py",
    ".github/scripts/test_ci_lanes.py",
}

ALL_LANE_PREFIXES = (
    "xtask/",
    "crates/irori-types/",
    "schemas/",
)

CRATES_PREFIXES = (
    "crates/irori-protocol/",
    "fixtures/outside-extension/",
)

UI_PREFIXES = (
    "crates/irori-ui/",
    "crates/irori-ui-kit/",
    "extensions/automations/app/",
    "demo/",
)

CORE_BINARY_PREFIXES = (
    "crates/irori/",
    "crates/irori-core/",
    "crates/irori-config/",
    "crates/irori-helpers/",
    "crates/irori-recorder/",
    "crates/irori-rules/",
    "crates/irori-flow-types/",
    "crates/irori-flows/",
    "crates/irori-assist/",
    "crates/irori-client/",
    "crates/irori-cloud/",
)

CHECK_ONLY_PREFIXES = (
    "extensions/",
    "install/",
    "dev/",
    "fixtures/",
)


def is_non_code(path: str) -> bool:
    if path.endswith(".md"):
        return True
    if path in NON_CODE_FILES or path.startswith(NON_CODE_PREFIXES):
        return True
    if path.startswith(".github/workflows/") and path != ".github/workflows/ci.yml":
        return True
    if (
        path.startswith(".github/scripts/")
        and not path.endswith(".sh")
        and path not in {".github/scripts/ci-lanes.py", ".github/scripts/test_ci_lanes.py"}
    ):
        return True
    return False


def classify_paths(paths: list[str]) -> dict[str, bool]:
    lanes = dict(NO_LANES)
    for raw in paths:
        path = raw.strip()
        if not path:
            continue
        if is_non_code(path):
            continue
        if path in ALL_LANE_FILES or path.startswith(ALL_LANE_PREFIXES):
            return dict(ALL_LANES)
        if path.startswith(CRATES_PREFIXES):
            lanes["check"] = True
            lanes["crates"] = True
            continue
        if path.startswith(UI_PREFIXES):
            lanes["ui"] = True
            continue
        if path == "dev/smoke-test.sh" or path.startswith(CORE_BINARY_PREFIXES):
            lanes["check"] = True
            lanes["ui"] = True
            lanes["cross"] = True
            continue
        if path.startswith(CHECK_ONLY_PREFIXES) or (
            path.startswith(".github/scripts/") and path.endswith(".sh")
        ):
            lanes["check"] = True
            continue
        # Unknown path: fail open so nothing slips through unchecked.
        return dict(ALL_LANES)

    # `cross` embeds the `ui` artifact, so `ui` must run whenever `cross` runs.
    if lanes["cross"]:
        lanes["ui"] = True
    return lanes


def changed_files_for_pr() -> list[str] | None:
    try:
        out = subprocess.check_output(
            ["git", "diff", "--name-only", "HEAD^1", "HEAD"],
            text=True,
            stderr=subprocess.PIPE,
        )
    except (subprocess.CalledProcessError, FileNotFoundError):
        return None
    return [line for line in out.splitlines() if line.strip()]


def main() -> int:
    event_name = os.environ.get("GITHUB_EVENT_NAME", "")
    if event_name != "pull_request":
        lanes = dict(ALL_LANES)
    else:
        paths = changed_files_for_pr()
        lanes = dict(ALL_LANES) if paths is None else classify_paths(paths)

    output_path = os.environ.get("GITHUB_OUTPUT")
    lines = [f"{key}={'true' if value else 'false'}" for key, value in lanes.items()]
    for line in lines:
        print(line)
    if output_path:
        with open(output_path, "a", encoding="utf-8") as fh:
            for line in lines:
                fh.write(f"{line}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

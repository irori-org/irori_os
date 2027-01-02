#!/usr/bin/env python3
"""Choose the jobs of `.github/workflows/ci.yml` a pull request needs, from the files it changes.

Only changes known to leave a job's result alone skip it. Any other path, and anything but a pull
request, runs all of them. `test_ci_lanes.py` compares this with the crates' dependencies and the
files they include.

Standard library only, so it needs no install step.
"""

from __future__ import annotations

import os
import re
import subprocess

LANES = ("check", "template", "crates", "ui", "cross")

# Markdown that a test, a build or `cargo xtask` reads. All other Markdown is for people.
READ_MARKDOWN = {
    "crates/CHANGELOG.md",
    "crates/irori-protocol/README.md",
    "crates/irori-types/README.md",
    "crates/irori/dashboards/guide.md",
    "docs/specs/protocols.md",
}

# Files that no job here reads.
UNREAD_FILES = {
    ".github/CODEOWNERS",
    ".github/dependabot.yml",
    ".gitignore",
    "deny.toml",
}
UNREAD_PREFIXES = (
    ".github/ISSUE_TEMPLATE/",
    "android/",
    "assets/",
    "docs/",
)

# The web pages and the demo, which are outside the workspace.
UI_PREFIXES = (
    "crates/irori-ui-kit/",
    "crates/irori-ui/",
    "demo/",
    "extensions/automations/app/",
)

# An extension is a program of its own, so a change inside one leaves `irori` and the web page
# alone. Its icon is built into both, and the Eufy bridge's tests run in the `ui` job.
EXTENSION = re.compile(r"extensions/protocols/[^/]+/(?!icon\.svg$|bridge/)")

# Parts of `irori` that the published crates don't use. `irori-types` and `irori-protocol` are
# left out on purpose: they need every job.
PROGRAM_PREFIXES = (
    "crates/irori-client/",
    "crates/irori-cloud/",
    "crates/irori-config/",
    "crates/irori-core/",
    "crates/irori-flow-types/",
    "crates/irori-flows/",
    "crates/irori-helpers/",
    "crates/irori-recorder/",
    "crates/irori-rules/",
    "crates/irori/",
    "extensions/automations/",
    "extras/irori-assist/",
)


def lanes_for(path: str) -> set[str]:
    """The jobs whose result a change to `path` can affect."""
    if path in READ_MARKDOWN:
        return set(LANES)
    if path.endswith(".md") or path in UNREAD_FILES or path.startswith(UNREAD_PREFIXES):
        return set()
    if path.startswith(".github/workflows/") and path != ".github/workflows/ci.yml":
        return set()
    if path == "demo/snapshot.json":
        return {"check", "ui"}  # a test of `xtask` reads it too
    if path == "crates/irori-ui/index.html":
        return {"ui", "cross"}  # the smoke test looks at the page `irori` serves
    if path.startswith(UI_PREFIXES):
        return {"ui"}
    if EXTENSION.match(path):
        return {"check"}
    if path.startswith(PROGRAM_PREFIXES):
        return {"check", "template", "ui", "cross"}
    return set(LANES)


def classify(paths: list[str]) -> dict[str, bool]:
    wanted: set[str] = set()
    for path in paths:
        wanted |= lanes_for(path)
    if "cross" in wanted:
        wanted.add("ui")  # `cross` embeds the page `ui` builds
    return {lane: lane in wanted for lane in LANES}


def changed_files(repo: str | None = None) -> list[str]:
    """What the pull request changes: the checkout is its merge with the base branch."""
    # A moved file counts at both its old and its new path, hence `--no-renames`. `-z` keeps git
    # from quoting a name.
    out = subprocess.run(
        ["git", "diff", "--name-only", "--no-renames", "-z", "HEAD^1", "HEAD"],
        check=True,
        cwd=repo,
        stdout=subprocess.PIPE,
        text=True,
    ).stdout
    return [path for path in out.split("\0") if path]


def main() -> None:
    if os.environ.get("GITHUB_EVENT_NAME") == "pull_request":
        lanes = classify(changed_files())
    else:
        lanes = dict.fromkeys(LANES, True)
    lines = "".join(f"{lane}={str(run).lower()}\n" for lane, run in lanes.items())
    print(lines, end="")
    if output := os.environ.get("GITHUB_OUTPUT"):
        with open(output, "a", encoding="utf-8") as file:
            file.write(lines)


if __name__ == "__main__":
    main()

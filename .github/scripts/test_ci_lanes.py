import importlib.util
import os
import pathlib
import re
import subprocess
import tempfile
import tomllib
import unittest

SCRIPT = pathlib.Path(__file__).with_name("ci-lanes.py")
REPO = SCRIPT.parents[2]
SPEC = importlib.util.spec_from_file_location("ci_lanes", SCRIPT)
assert SPEC and SPEC.loader
ci_lanes = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ci_lanes)

ALL = set(ci_lanes.LANES)

# What each job compiles, apart from `check`, which takes the whole workspace.
BUILDS = {
    "template": ["crates/irori", "crates/irori-types", "crates/irori-protocol"],
    "crates": ["crates/irori-types", "crates/irori-protocol"],
    "ui": [
        "crates/irori-ui",
        "crates/irori-ui-kit",
        "demo/automations",
        "demo/rules",
        "extensions/automations/app",
    ],
    "cross": ["crates/irori"],
}


def manifest(folder: str) -> dict:
    return tomllib.loads((REPO / folder / "Cargo.toml").read_text(encoding="utf-8"))


WORKSPACE = manifest(".")["workspace"]


def relative(path: pathlib.Path) -> str:
    return pathlib.Path(os.path.normpath(path)).relative_to(REPO).as_posix()


def local_dependencies(folder: str) -> set[str]:
    """Folders of this repository that a crate is built from, tests left out."""
    found = set()
    package = manifest(folder)
    tables = [package, *package.get("target", {}).values()]
    for table in tables:
        for kind in ("dependencies", "build-dependencies"):
            for name, wanted in table.get(kind, {}).items():
                if not isinstance(wanted, dict):
                    continue
                if wanted.get("workspace"):
                    shared = WORKSPACE["dependencies"][name]
                    if isinstance(shared, dict) and "path" in shared:
                        found.add(relative(REPO / shared["path"]))
                elif "path" in wanted:
                    found.add(relative(REPO / folder / wanted["path"]))
    return found


def built_from(folders: list[str]) -> set[str]:
    seen: set[str] = set()
    todo = list(folders)
    while todo:
        folder = todo.pop()
        if folder not in seen:
            seen.add(folder)
            todo.extend(local_dependencies(folder))
    return seen


class LanesMatchTheRepository(unittest.TestCase):
    def test_every_job_is_classified_and_required_by_the_gate(self) -> None:
        workflow = (REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        jobs = workflow.split("\njobs:\n", 1)[1]
        names = set(re.findall(r"^  ([\w-]+):", jobs, re.MULTILINE))
        self.assertEqual(names, ALL | {"detect", "ci-gate"})
        gate = jobs.split("  ci-gate:\n", 1)[1]
        needs = re.search(r"^    needs: \[([^\]]+)\]", gate, re.MULTILINE)
        self.assertIsNotNone(needs)
        self.assertEqual(set(map(str.strip, needs[1].split(","))), ALL | {"detect"})
        for lane in ALL:
            self.assertIn(f"needs.{lane}.result", gate)
            self.assertIn(f'"{lane}:${lane.upper()}"', gate)

    def test_a_crate_runs_every_job_that_compiles_it(self) -> None:
        for lane, folders in BUILDS.items():
            for folder in sorted(built_from(folders)):
                with self.subTest(lane=lane, crate=folder):
                    self.assertIn(lane, ci_lanes.lanes_for(f"{folder}/src/lib.rs"))

    def test_a_workspace_crate_is_checked(self) -> None:
        for folder in WORKSPACE["members"]:
            with self.subTest(crate=folder):
                self.assertIn("check", ci_lanes.lanes_for(f"{folder}/src/lib.rs"))

    def test_an_included_file_runs_the_jobs_that_compile_it_in(self) -> None:
        compiled = {lane: built_from(folders) for lane, folders in BUILDS.items()}
        compiled["check"] = set(WORKSPACE["members"])
        include = re.compile(r'include_(?:str|bytes)!\(\s*"([^"]+)"')
        seen = 0
        for lane, folders in compiled.items():
            for folder in sorted(folders):
                for source in (REPO / folder).rglob("*.rs"):
                    # A crate inside another one's folder is its own.
                    owner = next(p for p in source.parents if (p / "Cargo.toml").is_file())
                    if relative(owner) != folder:
                        continue
                    for name in include.findall(source.read_text(encoding="utf-8")):
                        path = relative(source.parent / name)
                        seen += 1
                        with self.subTest(lane=lane, source=relative(source), file=path):
                            self.assertIn(lane, ci_lanes.lanes_for(path))
        self.assertGreater(seen, 0)

    def test_the_paths_named_in_the_script_exist(self) -> None:
        optional = {".github/CODEOWNERS", ".github/ISSUE_TEMPLATE/"}
        named = {
            *ci_lanes.READ_MARKDOWN,
            *ci_lanes.UNREAD_FILES,
            *ci_lanes.UNREAD_PREFIXES,
            *ci_lanes.UI_PREFIXES,
            *ci_lanes.PROGRAM_PREFIXES,
        }
        for path in sorted(named - optional):
            with self.subTest(path=path):
                self.assertTrue((REPO / path).exists())


class Lanes(unittest.TestCase):
    def assert_lanes(self, paths: list[str], expected: set[str]) -> None:
        chosen = {lane for lane, run in ci_lanes.classify(paths).items() if run}
        self.assertEqual(chosen, expected, paths)

    def test_what_no_job_reads_runs_none(self) -> None:
        self.assert_lanes(
            [
                "README.md",
                "docs/specs/config.md",
                ".github/CODEOWNERS",
                ".github/copilot-instructions.md",
                ".github/workflows/supply-chain.yml",
                "deny.toml",
            ],
            set(),
        )

    def test_markdown_that_is_read_runs_all(self) -> None:
        for path in ci_lanes.READ_MARKDOWN:
            self.assert_lanes([path], ALL)

    def test_an_extension_is_only_checked(self) -> None:
        self.assert_lanes(["extensions/protocols/bambu/src/lib.rs"], {"check"})

    def test_an_icon_is_built_into_the_program_and_the_demo(self) -> None:
        self.assert_lanes(["extensions/protocols/bambu/icon.svg"], ALL)

    def test_the_eufy_bridge_runs_the_job_with_its_tests(self) -> None:
        self.assertIn("ui", ci_lanes.lanes_for("extensions/protocols/eufy/bridge/bridge.mjs"))

    def test_the_web_page_alone_does_not_rebuild_the_program(self) -> None:
        self.assert_lanes(["crates/irori-ui/src/app.rs", "demo/fake.test.mjs"], {"ui"})

    def test_the_program_leaves_out_the_published_crates(self) -> None:
        for path in ["crates/irori/src/server.rs", "extensions/automations/src/lib.rs"]:
            self.assert_lanes([path], {"check", "template", "ui", "cross"})

    def test_shared_and_unknown_files_run_all(self) -> None:
        for path in [
            "LICENSE",
            "crates/irori-types/README.md",
            "crates/irori-protocol/README.md",
            "templates/extension/src/lib.rs",
            ".github/scripts/ci-lanes.py",
            ".github/workflows/ci.yml",
            "Cargo.lock",
            "brand-new-folder/something.rs",
            "crates/irori-protocol/src/lib.rs",
            "crates/irori-types/src/lib.rs",
            "dev/smoke-test.sh",
            "extensions/official.toml",
        ]:
            self.assert_lanes([path], ALL)

    def test_a_moved_file_counts_at_its_old_path_too(self) -> None:
        with tempfile.TemporaryDirectory() as repo:

            def git(*args: str) -> None:
                identity = ["-c", "user.name=test", "-c", "user.email=test@example.com"]
                subprocess.run(["git", *identity, *args], check=True, cwd=repo, capture_output=True)

            root = pathlib.Path(repo)
            (root / "src").mkdir()
            (root / "docs").mkdir()
            (root / "src/a.rs").write_text("fn main() {}\n" * 20)
            git("init")
            git("add", ".")
            git("commit", "-m", "before")
            git("mv", "src/a.rs", "docs/é.rs")
            git("commit", "-m", "after")
            self.assertEqual(sorted(ci_lanes.changed_files(repo)), ["docs/é.rs", "src/a.rs"])


if __name__ == "__main__":
    unittest.main()

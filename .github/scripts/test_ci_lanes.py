import importlib.util
import pathlib
import unittest

SCRIPT = pathlib.Path(__file__).with_name("ci-lanes.py")
SPEC = importlib.util.spec_from_file_location("ci_lanes", SCRIPT)
assert SPEC and SPEC.loader
ci_lanes = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ci_lanes)


class CiLanesTests(unittest.TestCase):
    def test_docs_and_repo_config_skip_all_heavy_lanes(self) -> None:
        self.assertEqual(
            ci_lanes.classify_paths(
                [
                    "README.md",
                    "docs/specs/config.md",
                    ".github/CODEOWNERS",
                    ".github/copilot-instructions.md",
                    ".github/workflows/supply-chain.yml",
                    "deny.toml",
                ]
            ),
            {"check": False, "crates": False, "ui": False, "cross": False},
        )

    def test_protocol_extension_runs_check_only(self) -> None:
        self.assertEqual(
            ci_lanes.classify_paths(["extensions/protocols/bambu/src/lib.rs"]),
            {"check": True, "crates": False, "ui": False, "cross": False},
        )

    def test_ui_only_runs_ui_lane(self) -> None:
        self.assertEqual(
            ci_lanes.classify_paths(["crates/irori-ui/src/app.rs", "demo/fake.test.mjs"]),
            {"check": False, "crates": False, "ui": True, "cross": False},
        )

    def test_core_binary_runs_check_ui_and_cross_but_not_crates(self) -> None:
        self.assertEqual(
            ci_lanes.classify_paths(["crates/irori/src/server.rs"]),
            {"check": True, "crates": False, "ui": True, "cross": True},
        )

    def test_protocol_sdk_runs_check_and_crates(self) -> None:
        self.assertEqual(
            ci_lanes.classify_paths(["crates/irori-protocol/src/lib.rs"]),
            {"check": True, "crates": True, "ui": False, "cross": False},
        )

    def test_irori_types_and_cargo_lock_run_all_lanes(self) -> None:
        for path in ["Cargo.lock", "crates/irori-types/src/lib.rs", ".github/workflows/ci.yml"]:
            self.assertEqual(
                ci_lanes.classify_paths([path]),
                {"check": True, "crates": True, "ui": True, "cross": True},
                path,
            )

    def test_shell_script_runs_check_lane(self) -> None:
        self.assertEqual(
            ci_lanes.classify_paths([".github/scripts/upload-release.sh"]),
            {"check": True, "crates": False, "ui": False, "cross": False},
        )

    def test_unknown_path_fails_open_to_all_lanes(self) -> None:
        self.assertEqual(
            ci_lanes.classify_paths(["brand-new-dir/something.rs"]),
            {"check": True, "crates": True, "ui": True, "cross": True},
        )


if __name__ == "__main__":
    unittest.main()

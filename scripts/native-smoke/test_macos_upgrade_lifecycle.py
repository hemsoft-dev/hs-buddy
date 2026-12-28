"""Unit tests for the macOS installed native upgrade lifecycle harness."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location(
    "macos_upgrade_lifecycle",
    Path(__file__).with_name("macos-upgrade-lifecycle.py"),
)
LIFECYCLE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(LIFECYCLE)


class MacosUpgradeLifecycleTests(unittest.TestCase):
    def test_require_runner_rejects_non_ci_or_escaped_output(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            with patch.object(LIFECYCLE.sys, "platform", "darwin"), patch.dict(
                LIFECYCLE.os.environ, {"GITHUB_ACTIONS": "false", "RUNNER_TEMP": str(root)}, clear=True
            ):
                with self.assertRaises(RuntimeError):
                    LIFECYCLE.require_runner(root / "out")

            with patch.object(LIFECYCLE.sys, "platform", "darwin"), patch.dict(
                LIFECYCLE.os.environ, {"GITHUB_ACTIONS": "true", "RUNNER_TEMP": str(root)}, clear=True
            ):
                with self.assertRaises(RuntimeError):
                    LIFECYCLE.require_runner(root)
                resolved = LIFECYCLE.require_runner(root / "macos-lifecycle")
                self.assertEqual(resolved, (root / "macos-lifecycle").resolve())

    def test_validate_manifest_checks_target_head_and_dmg_checksum(self):
        with tempfile.TemporaryDirectory() as raw:
            pkg_dir = Path(raw)
            dmg = pkg_dir / "Buddy Native_0.1.1698_aarch64.dmg"
            dmg.write_bytes(b"synthetic-dmg-payload")
            manifest = {
                "sourceDirty": False,
                "sourceSha": "abc123",
                "profile": "release",
                "target": "aarch64-apple-darwin",
                "version": "0.1.1698",
                "binarySha256": "deadbeef",
                "package": {"file": dmg.name, "sha256": LIFECYCLE.digest(dmg)},
            }
            LIFECYCLE.write_json(pkg_dir / "build.json", manifest)
            parsed, parsed_dmg = LIFECYCLE.validate_manifest(pkg_dir, "abc123", "arm64")
            self.assertEqual(parsed["version"], "0.1.1698")
            self.assertEqual(parsed_dmg, dmg)

            with self.assertRaises(RuntimeError):
                LIFECYCLE.validate_manifest(pkg_dir, "wrong-sha", "arm64")
            with self.assertRaises(RuntimeError):
                LIFECYCLE.validate_manifest(pkg_dir, "abc123", "x86_64")

    def test_app_environment_isolates_home_and_excludes_secrets(self):
        with tempfile.TemporaryDirectory() as raw:
            profile = Path(raw) / "profile"
            with patch.dict(
                LIFECYCLE.os.environ,
                {"PATH": "/usr/bin", "GH_TOKEN": "secret", "GITHUB_TOKEN": "secret2", "HOME": "/Users/real"},
                clear=True,
            ):
                env = LIFECYCLE.app_environment(profile, "http://127.0.0.1:3210")
            self.assertEqual(env["HOME"], str(profile / "home"))
            self.assertEqual(env["BUDDY_CONFIG_PATH"], str(profile / "config.json"))
            self.assertEqual(env["BUDDY_CONVEX_URL"], "http://127.0.0.1:3210")
            self.assertNotIn("GH_TOKEN", env)
            self.assertNotIn("GITHUB_TOKEN", env)

    def test_seed_and_assert_profile_preserved(self):
        with tempfile.TemporaryDirectory() as raw:
            profile = Path(raw)
            LIFECYCLE.seed_profile(profile)
            LIFECYCLE.assert_profile_preserved(profile, (920, 640))

            # Changing window-state beyond tolerance must fail.
            with self.assertRaises(RuntimeError):
                LIFECYCLE.assert_profile_preserved(profile, (880, 620))

            # Removing sentinel from config.json must fail.
            cfg = json.loads((profile / "config.json").read_text(encoding="utf-8"))
            cfg.pop("macosUpgradeSentinel")
            LIFECYCLE.write_json(profile / "config.json", cfg)
            with self.assertRaises(RuntimeError):
                LIFECYCLE.assert_profile_preserved(profile, (920, 640))

    def test_expected_version_and_workflow_fixture_env(self):
        self.assertEqual(LIFECYCLE.expected_version_output("0.1.1698"), "Buddy Native 0.1.1698")
        workflow = Path(__file__).resolve().parents[2] / ".github/workflows/native-os-qualify.yml"
        step = (
            workflow.read_text(encoding="utf-8")
            .split("- name: Qualify macOS installed native upgrade lifecycle", 1)[1]
            .split("\n      - name:", 1)[0]
        )
        self.assertIn("if: runner.os == 'macOS'", step)
        self.assertIn("BUDDY_SETTINGS_FIXTURE: '1'", step)

    def test_install_bundle_from_dmg_verifies_signed_sha_across_reinstall(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            apps = root / "apps"
            apps.mkdir()
            dmg = root / "Buddy Native_0.1.1698_aarch64.dmg"
            dmg.write_bytes(b"dmg")
            license_bytes = (LIFECYCLE.ROOT / "LICENSE").read_bytes()

            def fake_run(args, **_kwargs):
                if args[0] == "ditto":
                    dest = Path(args[2])
                    (dest / "Contents/MacOS").mkdir(parents=True, exist_ok=True)
                    (dest / "Contents/Resources").mkdir(parents=True, exist_ok=True)
                    (dest / "Contents/Info.plist").write_text("plist", encoding="utf-8")
                    (dest / "Contents/Resources/LICENSE").write_bytes(license_bytes)
                    (dest / "Contents/MacOS/buddy-native").write_bytes(b"ad-hoc-signed-macho")

            plist_values = iter([
                "com.hemsoft.buddy.native\n",
                "0.1.1698\n",
                "15.0\n",
                "com.hemsoft.buddy.native\n",
                "0.1.1698\n",
                "15.0\n",
                "com.hemsoft.buddy.native\n",
                "0.1.1698\n",
                "15.0\n",
            ])

            with patch.dict(LIFECYCLE.os.environ, {"RUNNER_TEMP": str(root)}, clear=True), \
                    patch.object(LIFECYCLE.subprocess, "run", side_effect=fake_run), \
                    patch.object(LIFECYCLE.subprocess, "check_output", side_effect=lambda *_, **__: next(plist_values)):
                _, _, first_sha = LIFECYCLE.install_bundle_from_dmg(dmg, apps, "0.1.1698")
                _, _, second_sha = LIFECYCLE.install_bundle_from_dmg(
                    dmg, apps, "0.1.1698", expected_signed_sha=first_sha
                )
                self.assertEqual(first_sha, second_sha)
                with self.assertRaisesRegex(RuntimeError, "signed binary SHA-256"):
                    LIFECYCLE.install_bundle_from_dmg(dmg, apps, "0.1.1698", expected_signed_sha="0" * 64)


if __name__ == "__main__":
    unittest.main()

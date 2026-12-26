import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


runner = load("scene-runner")
evidence = load("prepare-evidence")


class EvidenceStaging(unittest.TestCase):
    def test_preserves_receipts_and_does_not_follow_fixture_links(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            source = root / "evidence"
            source.mkdir()
            (source / "actions.jsonl").write_text('{"action":"outside-dark"}\n')
            (source / "frame.png").write_bytes(b"capture")
            outside = root / "outside"
            outside.mkdir()
            (outside / "keep.txt").write_text("outside")
            try:
                (source / "outside-link").symlink_to(outside, target_is_directory=True)
                (source / "broken-link").symlink_to(root / "gone")
            except OSError as failure:
                self.skipTest(f"Symlink creation unavailable: {failure}")
            receipt = evidence.stage(source, root / "upload")
            self.assertEqual(receipt["files"], 2)
            self.assertEqual(receipt["skippedLinksOrSpecialFiles"], ["broken-link", "outside-link"])
            self.assertEqual((root / "upload/actions.jsonl").read_bytes(), (source / "actions.jsonl").read_bytes())
            self.assertEqual((root / "upload/frame.png").read_bytes(), b"capture")
            self.assertFalse((root / "upload/outside-link").exists())
            self.assertEqual((outside / "keep.txt").read_text(), "outside")

    def test_rejects_recursive_staging(self):
        with tempfile.TemporaryDirectory() as raw:
            with self.assertRaises(ValueError):
                evidence.stage(Path(raw), Path(raw) / "upload")

    @unittest.skipUnless(os.name == "nt", "Windows Crew junction fixture")
    def test_does_not_follow_windows_junctions(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            source, outside = root / "evidence", root / "outside"
            source.mkdir()
            outside.mkdir()
            (outside / "keep.txt").write_text("outside")
            junction = source / "outside-link"
            subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", str(junction), str(outside)],
                check=True, capture_output=True, creationflags=subprocess.CREATE_NO_WINDOW)
            try:
                receipt = evidence.stage(source, root / "upload")
                self.assertEqual(receipt["files"], 0)
                self.assertEqual(receipt["skippedLinksOrSpecialFiles"], ["outside-link"])
                self.assertEqual((outside / "keep.txt").read_text(), "outside")
            finally:
                junction.rmdir()


class SceneBudget(unittest.TestCase):
    def test_failure_remains_failure_with_timing_receipts(self):
        with tempfile.TemporaryDirectory() as raw:
            receipt = Path(raw) / "timing.jsonl"
            code = runner.run_scene("settings", [sys.executable, "-c", "raise SystemExit(7)"], 5, receipt)
            self.assertEqual(code, 7)
            records = [json.loads(line) for line in receipt.read_text().splitlines()]
            self.assertEqual([r["state"] for r in records], ["started", "failed"])
            self.assertEqual(records[-1]["exitCode"], 7)

    def test_timeout_stops_owned_descendants_and_keeps_receipts(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            heartbeat = root / "heartbeat"
            child = root / "child.py"
            child_body = [
                "import pathlib, signal, sys, time",
                "if hasattr(signal, 'SIGTERM'):",
                "    try: signal.signal(signal.SIGTERM, signal.SIG_IGN)",
                "    except (OSError, ValueError): pass",
                "while True:",
                "    pathlib.Path(sys.argv[1]).write_text(str(time.monotonic()))",
                "    time.sleep(.02)",
            ]
            child.write_text("\n".join(child_body) + "\n")
            command = [
                sys.executable,
                "-c",
                "import subprocess,sys,time; subprocess.Popen(sys.argv[1:]); time.sleep(60)",
                sys.executable,
                str(child),
                str(heartbeat),
            ]
            receipt = root / "timing.jsonl"
            started = time.monotonic()
            self.assertEqual(runner.run_scene("crew", command, 1, receipt), 124)
            self.assertLess(time.monotonic() - started, 12)
            self.assertTrue(heartbeat.exists(), "The owned child must have actually started")
            time.sleep(.15)
            last = heartbeat.read_text()
            time.sleep(.2)
            self.assertEqual(heartbeat.read_text(), last)
            records = [json.loads(line) for line in receipt.read_text().splitlines()]
            self.assertEqual([r["state"] for r in records], ["started", "timed-out"])


class SceneManifestAndSuite(unittest.TestCase):
    MANIFEST = Path(__file__).with_name("scenes.json")

    def test_manifest_covers_every_platform_and_timeout(self):
        manifest = runner.load_manifest(self.MANIFEST)
        windows = [s["name"] for s in runner.select_scenes(manifest, "windows")]
        linux = [s["name"] for s in runner.select_scenes(manifest, "linux")]
        macos = [s["name"] for s in runner.select_scenes(manifest, "macos")]
        self.assertEqual(
            macos,
            [
                "desktop",
                "macos-menus",
                "settings",
                "github",
                "terminal",
                "copilot",
                "todoist",
                "tempo",
                "automation",
                "ralph",
                "crew",
                "bookmarks",
                "browser",
                "tab-menu",
            ],
        )
        self.assertEqual(windows, [s for s in macos if s != "macos-menus"])
        self.assertEqual(linux, [s for s in windows if s != "desktop"])
        plan = runner.plan_linux_scenes(manifest, "")
        self.assertTrue(plan["runContainerDesktop"])
        self.assertEqual(plan["hostScenes"], linux)
        self.assertEqual(
            runner.plan_linux_scenes(manifest, "desktop"),
            {"runContainerDesktop": True, "hostScenes": []},
        )
        self.assertEqual(
            runner.plan_linux_scenes(manifest, "tab-menu"),
            {"runContainerDesktop": False, "hostScenes": ["tab-menu"]},
        )

    def test_rejects_unknown_empty_or_unsupported_scenes(self):
        manifest = runner.load_manifest(self.MANIFEST)
        with self.assertRaises(ValueError):
            runner.select_scenes(manifest, "windows", "macos-menus")
        with self.assertRaises(ValueError):
            runner.select_scenes(manifest, "linux", "nonexistent")
        with self.assertRaises(ValueError):
            runner.select_scenes(manifest, "macos", "settings,,github")

    def test_invocation_sets_fixture_env_secret_session_and_intel_multiplier(self):
        manifest = runner.load_manifest(self.MANIFEST)
        by_name = {s["name"]: s for s in manifest["scenes"]}
        script_dir = self.MANIFEST.parent

        cmd, env, timeout = runner.build_scene_invocation(
            by_name["desktop"],
            script_dir,
            "windows",
            "C:/Buddy.exe",
            Path("/out"),
            "1.0.0",
            "abc123",
            base_env={"BUDDY_SETTINGS_FIXTURE": "1"},
        )
        self.assertNotIn("BUDDY_SETTINGS_FIXTURE", env)
        self.assertIn("--output", cmd)
        self.assertEqual(cmd[cmd.index("--output") + 1], str(Path("/out") / "desktop"))
        self.assertEqual(timeout, 1200.0)
        # Every scene on every platform must use a dedicated fresh subdirectory.
        for entry in manifest["scenes"]:
            for plat in entry["platforms"]:
                resolved = runner.resolve_output_dir(entry, plat, Path("/out"))
                self.assertNotEqual(resolved, Path("/out"), f"{entry['name']} on {plat}")

        cmd_tempo, env_tempo, timeout_tempo = runner.build_scene_invocation(
            by_name["tempo"],
            script_dir,
            "linux",
            "/usr/bin/buddy-native",
            Path("/out"),
            "1.0.0",
            "abc123",
            base_env={},
        )
        self.assertEqual(env_tempo["BUDDY_SETTINGS_FIXTURE"], "1")
        self.assertEqual(cmd_tempo[0], "bash")
        self.assertTrue(cmd_tempo[1].endswith("todoist-secret-session.sh"))
        self.assertIn("--source-sha", cmd_tempo)
        self.assertEqual(timeout_tempo, 2100.0)

        cmd_arm, _, timeout_arm = runner.build_scene_invocation(
            by_name["settings"],
            script_dir,
            "macos",
            "/app/buddy-native",
            Path("/out"),
            "1.0.0",
            "abc123",
            package_directory="/pkg",
            arch="arm64",
            base_env={},
        )
        self.assertIn("--compare-placement", cmd_arm)
        self.assertEqual(timeout_arm, 1200.0)

        cmd_arm_reused, _, _ = runner.build_scene_invocation(
            by_name["settings"],
            script_dir,
            "macos",
            "/app/buddy-native",
            Path("/out"),
            "1.0.0",
            "abc123",
            package_directory="/pkg",
            arch="arm64",
            skip_placement_comparison=True,
            base_env={},
        )
        self.assertNotIn("--compare-placement", cmd_arm_reused)

        _, _, timeout_intel = runner.build_scene_invocation(
            by_name["copilot"],
            script_dir,
            "macos",
            "/app/buddy-native",
            Path("/out"),
            "1.0.0",
            "abc123",
            arch="x86_64",
            base_env={},
        )
        self.assertEqual(timeout_intel, 3600.0)

    def test_suite_runs_all_scenes_after_failure_and_fails_closed_on_missing_receipts(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            out = root / "evidence"
            step_summary = root / "step-summary.md"
            seen = []

            def fake_runner(name, command, timeout, receipts, env=None):
                seen.append(name)
                receipts.parent.mkdir(parents=True, exist_ok=True)
                state = "failed" if name == "github" else "passed"
                code = 1 if name == "github" else 0
                with receipts.open("a", encoding="utf-8") as stream:
                    stream.write(
                        json.dumps({"scene": name, "state": state, "exitCode": code, "elapsedSeconds": 1.5}) + "\n"
                    )
                return code

            code = runner.run_suite(
                manifest_path=self.MANIFEST,
                target_platform="windows",
                executable="Buddy.exe",
                output_root=out,
                version="1.0.0",
                source_sha="deadbeef",
                requested_raw="settings,github,tab-menu",
                runner=fake_runner,
                step_summary_path=step_summary,
            )
            self.assertEqual(code, 1)
            # Must continue to tab-menu after github fails.
            self.assertEqual(seen, ["settings", "github", "tab-menu"])
            summary = json.loads((out / "scene-summary.json").read_text(encoding="utf-8"))
            self.assertFalse(summary["allPassed"])
            self.assertEqual(summary["passedCount"], 2)
            self.assertEqual(summary["failedCount"], 1)
            self.assertEqual(summary["missingCount"], 0)
            self.assertIn("| `github` | failed |", step_summary.read_text(encoding="utf-8"))

            # Fail closed when a scene emits no terminal receipt.
            missing_eval = runner.evaluate_receipts(["settings", "unrecorded"], out / "scene-timings.jsonl")
            self.assertFalse(missing_eval["allPassed"])
            self.assertEqual(missing_eval["missingCount"], 1)

            # Extra expected receipts (such as Linux container desktop-x11/desktop-wayland)
            # are included in the unified summary and fail closed if missing or failed.
            extra_code = runner.run_suite(
                manifest_path=self.MANIFEST,
                target_platform="linux",
                executable="/usr/bin/buddy-native",
                output_root=root / "linux-out",
                version="1.0.0",
                source_sha="deadbeef",
                requested_raw="settings",
                extra_expected_raw="desktop-x11,desktop-wayland",
                runner=fake_runner,
                step_summary_path=root / "linux-summary.md",
            )
            self.assertEqual(extra_code, 1)
            linux_summary = json.loads((root / "linux-out" / "scene-summary.json").read_text(encoding="utf-8"))
            self.assertEqual(linux_summary["missingCount"], 2)

            # Interrupt (130) stops launching further scenes while still writing summary.
            interrupted_seen = []

            def interrupt_runner(name, command, timeout, receipts, env=None):
                interrupted_seen.append(name)
                receipts.parent.mkdir(parents=True, exist_ok=True)
                with receipts.open("a", encoding="utf-8") as stream:
                    stream.write(json.dumps({"scene": name, "state": "interrupted", "elapsedSeconds": 0.5}) + "\n")
                return 130

            interrupt_code = runner.run_suite(
                manifest_path=self.MANIFEST,
                target_platform="windows",
                executable="Buddy.exe",
                output_root=root / "interrupt-out",
                version="1.0.0",
                source_sha="deadbeef",
                requested_raw="settings,github,tab-menu",
                runner=interrupt_runner,
                step_summary_path=root / "interrupt-summary.md",
            )
            self.assertEqual(interrupt_code, 1)
            self.assertEqual(interrupted_seen, ["settings"])
            interrupt_summary = json.loads((root / "interrupt-out" / "scene-summary.json").read_text(encoding="utf-8"))
            self.assertEqual(interrupt_summary["failedCount"], 1)
            self.assertEqual(interrupt_summary["missingCount"], 2)
            # Ensure Windows scenes do not disable Ctrl+C via CREATE_NEW_PROCESS_GROUP.
            self.assertNotIn("CREATE_NEW_PROCESS_GROUP", Path(runner.__file__).read_text(encoding="utf-8"))

    def test_shard_plan_and_merged_receipt_aggregation(self):
        manifest = runner.load_manifest(self.MANIFEST)
        win_plan = runner.plan_shards(manifest, "windows")
        self.assertEqual(len(win_plan["shards"]), 4)
        self.assertTrue(win_plan["needsTerminalProbe"])
        self.assertEqual(len(win_plan["expectedScenes"]), 13)

        linux_plan = runner.plan_shards(manifest, "linux")
        self.assertEqual(len(linux_plan["shards"]), 5)
        self.assertEqual(linux_plan["shards"][0], {"shard": "container", "scenes": "desktop"})
        self.assertIn("desktop-x11", linux_plan["expectedScenes"])
        self.assertIn("desktop-wayland", linux_plan["expectedScenes"])
        self.assertEqual(len(linux_plan["expectedScenes"]), 14)

        mac_plan = runner.plan_shards(manifest, "macos")
        self.assertEqual(len(mac_plan["shards"]), 5)
        self.assertEqual(len(mac_plan["expectedScenes"]), 14)

        diag_plan = runner.plan_shards(manifest, "windows", "tab-menu")
        self.assertEqual(diag_plan["shards"], [{"shard": "diagnostic", "scenes": "tab-menu"}])
        self.assertEqual(diag_plan["expectedScenes"], ["tab-menu"])
        self.assertFalse(diag_plan["needsTerminalProbe"])

        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            (root / "shard-1").mkdir()
            (root / "shard-2").mkdir()
            (root / "shard-1" / "scene-timings.jsonl").write_text(
                json.dumps({"scene": "tempo", "state": "passed", "exitCode": 0, "elapsedSeconds": 10.0}) + "\n",
                encoding="utf-8",
            )
            (root / "shard-2" / "scene-timings.jsonl").write_text(
                json.dumps({"scene": "tab-menu", "state": "passed", "exitCode": 0, "elapsedSeconds": 2.0}) + "\n",
                encoding="utf-8",
            )
            merged = runner.merge_receipt_files(root, root / "merged" / "scene-timings.jsonl")
            ok_eval = runner.evaluate_receipts(["tempo", "tab-menu"], merged)
            self.assertTrue(ok_eval["allPassed"])
            missing_eval = runner.evaluate_receipts(["tempo", "tab-menu", "copilot"], merged)
            self.assertFalse(missing_eval["allPassed"])
            self.assertEqual(missing_eval["missingCount"], 1)


if __name__ == "__main__":
    unittest.main()

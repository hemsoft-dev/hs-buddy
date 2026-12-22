"""Require real backend deltas for the installed category-open scene."""
import importlib.util
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch


spec = importlib.util.spec_from_file_location("settings_activity", Path(__file__).with_name("settings-activity.py"))
activity = importlib.util.module_from_spec(spec)
spec.loader.exec_module(activity)
settings_spec = importlib.util.spec_from_file_location("settings_desktop_activity_test", Path(__file__).with_name("settings-desktop.py"))
settings = importlib.util.module_from_spec(settings_spec)
settings_spec.loader.exec_module(settings)


class CategoryActivity(unittest.TestCase):
    def test_exact_delta_rejects_missing_duplicate_and_foreign_events(self):
        # Three category opens, the launch's Dashboard, one closed session.
        closed = {"tabsOpened": 4, "appLaunches": 1, "totalUptimeMs": 900}
        activity.require_delta({}, closed, 3)
        activity.require_delta(closed, dict(closed, tabsOpened=5, appLaunches=2, totalUptimeMs=1800), 0)
        for after in (dict(closed, tabsOpened=3), dict(closed, tabsOpened=5),
                      dict(closed, appLaunches=0), dict(closed, appLaunches=2),
                      dict(closed, totalUptimeMs=0), dict(closed, lastSessionStart=1),
                      dict(closed, prsViewed=1), {"tabsOpened": 4}):
            with self.subTest(after=after), self.assertRaises(RuntimeError):
                activity.require_delta({}, after, 3)

    def test_restart_does_not_count_and_fixture_configuration_is_restored(self):
        with TemporaryDirectory() as directory:
            output = Path(directory)
            config = output / "config.json"
            original = b'{"ui":{"theme":"dark","bgPrimary":"#1e1e1e","fontColor":"#cccccc"},"synthetic":"unchanged"}\n'
            config.write_bytes(original)
            backend = Mock()
            backend.query.side_effect = [{}, {"tabsOpened": 4, "appLaunches": 1, "totalUptimeMs": 900},
                {"tabsOpened": 5, "appLaunches": 2, "totalUptimeMs": 1800}]
            driver = Mock()
            def drive(name, *_args, **_kwargs):
                if name == "category-restored-light":
                    ui = json.loads(config.read_text())["ui"]
                    self.assertEqual(ui["theme"], "light")
                    self.assertEqual(ui["bgPrimary"], "#ffffff")
                    self.assertEqual(ui["fontColor"], "#1f1f1f")
                    self.assertEqual(ui["statusBarBg"], "#f3f3f3")
                return output / name
            driver.drive.side_effect = drive
            verify = Mock()
            activity.qualify(driver, backend, config, output, verify)
            self.assertEqual(config.read_bytes(), original)
            self.assertEqual(verify.call_count, 2)
            self.assertEqual(driver.drive.call_args_list[0].args[1][:3], [
                ("nav", "Accounts"), ("nav", "Accounts"), ("nav", "Appearance")])
            self.assertTrue(driver.drive.call_args_list[0].kwargs["record"])
            self.assertNotIn("nav", [item[0] for item in driver.drive.call_args_list[1].args[1]])
            receipt = json.loads((output / "category-activity.json").read_text())
            self.assertEqual((receipt["explicitOpens"], receipt["restartOpens"]), (3, 0))

    def test_actual_windows_ocr_requires_unique_accounts_content_without_button_ocr(self):
        self.require_captured_accounts_content("settings-category-restored-windows.json")

    def test_actual_macos_ocr_requires_unique_accounts_content_without_button_ocr(self):
        self.require_captured_accounts_content("settings-category-restored-macos-intel.json")

    def test_appearance_capture_accepts_wave1_swatch_layout_without_accent_word(self):
        with TemporaryDirectory() as directory:
            output = Path(directory)
            config = output / "config.json"
            config.write_text('{"ui":{"theme":"dark"}}')
            backend = Mock()
            backend.query.side_effect = [{}, {"tabsOpened": 4, "appLaunches": 1, "totalUptimeMs": 900},
                {"tabsOpened": 5, "appLaunches": 2, "totalUptimeMs": 1800}]
            driver = Mock()
            def drive(name, *_args, **_kwargs):
                target = output / name
                target.mkdir()
                return target
            driver.drive.side_effect = drive
            wave1_appearance = "settings\nappearance\ntheme\na\nlight\ncolors\nbrand\n#0e639c\nsave\nstatus bar\nstatus bar background\nstatus bar text and icons"
            restored_accounts = "settings\nwelcome to buddy. add your first account to get started.\ngithub enterprise slug"
            def ocr(_tool, path, *_args, **_kwargs):
                return wave1_appearance if Path(path).name == "three-category-opens-dark.png" else restored_accounts
            with patch.object(settings, "run", side_effect=ocr):
                activity.qualify(driver, backend, config, output, settings.verify_text)

    def require_captured_accounts_content(self, filename):
        fixture = json.loads(Path(__file__).with_name("fixtures").joinpath(filename).read_text())
        for missing in (None, "Welcome to Buddy", "enterprise slug"):
            with self.subTest(missing=missing), TemporaryDirectory() as directory:
                output = Path(directory)
                config = output / "config.json"
                config.write_text('{"ui":{"theme":"dark"}}')
                backend = Mock()
                backend.query.side_effect = [{}, {"tabsOpened": 4, "appLaunches": 1, "totalUptimeMs": 900},
                {"tabsOpened": 5, "appLaunches": 2, "totalUptimeMs": 1800}]
                driver = Mock()
                def drive(name, *_args, **_kwargs):
                    target = output / name
                    target.mkdir()
                    return target
                driver.drive.side_effect = drive
                def ocr(_tool, path, *_args, **_kwargs):
                    text = fixture["captures"][Path(path).name]["ocrPsm11"]
                    if missing and Path(path).name == "restored-accounts-light.png":
                        text = text.replace(missing.casefold(), "")
                    return text
                with patch.object(settings, "run", side_effect=ocr):
                    if missing:
                        with self.assertRaises(settings.MissingVisibleText):
                            activity.qualify(driver, backend, config, output, settings.verify_text)
                    else:
                        activity.qualify(driver, backend, config, output, settings.verify_text)

    def test_failed_counter_or_capture_keeps_the_primary_failure_and_original_config(self):
        for capture_failure in (False, True):
            with self.subTest(capture=capture_failure), TemporaryDirectory() as directory:
                output = Path(directory)
                config = output / "config.json"
                original = b'{"ui":{"theme":"dark"}}'
                config.write_bytes(original)
                backend = Mock()
                backend.query.side_effect = [{}, {"tabsOpened": 2}]
                driver = Mock()
                driver.drive.return_value = output / "capture"
                verify = Mock(side_effect=RuntimeError("missing actual settings content") if capture_failure else None)
                with self.assertRaisesRegex(RuntimeError, "missing actual settings content" if capture_failure else "differs"):
                    activity.qualify(driver, backend, config, output, verify)
                self.assertEqual(config.read_bytes(), original)
                self.assertFalse((output / "category-activity.json").exists())

    def test_cleanup_failure_does_not_hide_the_capture_failure(self):
        with TemporaryDirectory() as directory:
            output = Path(directory)
            config = output / "config.json"
            config.write_text('{"ui":{"theme":"dark"}}')
            backend = Mock()
            backend.query.return_value = {}
            driver = Mock()
            driver.drive.return_value = output / "capture"
            failure = RuntimeError("actual capture failed")
            with patch.object(Path, "write_bytes", side_effect=OSError("synthetic restore failure")):
                with self.assertRaisesRegex(RuntimeError, "actual capture failed") as caught:
                    activity.qualify(driver, backend, config, output, Mock(side_effect=failure))
            self.assertIs(caught.exception, failure)
            self.assertIn("restore failed", caught.exception.__notes__[0])


if __name__ == "__main__":
    unittest.main()

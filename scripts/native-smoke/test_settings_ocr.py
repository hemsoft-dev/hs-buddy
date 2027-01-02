import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("settings_ocr", Path(__file__).with_name("settings-ocr.py"))
ocr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ocr)


def word(text, left, top, line):
    return dict(text=text, left=left, top=top, width=30, height=12, line=line)


class SessionInputRow(unittest.TestCase):
    def test_windows_ocr_never_creates_an_interactive_console(self):
        image = Path("owned screenshot.png")
        with patch.object(ocr.subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True), \
                patch.object(ocr.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "[]", "")) as run:
            self.assertEqual(ocr.recognize_windows(image), [])
        args = run.call_args.args[0]
        self.assertEqual(args[:4], ["powershell.exe", "-NoProfile", "-NonInteractive", "-File"])
        self.assertEqual(args[-2:], ["-Path", str(image)])
        self.assertEqual(run.call_args.kwargs["creationflags"], 0x08000000)
        self.assertEqual(run.call_args.kwargs["timeout"], 30)

    def test_actual_failed_intel_layout_measures_the_editor_row_below_the_old_click(self):
        evidence = json.loads(Path(__file__).with_name('fixtures').joinpath('session-input-row-ocr.json').read_text(encoding='utf-8'))
        label = ocr.locate_label(evidence['words'], 'VS Code User directory', field=True)
        control = ocr.aligned_control(evidence['words'], label, 'Scan folder')
        self.assertEqual(label, dict(left=65, top=177, width=135, height=13))
        self.assertEqual(control, dict(left=1103, top=214, width=70, height=11))
        self.assertEqual(label['top'] + label['height'] + 20, 210)
        self.assertEqual(control['top'] + control['height'] / 2, 219.5)

    def test_complete_adjacent_button_locates_the_editor_row_at_both_capture_scales(self):
        for scale in (1, 2):
            with self.subTest(scale=scale):
                label = dict(left=65*scale, top=177*scale, width=135*scale, height=13*scale)
                words = [dict(text='Scan', left=1103*scale, top=215*scale, width=29*scale, height=10*scale, line='scan'),
                    dict(text='folder', left=1138*scale, top=215*scale, width=35*scale, height=10*scale, line='scan')]
                self.assertEqual(ocr.aligned_control(words, label, 'Scan folder'),
                    dict(left=1103*scale, top=215*scale, width=70*scale, height=10*scale))

    def test_competing_buttons_in_the_same_row_are_rejected(self):
        label = dict(left=65, top=177, width=135, height=13)
        words = [dict(text='Scan folder', left=x, top=215, width=70, height=10, line=str(x)) for x in (600, 1103)]
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.aligned_control(words, label, 'Scan folder')

    def test_button_on_another_row_or_partial_label_is_rejected(self):
        label = dict(left=65, top=177, width=135, height=13)
        for text, top in (('Scan folder', 300), ('Scan folder', 160), ('Scan', 215)):
            with self.subTest(text=text, top=top), self.assertRaises(RuntimeError):
                ocr.aligned_control([dict(text=text, left=1103, top=top, width=70, height=10, line='scan')], label, 'Scan folder')


class LabelGuards(unittest.TestCase):
    def test_a_status_bar_clock_time_is_not_a_label_without_a_colon(self):
        # macOS run 46241117845 at 11:07: sparse OCR read the clock as
        # "11:0", which normalizes like the zoom label "110%".
        words = json.loads(Path(__file__).with_name("fixtures").joinpath("browser-macos-clock-zoom.json").read_text())
        clock = next(word for word in words if word["text"] == "11:0")
        self.assertEqual(ocr.normalize(clock["text"]), ocr.normalize("110%"))
        zoom = ocr.locate_label(words, "110%")
        self.assertEqual((zoom["left"], zoom["top"]), (1107, 81))
        # Each clock reading from 10:00 to 10:09 would match "100%" as well.
        self.assertEqual(ocr.find_label([dict(clock, text="10:0"), dict(clock, text="100%", top=81)], "100%")["top"], 81)
        with self.assertRaisesRegex(RuntimeError, "observed 0"):
            ocr.find_label([clock], "110%")
        # The clock word keeps its place: words on either side of it are not
        # joined into a label (review round 2), and a group holding it is
        # not exact for a shorter label.
        visit, one = dict(clock, text="Visit", left=100), dict(clock, text="1", left=140)
        with self.assertRaisesRegex(RuntimeError, "observed 0"):
            ocr.find_label([visit, dict(clock, text="1:0", left=120), one], "Visit 1")
        self.assertEqual(ocr.find_label([visit, one], "Visit 1")["left"], 100)
        logged = dict(clock, text="Logged", left=100, line="tempo")
        prose = dict(logged, text="Logged", left=400, line="other")
        with self.assertRaisesRegex(RuntimeError, "unambiguously"):
            ocr.find_label([logged, dict(logged, text="1:51:01", left=150), prose, dict(prose, text="today", left=450)], "Logged")
        # A label that has a colon still matches a token that has one.
        self.assertEqual(ocr.find_label([dict(clock, text="11:07")], "11:07")["left"], clock["left"])

    def test_real_intel_copilot_target_uses_measured_chrome_and_native_geometry(self):
        fixture = json.loads(Path(__file__).with_name('fixtures').joinpath('copilot-intel-content-scope.json').read_text())
        native, chrome = fixture['visionWords'], fixture['chromeWords']
        with self.assertRaisesRegex(RuntimeError, 'menu row'):
            ocr.find_label(native, fixture['target'], content=True)
        expected = ocr.find_label(native, fixture['target'])
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / 'capture.png'
            image.write_bytes(b'owned capture')
            with patch.object(ocr, 'recognize_macos', return_value=native), patch.object(ocr, 'recognize', return_value=chrome):
                self.assertEqual(ocr.locate_image(image, fixture['target'], native_macos=True, content=True), expected)
            self.assertEqual(json.loads(image.with_suffix('.chrome-ocr.json').read_text()), chrome)
        # Neither an absent header nor competing view controls may pass.
        with self.assertRaises(RuntimeError):
            ocr.content_words(native, [])
        duplicate = native + [dict(expected, text=fixture['target'], line='duplicate', top=300)]
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.locate_label(ocr.content_words(duplicate, chrome), fixture['target'])
        for target in ('File', 'Dashboard'):
            with self.assertRaises(RuntimeError):
                ocr.locate_label(ocr.content_words(native, chrome), target)

    def test_failed_native_match_retains_the_exact_word_layout(self):
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / 'capture.png'
            image.write_bytes(b'owned capture')
            words = [word('Scan', 1102, 214, 'row')]
            with patch.object(ocr, 'recognize_macos', return_value=words), self.assertRaises(RuntimeError):
                ocr.locate_image(image, 'Scan folder', native_macos=True, content=False)
            self.assertEqual(json.loads(image.with_suffix('.ocr-darwin.json').read_text()), words)

    def test_mac_measurements_use_one_native_engine_without_cross_engine_fallback(self):
        words = [word("History", 120, 155, "history")]
        with tempfile.TemporaryDirectory() as directory, patch.object(ocr, "recognize_macos", return_value=words) as native, patch.object(ocr, "recognize", side_effect=AssertionError("cross-engine comparison")):
            image = Path(directory) / "capture.png"
            self.assertEqual(ocr.locate_image(image, "History", native_macos=True), ocr.find_label(words, "History"))
            native.assert_called_once_with(image)
        with patch.object(ocr, "recognize_macos", return_value=[]), self.assertRaises(RuntimeError):
            ocr.locate_image(Path("missing.png"), "History", native_macos=True)

    def test_workspace_rename_is_bounded_by_the_two_visible_field_labels(self):
        evidence = json.loads(Path(__file__).with_name('fixtures').joinpath('terminal-workspace-rename-words.json').read_text())
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.find_label(evidence['block'], 'Rename', content=True)
        # Sparse OCR sees both row anchors but misreads the File menu. The
        # explicit field scope needs neither a menu nor a mixed-engine result.
        with self.assertRaisesRegex(RuntimeError, 'menu row'):
            ocr.find_label(evidence['sparse'], 'Rename', content=True)
        self.assertEqual(ocr.find_label(evidence['sparse'], 'Rename', between=('Workspace name', 'Selected shell name')),
            dict(left=830, top=172, width=49, height=10))
        with self.assertRaises(RuntimeError):
            ocr.find_label(evidence['block'], 'Rename', between=('Workspace name', 'Selected shell name'))

    def test_bounded_row_never_falls_back_to_a_neighbor_or_hides_a_duplicate(self):
        words = [word('Workspace name', 60, 140, 'start'), word('Rename', 830, 172, 'workspace'),
            word('Selected shell name', 60, 208, 'end'), word('Rename', 932, 233, 'shell')]
        for missing in ('Workspace name', 'Selected shell name', 'Rename'):
            kept = [w for w in words if not (w['text'] == missing and (missing != 'Rename' or w['top'] == 172))]
            with self.subTest(missing=missing), self.assertRaises(RuntimeError):
                ocr.find_label(kept, 'Rename', between=('Workspace name', 'Selected shell name'))
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.find_label(words + [word('Rename', 500, 172, 'duplicate')], 'Rename',
                between=('Workspace name', 'Selected shell name'))
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.find_label(words + [word('Workspace name', 400, 140, 'duplicate-anchor')], 'Rename',
                between=('Workspace name', 'Selected shell name'))
        with self.assertRaisesRegex(RuntimeError, 'out of order'):
            ocr.find_label(words, 'Rename', between=('Selected shell name', 'Workspace name'))

    def test_a_row_below_one_anchor_skips_the_same_word_in_a_header_button(self):
        # Vision on Intel (run 45562287849): neither the header's New schedule
        # nor the job row's Schedule button is a group of its own.
        def box(text, left, width, top, line):
            return dict(text=text, left=left, top=top, width=width, height=15, line=line)
        words = [box('New', 634, 35, 93, 'header'), box('schedule', 670, 57, 93, 'header'),
            box('Native created job', 352, 117, 269, 'title'),
            box('Duplicate', 495, 82, 334, 'row'), box('Schedule', 581, 86, 334, 'row'), box('Delete', 671, 49, 334, 'row')]
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.find_label(words, 'Schedule')
        self.assertEqual(ocr.find_label(words, 'Schedule', between=('Native created job',))['left'], 581)
        with self.assertRaises(RuntimeError):
            ocr.find_label([w for w in words if w['line'] != 'title'], 'Schedule', between=('Native created job',))
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.find_label(words + [box('Duplicate', 495, 82, 400, 'second-row'), box('Schedule', 581, 86, 400, 'second-row')],
                'Schedule', between=('Native created job',))
        with self.assertRaisesRegex(RuntimeError, 'one or two'):
            ocr.find_label(words, 'Schedule', between=())

    def test_border_punctuation_does_not_create_two_matches_for_one_interrupt_button(self):
        words = [dict(text="Interrupt", left=499, top=151, width=61, height=30, line="16/1/1"),
            dict(text="(", left=584, top=155, width=4, height=30, line="16/1/1"),
            dict(text="Close", left=595, top=163, width=37, height=11, line="16/1/1"),
            dict(text="shell", left=637, top=163, width=31, height=11, line="16/1/1")]
        self.assertEqual(ocr.find_label(words, "Interrupt"), dict(left=499, top=151, width=61, height=30))

    def test_punctuation_filter_never_combines_competing_controls(self):
        words = [word("Interrupt", 140, 188, "one"), word("(", 172, 188, "one"),
            word("Interrupt", 400, 188, "two"), word(")", 432, 188, "two")]
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.find_label(words, "Interrupt")

    def test_macos_ocr_runs_the_declared_compiled_helper_without_swift_interpretation(self):
        with tempfile.TemporaryDirectory() as folder:
            helper, image = Path(folder) / "buddy-ocr-words", Path(folder) / "owned.png"
            helper.write_bytes(b"synthetic prepared helper")
            with patch.dict(os.environ, {"BUDDY_SETTINGS_OCR_HELPER": str(helper)}), \
                    patch.object(ocr.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "[]", "")) as run:
                self.assertEqual(ocr.recognize_macos(image), [])
            self.assertEqual(run.call_args.args[0], [str(helper), str(image)])
            self.assertEqual(run.call_args.kwargs["timeout"], 30)

    def test_macos_helper_failure_retains_the_frame_and_reports_a_retryable_error(self):
        with tempfile.TemporaryDirectory() as folder:
            helper, image = Path(folder) / "buddy-ocr-words", Path(folder) / "owned.png"
            helper.write_bytes(b"synthetic prepared helper")
            image.write_bytes(b"original owned capture")
            failure = subprocess.CalledProcessError(1, [str(helper), str(image)],
                stderr="Native image OCR failed: stage=recognition domain=Vision code=9")
            with patch.dict(os.environ, {"BUDDY_SETTINGS_OCR_HELPER": str(helper)}), \
                    patch.object(ocr.subprocess, "run", side_effect=failure):
                with self.assertRaisesRegex(RuntimeError, "stage=recognition"):
                    ocr.recognize_macos(image)
            self.assertEqual(image.with_suffix(".ocr-error.png").read_bytes(), image.read_bytes())
            evidence = json.loads(image.with_suffix(".ocr-error.json").read_text())
            self.assertEqual(evidence["exitCode"], 1)
            self.assertIn("domain=Vision code=9", evidence["stderr"])

    def test_a_slow_macos_helper_gets_one_longer_attempt_with_a_receipt(self):
        with tempfile.TemporaryDirectory() as folder:
            helper, image = Path(folder) / "buddy-ocr-words", Path(folder) / "owned.png"
            helper.write_bytes(b"synthetic prepared helper")
            slow = subprocess.TimeoutExpired([str(helper), str(image)], 30)
            answered = subprocess.CompletedProcess([], 0, "[]", "")
            with patch.dict(os.environ, {"BUDDY_SETTINGS_OCR_HELPER": str(helper)}), \
                    patch.object(ocr.subprocess, "run", side_effect=[slow, answered]) as run:
                self.assertEqual(ocr.recognize_macos(image), [])
            self.assertEqual([call.kwargs["timeout"] for call in run.call_args_list], [30, 90])
            self.assertEqual(json.loads(image.with_suffix(".ocr-timeout.json").read_text()),
                [dict(attempt=1, timeoutSeconds=30)])

    def test_a_helper_that_never_answers_still_fails_after_the_longer_attempt(self):
        with tempfile.TemporaryDirectory() as folder:
            helper, image = Path(folder) / "buddy-ocr-words", Path(folder) / "owned.png"
            helper.write_bytes(b"synthetic prepared helper")
            slow = subprocess.TimeoutExpired([str(helper), str(image)], 30)
            with patch.dict(os.environ, {"BUDDY_SETTINGS_OCR_HELPER": str(helper)}), \
                    patch.object(ocr.subprocess, "run", side_effect=[slow, slow]):
                with self.assertRaisesRegex(RuntimeError, "exceeded 90 s on attempt 2"):
                    ocr.recognize_macos(image)
            self.assertEqual(len(json.loads(image.with_suffix(".ocr-timeout.json").read_text())), 2)

    def test_missing_prepared_macos_helper_fails_before_spawning_a_process(self):
        with tempfile.TemporaryDirectory() as folder:
            with patch.dict(os.environ, {"BUDDY_SETTINGS_OCR_HELPER": str(Path(folder) / "missing")}), \
                    patch.object(ocr.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "[]", "")) as run:
                with self.assertRaisesRegex(RuntimeError, "compiled"):
                    ocr.recognize_macos(Path(folder) / "owned.png")
            run.assert_not_called()

    def test_macos_native_ocr_uses_the_untouched_capture_and_same_label_rules(self):
        native = [dict(text="Run and save", left=197, top=760, width=86, height=13, line="save")]
        with tempfile.TemporaryDirectory() as folder:
            image = Path(folder) / "owned.png"
            image.write_bytes(b"untouched original capture")
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr.sys, "platform", "darwin"), \
                    patch.object(ocr, "recognize", return_value=[]), \
                    patch.object(ocr, "recognize_macos", return_value=native) as recognize_native, \
                    patch.object(ocr.subprocess, "run"):
                self.assertEqual(ocr.locate_image(image, "Run and save"),
                    dict(left=197, top=760, width=86, height=13))
            recognize_native.assert_called_once_with(image)
            self.assertEqual(image.read_bytes(), b"untouched original capture")

    def test_macos_native_fallback_cannot_select_between_competing_controls(self):
        duplicate = [word("Refresh", 140, 188, "one"), word("Refresh", 400, 188, "two")]
        with tempfile.TemporaryDirectory() as folder:
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr.sys, "platform", "darwin"), \
                    patch.object(ocr, "recognize", return_value=[]), \
                    patch.object(ocr, "recognize_macos", return_value=duplicate) as recognize_native, \
                    patch.object(ocr.subprocess, "run"):
                with self.assertRaisesRegex(RuntimeError, "unambiguously"):
                    ocr.locate_image(Path(folder) / "owned.png", "Refresh")
            recognize_native.assert_called_once()

    def test_windows_native_ocr_recovers_a_legible_button_missed_by_tesseract(self):
        missed = [word("response", 359, 724, "cancel")]
        native = [dict(text="Run and save", left=201, top=721, width=81, height=10, line="save")]
        with tempfile.TemporaryDirectory() as folder:
            image = Path(folder) / "owned.png"
            image.write_bytes(b"untouched original capture")
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr.sys, "platform", "win32"), \
                    patch.object(ocr, "recognize", return_value=missed), \
                    patch.object(ocr, "recognize_windows", return_value=native, create=True) as recognize_native, \
                    patch.object(ocr.subprocess, "run"):
                self.assertEqual(ocr.locate_image(image, "Run and save"),
                    dict(left=201, top=721, width=81, height=10))
            recognize_native.assert_called_once_with(image)
            self.assertEqual(image.read_bytes(), b"untouched original capture")

    def test_an_ambiguous_engine_result_cannot_be_replaced_by_a_later_unique_result(self):
        duplicate = [word("Refresh", 140, 188, "one"), word("Refresh", 400, 188, "two")]
        with tempfile.TemporaryDirectory() as folder:
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr.sys, "platform", "win32"), \
                    patch.object(ocr, "recognize", return_value=duplicate) as recognize, \
                    patch.object(ocr, "recognize_windows", return_value=duplicate[:1], create=True) as recognize_native, \
                    patch.object(ocr.subprocess, "run"):
                with self.assertRaisesRegex(RuntimeError, "unambiguously"):
                    ocr.locate_image(Path(folder) / "owned.png", "Refresh")
            self.assertEqual(recognize.call_count, 1)
            recognize_native.assert_not_called()

    def test_windows_native_fallback_keeps_competing_controls_ambiguous(self):
        duplicate = [word("Refresh", 140, 188, "one"), word("Refresh", 400, 188, "two")]
        with tempfile.TemporaryDirectory() as folder:
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr.sys, "platform", "win32"), \
                    patch.object(ocr, "recognize", return_value=[]), \
                    patch.object(ocr, "recognize_windows", return_value=duplicate, create=True) as recognize_native, \
                    patch.object(ocr.subprocess, "run"):
                with self.assertRaisesRegex(RuntimeError, "unambiguously"):
                    ocr.locate_image(Path(folder) / "owned.png", "Refresh")
            recognize_native.assert_called_once()

    def test_non_windows_hosts_never_invoke_the_windows_fallback(self):
        with tempfile.TemporaryDirectory() as folder:
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr.sys, "platform", "linux"), \
                    patch.object(ocr, "recognize", return_value=[]), \
                    patch.object(ocr, "recognize_windows", create=True) as recognize_native, \
                    patch.object(ocr.subprocess, "run"):
                with self.assertRaisesRegex(RuntimeError, "unambiguously"):
                    ocr.locate_image(Path(folder) / "owned.png", "Refresh")
            recognize_native.assert_not_called()

    def test_tesseract_literal_quotes_do_not_consume_following_tsv_rows(self):
        output = ("level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n"
            "5\t1\t1\t1\t1\t1\t10\t10\t8\t10\t90\t\"y\n"
            "5\t1\t2\t1\t1\t1\t100\t50\t30\t12\t90\tSave\n"
            "5\t1\t2\t1\t1\t2\t136\t50\t60\t12\t90\tdirectory\n")
        with patch.object(ocr.shutil, "which", return_value="tesseract"), patch.object(ocr.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, stdout=output)):
            words = ocr.recognize(Path("owned-capture.png"))
        self.assertEqual([item["text"] for item in words], ['"y', "Save", "directory"])
        self.assertEqual(ocr.locate_label(words, "Save directory")["left"], 100)

    def test_scaled_label_analysis_returns_original_window_coordinates_and_keeps_ambiguity_guards(self):
        scaled = [dict(text="Save", left=300, top=600, width=90, height=36, line="1"),
            dict(text="directory", left=408, top=600, width=180, height=36, line="1")]
        with tempfile.TemporaryDirectory() as folder:
            image = Path(folder) / "owned.png"
            image.write_bytes(b"untouched original capture")
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr, "recognize", side_effect=[[], [], [], scaled]) as recognize, \
                    patch.object(ocr.subprocess, "run") as scale:
                self.assertEqual(ocr.locate_image(image, "Save directory"), dict(left=100, top=200, width=96, height=12))
            self.assertEqual(image.read_bytes(), b"untouched original capture")
            self.assertIn("scale=iw*3:ih*3:flags=neighbor", scale.call_args.args[0])
            self.assertEqual(recognize.call_args.args[1], 11)
            duplicate = scaled + [dict(text="Save", left=900, top=600, width=90, height=36, line="2"),
                dict(text="directory", left=1008, top=600, width=180, height=36, line="2")]
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr, "recognize", side_effect=[[], [], [], duplicate]), \
                    patch.object(ocr.subprocess, "run"):
                with self.assertRaisesRegex(RuntimeError, "unambiguously"):
                    ocr.locate_image(image, "Save directory")

    def test_light_text_on_a_colored_button_is_read_from_an_inverted_copy(self):
        inverted = [dict(text="Add", left=3438, top=282, width=78, height=33, line="1")]
        with tempfile.TemporaryDirectory() as folder:
            image = Path(folder) / "owned.png"
            image.write_bytes(b"untouched original capture")
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr, "recognize", side_effect=[[], [], [], [], inverted]), \
                    patch.object(ocr.subprocess, "run") as convert:
                self.assertEqual(ocr.locate_image(image, "Add"), dict(left=1146, top=94, width=26, height=11))
            self.assertEqual(image.read_bytes(), b"untouched original capture")
            filters = [call.args[0][call.args[0].index("-vf") + 1] for call in convert.call_args_list]
            self.assertEqual(filters, ["scale=iw*3:ih*3:flags=neighbor",
                "scale=iw*3:ih*3:flags=neighbor,format=gray,negate"])

    def test_a_button_sparse_segmentation_skips_is_read_from_a_uniform_block(self):
        block = [dict(text="+", left=3375, top=381, width=30, height=30, line="1/1/2"),
            dict(text="Add", left=3438, top=381, width=78, height=33, line="1/1/2")]
        with tempfile.TemporaryDirectory() as folder:
            image = Path(folder) / "owned.png"
            image.write_bytes(b"untouched original capture")
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr, "recognize", side_effect=[[], [], [], [], [], block]) as recognize, \
                    patch.object(ocr.subprocess, "run") as convert:
                self.assertEqual(ocr.locate_image(image, "Add"), dict(left=1146, top=127, width=26, height=11))
            self.assertEqual(image.read_bytes(), b"untouched original capture")
            self.assertEqual([call.args[1] for call in recognize.call_args_list], [11, 3, 6, 11, 11, 6])
            self.assertEqual(recognize.call_args.args[0], image.with_suffix(".ocr-analysis-3x.png"))
            # Each copy is converted once; the block pass rereads the same files.
            self.assertEqual(convert.call_count, 2)

    def test_white_on_blue_button_is_read_from_negated_red_plane_copy(self):
        red_block = [dict(text="+", left=2421, top=282, width=30, height=30, line="1/1/2"),
            dict(text="Add", left=2487, top=282, width=72, height=30, line="1/1/2")]
        with tempfile.TemporaryDirectory() as folder:
            image = Path(folder) / "owned.png"
            image.write_bytes(b"untouched original capture")
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr, "recognize", side_effect=[[], [], [], [], [], [], [], red_block]) as recognize, \
                    patch.object(ocr.subprocess, "run") as convert:
                self.assertEqual(ocr.locate_image(image, "Add"), dict(left=829, top=94, width=24, height=10))
            self.assertEqual(image.read_bytes(), b"untouched original capture")
            self.assertEqual(recognize.call_args.args, (image.with_suffix(".ocr-analysis-3x-red-inverted.png"), 6))
            self.assertIn("extractplanes=r,negate,format=gray", " ".join(convert.call_args.args[0]))

    def test_macos_settings_heading_tolerates_single_glyph_folder_icon_prefix(self):
        words = [
            dict(text="D", left=70, top=75, width=17, height=16, line="4"),
            dict(text="Settings", left=88, top=74, width=54, height=17, line="4"),
            dict(text="Accounts", left=97, top=106, width=71, height=15, line="5"),
            dict(text="Appearance", left=96, top=137, width=93, height=18, line="6"),
            dict(text="Accounts", left=362, top=100, width=100, height=25, line="7"),
            dict(text="Reload", left=1000, top=100, width=50, height=14, line="8"),
            dict(text="synced", left=1055, top=100, width=50, height=14, line="8"),
            dict(text="settings", left=1110, top=100, width=60, height=14, line="8"),
        ]
        heading = ocr.find_settings_heading(words)
        self.assertEqual((heading["left"], heading["top"]), (88, 74))
        target = ocr.locate_label(words, "Accounts", navigation=True)
        self.assertEqual((target["left"], target["top"]), (97, 106))

    def test_blue_plane_pass_recovers_save_beside_focused_input(self):
        blue_words = [
            word("SETTINGS", 60, 44, "1"),
            word("Settings", 91, 78, "2"),
            word("Accent", 421, 455, "3"),
            word("Font", 830, 455, "4"),
            word("Save", 707, 480, "5"),
            word("Save", 1115, 480, "6"),
        ]
        with tempfile.TemporaryDirectory() as folder:
            image = Path(folder) / "owned.png"
            image.write_bytes(b"untouched original capture")
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr, "recognize", side_effect=[[], [], [], [], [], [], [], [], [], blue_words]) as recognize, \
                    patch.object(ocr.subprocess, "run") as convert:
                result = ocr.locate_image(image, "Accent", field=True, save_row=True, column_sibling="Font")
            self.assertEqual(result["save"]["left"], 707)
            self.assertEqual(recognize.call_args.args, (image.with_suffix(".ocr-analysis-blue.png"), 11))
            self.assertIn("extractplanes=b,format=gray", " ".join(convert.call_args.args[0]))

    def test_windows_native_ocr_falls_back_to_negated_red_plane_copy(self):
        red_native = [dict(text="+", left=2418, top=282, width=30, height=30, line="1"),
            dict(text="Add", left=2484, top=282, width=75, height=30, line="1")]
        with tempfile.TemporaryDirectory() as folder:
            image = Path(folder) / "owned.png"
            image.write_bytes(b"untouched original capture")
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr.sys, "platform", "win32"), \
                    patch.object(ocr, "recognize", return_value=[]), \
                    patch.object(ocr, "recognize_windows", side_effect=[[], red_native], create=True) as native, \
                    patch.object(ocr.subprocess, "run"):
                self.assertEqual(ocr.locate_image(image, "Add"), dict(left=828, top=94, width=25, height=10))
            self.assertEqual([call.args[0] for call in native.call_args_list],
                [image, image.with_suffix(".ocr-analysis-3x-red-inverted.png")])

    def test_windows_native_ocr_caps_upscale_within_winrt_2600px_limit(self):
        # A 1044x788 capture scaled 3x would be 3132px wide (> WinRT's 2600px limit);
        # WinRT retries must cap at 2x (2088x1576) and scale bounds back by 2.
        png_1044x788 = b"\x89PNG\r\n\x1a\n" + b"\x00" * 8 + (1044).to_bytes(4, "big") + (788).to_bytes(4, "big")
        red_native_2x = [dict(text="+", left=1612, top=188, width=20, height=20, line="1"),
            dict(text="Add", left=1656, top=188, width=50, height=20, line="1")]
        with tempfile.TemporaryDirectory() as folder:
            image = Path(folder) / "owned.png"
            image.write_bytes(png_1044x788)
            self.assertEqual(ocr.winrt_scale(image, 3), 2)
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr.sys, "platform", "win32"), \
                    patch.object(ocr, "recognize", return_value=[]), \
                    patch.object(ocr, "recognize_windows", side_effect=[[], red_native_2x], create=True) as native, \
                    patch.object(ocr.subprocess, "run") as convert:
                self.assertEqual(ocr.locate_image(image, "Add"), dict(left=828, top=94, width=25, height=10))
            self.assertEqual([call.args[0] for call in native.call_args_list],
                [image, image.with_suffix(".ocr-analysis-2x-red-inverted.png")])
            self.assertIn("scale=iw*2:ih*2:flags=neighbor,format=gbrp,extractplanes=r,format=gray,negate",
                " ".join(convert.call_args.args[0]))
            # When WinRT succeeds on the untouched 1x capture, the 2x red-plane
            # fallback must not be generated upfront.
            orig_native = [dict(text="Add", left=828, top=94, width=25, height=10, line="1")]
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr.sys, "platform", "win32"), \
                    patch.object(ocr, "recognize", return_value=[]), \
                    patch.object(ocr, "recognize_windows", side_effect=[orig_native], create=True) as native_orig, \
                    patch.object(ocr.subprocess, "run") as convert_orig:
                self.assertEqual(ocr.locate_image(image, "Add"), dict(left=828, top=94, width=25, height=10))
            self.assertEqual([call.args[0] for call in native_orig.call_args_list], [image])
            self.assertFalse(any("2x-red-inverted" in " ".join(c.args[0]) for c in convert_orig.call_args_list))
            # Competing Save buttons on the untouched native capture must fail
            # immediately as AmbiguousLabel without retrying the red-plane pass.
            ambiguous_save = [
                dict(text="Accent", left=72, top=333, width=48, height=10, line="1"),
                dict(text="Save", left=600, top=367, width=30, height=10, line="2"),
                dict(text="Save", left=1134, top=367, width=30, height=10, line="2"),
            ]
            with patch.object(ocr.shutil, "which", return_value="tesseract"), \
                    patch.object(ocr.sys, "platform", "win32"), \
                    patch.object(ocr, "recognize", return_value=[]), \
                    patch.object(ocr, "recognize_windows", side_effect=[ambiguous_save], create=True) as native_amb, \
                    patch.object(ocr.subprocess, "run"):
                with self.assertRaises(ocr.AmbiguousLabel):
                    ocr.locate_image(image, "Accent", field=True, save_row=True)
            self.assertEqual([call.args[0] for call in native_amb.call_args_list], [image])

    def test_button_label_wins_over_the_same_word_in_status_prose(self):
        words = [word("Refresh", 142, 188, "button"),
            word("Comment", 64, 282, "status"), word("posted.", 99, 282, "status"),
            word("Refresh", 134, 282, "status"), word("to", 169, 282, "status"),
            word("load", 204, 282, "status")]
        self.assertEqual(ocr.find_label(words, "Refresh")["top"], 188)

    def test_two_complete_button_labels_are_still_ambiguous(self):
        with self.assertRaises(RuntimeError):
            ocr.find_label([word("Refresh", 140, 188, "one"),
                word("Refresh", 400, 188, "two")], "Refresh")

    def test_tab_selection_requires_toolbar_context_and_an_unambiguous_row(self):
        with self.assertRaises(RuntimeError):
            ocr.find_label([word("Reviews", 200, 245, "2")], "Reviews", tab=True)
        words = [word("Filter", 200, 170, "1"), word("loaded", 235, 170, "1"),
            word("items", 270, 170, "1"), word("Reviews", 200, 245, "2"),
            word("Reviews", 400, 245, "2")]
        with self.assertRaises(RuntimeError):
            ocr.find_label(words, "Reviews", tab=True)

    def test_draft_region_excludes_focus_border_using_actual_glyph_bounds(self):
        self.assertEqual(ocr.input_region(dict(left=73, save=dict(left=1133, top=281, height=11)), (1200, 820)),
            dict(left=78, top=275, width=1028, height=23))
        self.assertEqual(ocr.input_region(dict(left=146, save=dict(left=2266, top=562, height=22)), (2400, 1640)),
            dict(left=155, top=551, width=2058, height=44))

    def test_draft_region_rejects_invalid_height_or_out_of_capture_coordinates(self):
        for height in (0, -1, float("nan")):
            with self.assertRaisesRegex(RuntimeError, "positive measured"):
                ocr.input_region(dict(left=73, save=dict(left=1133, top=281, height=height)), (1200, 820))
        with self.assertRaisesRegex(RuntimeError, "invalid capture bounds"):
            ocr.input_region(dict(left=73, save=dict(left=1133, top=281, height=11)), (900, 650))

    def test_color_analysis_region_preserves_the_measured_row_at_both_scales(self):
        label = dict(left=72, save=dict(left=1134, top=367, height=10))
        self.assertEqual(ocr.color_region(label, 1, (1200, 820)),
            dict(left=72, top=360, width=1042, height=24))
        scaled = dict(left=144, save=dict(left=2268, top=734, height=20))
        self.assertEqual(ocr.color_region(scaled, 2, (2400, 1640)),
            dict(left=144, top=720, width=2084, height=48))

    def test_color_region_cannot_escape_the_owned_capture(self):
        with self.assertRaisesRegex(RuntimeError, "invalid capture bounds"):
            ocr.color_region(dict(left=72, save=dict(left=1134, top=367, height=10)), 1, (900, 650))
        with self.assertRaisesRegex(RuntimeError, "positive measured"):
            ocr.color_region({}, float("nan"), (1200, 820))

    def test_mac_editor_row_uses_the_actual_save_baseline_not_label_padding(self):
        # Exact native Tesseract bounds from the failed Mac Accent capture.
        label = dict(left=72, top=333, width=72, height=10)
        save = dict(text="Save", left=1134, top=367, width=30, height=10, line="20/1/1")
        words = [save, word("Save", 1134, 444, "next-field")]
        actual = ocr.aligned_save(words, label)
        self.assertEqual(actual["top"] + actual["height"] / 2, 372)
        self.assertEqual(label["top"] + label["height"] + 20, 363)
        # Transient OCR block/line indices and "Save"/"save" casing jitter must
        # not leak into macOS target stability checks.
        self.assertEqual(set(actual), {"left", "top", "width", "height"})
        reindexed = ocr.aligned_save([dict(save, text="save", line="21/1/1")], label)
        self.assertEqual(actual, reindexed)

    def test_a_missing_row_cannot_fall_back_to_the_next_fields_save(self):
        with self.assertRaisesRegex(RuntimeError, "not visible"):
            ocr.aligned_save([word("Save", 1134, 444, "next-field")],
                dict(left=72, top=333, width=72, height=10))

    def test_two_save_buttons_on_the_nearest_row_are_rejected(self):
        with self.assertRaisesRegex(RuntimeError, "ambiguous"):
            ocr.aligned_save([word("Save", 600, 367, "a"), word("Save", 1134, 367, "b")],
                dict(left=72, top=333, width=72, height=10))

    def test_two_column_appearance_card_uses_its_own_column_save_button(self):
        label = dict(left=260, top=333, width=48, height=12)
        words = [
            word("Accent", 260, 333, "row"),
            word("Font", 620, 333, "row"),
            word("Save", 520, 365, "row-save"),
            word("Save", 880, 365, "row-save"),
        ]
        save = ocr.aligned_save(words, label, column_sibling="Font")
        self.assertEqual(save["left"], 520)
        # Competing Save buttons within the same column are still rejected.
        with self.assertRaisesRegex(RuntimeError, "ambiguous"):
            ocr.aligned_save(words + [word("Save", 460, 365, "dup")], label, column_sibling="Font")
        # An OCR miss of the right sibling and left Save must not click the right Save.
        with self.assertRaisesRegex(RuntimeError, "Column sibling"):
            ocr.aligned_save([word("Save", 880, 365, "row-save")], label, column_sibling="Font")
        # A wrapped single-column layout proves the sibling sits below and allows Save.
        wrapped_words = [
            word("Save", 520, 365, "row-save"),
            word("Font", 260, 440, "wrapped-sibling"),
        ]
        self.assertEqual(ocr.aligned_save(wrapped_words, label, column_sibling="Font")["left"], 520)
        # Competing same-row sibling matches must raise AmbiguousLabel even when
        # a matching label also appears below the field.
        ambiguous_sibling = [
            word("Font", 580, 333, "row-a"),
            word("Font", 720, 333, "row-b"),
            word("Font", 260, 440, "below"),
            word("Save", 880, 365, "row-save"),
        ]
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.aligned_save(ambiguous_sibling, label, column_sibling="Font")

    def test_settings_navigation_accepts_stacked_panel_and_group_headings(self):
        words = [
            word("SETTINGS", 72, 48, "panel-header"),
            word("Settings", 82, 82, "group-header"),
            word("Appearance", 92, 114, "cat-1"),
            word("Accounts", 92, 146, "cat-2"),
            word("Appearance", 320, 120, "body-heading"),
        ]
        target = ocr.find_label(words, "Appearance", navigation=True)
        self.assertEqual((target["left"], target["top"]), (92, 114))
        # Unrelated duplicate Settings headings in separate columns remain ambiguous.
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.find_label(
                [word("Settings", 72, 48, "a"), word("Settings", 420, 48, "b"), word("Appearance", 92, 114, "c")],
                "Appearance",
                navigation=True,
            )

    def test_find_settings_heading_supports_scaled_stacked_pair_and_rejects_duplicates(self):
        # 3x upscaled OCR coordinates (e.g. 3x analysis image on Windows/Linux).
        scaled = [
            dict(text="SETTINGS", left=171, top=124, width=186, height=39, line="panel"),
            dict(text="Settings", left=210, top=224, width=225, height=49, line="group"),
        ]
        self.assertEqual(ocr.find_settings_heading(scaled)["top"], 224)
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.find_settings_heading(scaled + [dict(text="Settings", left=210, top=320, width=225, height=49, line="extra")])
        with self.assertRaises(RuntimeError):
            ocr.find_settings_heading([word("Accounts", 92, 146, "other")])

    def test_vertical_settings_sidebar_never_falls_back_to_content_heading(self):
        # Reproduces Windows run 51010358426: 1x Tesseract missed the active
        # blue-highlighted "Accounts" row in the sidebar while reading the
        # non-clickable "Accounts" content heading at left=331, top=103.
        words = [
            word("SETTINGS", 68, 45, "panel"),
            word("Settings", 98, 78, "group"),
            word("Appearance", 106, 141, "nav-2"),
            word("Copilot", 106, 205, "nav-4"),
            word("Accounts", 331, 103, "content-heading"),
        ]
        with self.assertRaises(RuntimeError):
            ocr.find_label(words, "Accounts", navigation=True)
        # Even when sparse 1x OCR omits lower rows like Copilot (leaving only
        # Appearance above strip_bottom) or omits the SETTINGS panel header,
        # the non-clickable Accounts content heading at x=331 must stay rejected.
        sparse_stacked = [w for w in words if w["text"] != "Copilot"]
        with self.assertRaises(RuntimeError):
            ocr.find_label(sparse_stacked, "Accounts", navigation=True)
        sparse_single_heading = [w for w in sparse_stacked if w["text"] != "SETTINGS"]
        with self.assertRaises(RuntimeError):
            ocr.find_label(sparse_single_heading, "Accounts", navigation=True)

    def test_sidebar_target_retries_at_3x_when_1x_ocr_misses_active_row(self):
        chrome_1x = [
            word("File", 28, 10, "m"), word("Edit", 64, 10, "m"),
            word("View", 101, 10, "m"), word("Help", 146, 10, "m"),
            word("Dashboard", 312, 44, "t"),
            word("Needs", 326, 96, "h"), word("Review", 376, 96, "h"),
            word("Filters", 830, 96, "h"), word("&", 862, 96, "h"), word("navigation", 872, 96, "h"),
        ]
        words_3x = [
            dict(w, left=w["left"] * 3, top=w["top"] * 3, width=w["width"] * 3, height=w["height"] * 3)
            for w in chrome_1x + [word("Needs", 107, 134, "sb"), word("Review", 147, 134, "sb")]
        ]
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "capture.png"
            image.write_bytes(b"\x89PNG\r\n\x1a\n")
            engine_attr = "recognize_windows" if sys.platform == "win32" else "recognize"
            with patch.object(ocr, engine_attr, side_effect=[chrome_1x, words_3x]), \
                    patch.object(ocr.subprocess, "run") as ffmpeg:
                target = ocr.sidebar_target(image, "Needs Review")
        self.assertEqual(ffmpeg.call_count, 1)
        self.assertEqual((target["left"], target["top"]), (107.0, 134.0))

    def test_sidebar_target_caps_windows_winrt_retry_to_2x_for_1044px_capture(self):
        chrome_1x = [
            word("File", 28, 10, "m"), word("Edit", 64, 10, "m"),
            word("View", 101, 10, "m"), word("Help", 146, 10, "m"),
            word("Dashboard", 312, 44, "t"),
            word("Needs", 326, 96, "h"), word("Review", 376, 96, "h"),
            word("Filters", 830, 96, "h"), word("&", 862, 96, "h"), word("navigation", 872, 96, "h"),
        ]
        words_2x = [
            dict(w, left=w["left"] * 2, top=w["top"] * 2, width=w["width"] * 2, height=w["height"] * 2)
            for w in chrome_1x + [word("Needs", 107, 134, "sb"), word("Review", 147, 134, "sb")]
        ]
        png_1044x788 = b"\x89PNG\r\n\x1a\n" + b"\x00" * 8 + (1044).to_bytes(4, "big") + (788).to_bytes(4, "big")
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "capture.png"
            image.write_bytes(png_1044x788)
            with patch.object(ocr.sys, "platform", "win32"), \
                    patch.object(ocr, "recognize_windows", side_effect=[chrome_1x, words_2x]) as winrt, \
                    patch.object(ocr.subprocess, "run") as ffmpeg:
                target = ocr.sidebar_target(image, "Needs Review")
        self.assertEqual(ffmpeg.call_count, 1)
        self.assertIn("scale=iw*2:ih*2:flags=neighbor", " ".join(ffmpeg.call_args.args[0]))
        self.assertEqual(winrt.call_args_list[1].args[0], image.with_suffix(".sidebar-analysis-2x.png"))
        self.assertEqual((target["left"], target["top"]), (107.0, 134.0))

    def test_sidebar_label_locates_automation_runs_despite_recent_runs_button(self):
        words = [
            word("File", 28, 10, "m"), word("Edit", 64, 10, "m"),
            word("View", 101, 10, "m"), word("Help", 146, 10, "m"),
            word("Dashboard", 312, 44, "t"),
            word("Automation", 99, 78, "sb-folder"),
            word("Jobs", 106, 106, "sb-1"),
            word("Schedules", 106, 134, "sb-2"),
            word("Runs", 107, 163, "sb-3"),
            word("Jobs", 321, 94, "heading"),
            word("AUTOMATION", 512, 361, "cmd"),
            word("Recent", 661, 393, "btn"), word("runs", 707, 396, "btn"),
        ]
        self.assertEqual(ocr.sidebar_label(words, "Runs")["left"], 107)
        self.assertEqual(ocr.sidebar_label(words, "Jobs")["left"], 106)
        self.assertEqual(ocr.sidebar_label(words, "Schedules")["left"], 106)
        # Stacked "AUTOMATION" panel title + "Automation" folder heading must
        # also resolve cleanly without raising AmbiguousLabel, including when
        # WinRT reads the tree chevron + folder icon as two single-glyph tokens.
        stacked = words + [word("AUTOMATION", 72, 60, "sb-panel-title")]
        self.assertEqual(ocr.sidebar_label(stacked, "Runs")["left"], 107)
        self.assertEqual(ocr.sidebar_label(stacked, "Jobs")["left"], 106)
        chevron_folder = words + [
            word("v", 66, 81, "sb-folder"),
            word("B", 80, 76, "sb-folder"),
        ]
        self.assertEqual(ocr.sidebar_label(chevron_folder, "Runs")["left"], 107)

    def test_utf8_tesseract_output_is_independent_of_a_windows_code_page(self):
        output = ("level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n"
            "5\t1\t24\t1\t1\t1\t506\t387\t24\t10\t90\t‘Add\n"
            "5\t1\t24\t1\t1\t2\t535\t388\t48\t10\t90\taccount\n").encode("utf-8")
        real_run = subprocess.run
        def emit_tsv(_arguments, **kwargs):
            # Emulate the Windows default only when the caller leaves encoding
            # implicit. The real child emits the exact UTF-8 punctuation that
            # the failed CI capture decoded as mojibake.
            kwargs.setdefault("encoding", "cp1252")
            return real_run([sys.executable, "-c", f"import sys; sys.stdout.buffer.write({output!r})"], **kwargs)
        with patch.object(ocr.shutil, "which", return_value="tesseract"), patch.object(ocr.subprocess, "run", side_effect=emit_tsv):
            words = ocr.recognize(Path("owned-capture.png"))
        self.assertEqual(words[0]["text"], "‘Add")
        self.assertEqual(ocr.locate_label(words, "Add account")["left"], 506)

    def test_model_field_does_not_match_premium_model_label(self):
        words = [word("Model", 80, 200, "default"), word("ID", 120, 200, "default"),
            word("Premium", 80, 300, "premium"), word("model", 120, 300, "premium"), word("ID", 160, 300, "premium")]
        self.assertEqual(ocr.find_label(words, "Model ID", field=True)["top"], 200)

    def test_missing_model_label_cannot_select_the_premium_field(self):
        words = [word("Premium", 80, 300, "premium"), word("model", 120, 300, "premium"), word("ID", 160, 300, "premium")]
        with self.assertRaises(RuntimeError):
            ocr.find_label(words, "Model ID", field=True)

    def test_a_joined_ocr_word_matches_the_exact_label(self):
        words = [word("ModelID", 80, 200, "default"), word("Save", 1100, 200, "default")]
        self.assertEqual(ocr.find_label(words, "Model ID", field=True)["top"], 200)

    def test_model_id_ocr_variants_still_exclude_the_premium_suffix(self):
        words = [word("Model", 80, 200, "default"), word("1D", 120, 200, "default"),
            word("Premium", 80, 300, "premium"), word("model", 120, 300, "premium"), word("1D", 160, 300, "premium")]
        labels = "Model ID|Model 1D|Model lD"
        self.assertEqual(ocr.locate_label(words, labels, field=True)["top"], 200)
        with self.assertRaises(RuntimeError):
            ocr.locate_label(words[2:], labels, field=True)

    def test_account_columns_are_separate_field_label_groups(self):
        words = [word("GitHiub", 80, 300, "row"), word("username", 120, 300, "row"),
            word("Organization", 640, 300, "row")]
        self.assertEqual(ocr.find_label(words, "Organization", field=True)["left"], 640)

    def test_a_sidebar_ocr_glyph_does_not_prefix_the_model_label(self):
        words = [word("x", 24, 200, "row"), word("Model", 80, 200, "row"), word("ID", 120, 200, "row")]
        self.assertEqual(ocr.find_label(words, "Model ID", field=True)["left"], 80)

    def test_fields_exclude_words_left_of_the_settings_content(self):
        words = [word("Settings", 80, 100, "heading"), word("x", 45, 200, "row"),
            word("Model", 80, 200, "row"), word("ID", 120, 200, "row")]
        self.assertEqual(ocr.find_label(words, "Model ID", field=True)["left"], 80)

    def test_optical_glyph_bounds_can_start_left_of_the_heading(self):
        words = [word("Settings", 81, 105, "heading"), word("Accent", 80, 336, "field"),
            word("color", 123, 335, "field")]
        self.assertEqual(ocr.find_label(words, "Accent color", field=True)["left"], 80)

    def test_navigation_excludes_a_same_named_account_provider(self):
        words = [word("Settings", 80, 100, "a"), word("Copilot", 320, 150, "b"), word("Copilot", 200, 300, "c")]
        self.assertEqual(ocr.find_label(words, "Copilot", True)["top"], 150)
        with self.assertRaises(RuntimeError):
            ocr.find_label(words, "Copilot")

    def test_navigation_supports_vertical_settings_sidebar_while_excluding_content_pane(self):
        words = [
            word("Settings", 72, 100, "heading"),
            word("Accounts", 82, 140, "nav-1"),
            word("Accounts", 310, 120, "workspace-heading-in-70px-band"),
            word("Copilot", 82, 236, "nav-4"),
            word("Notifications", 82, 268, "nav-5"),
            word("Advanced", 82, 396, "nav-9"),
            word("Copilot", 360, 300, "body-provider"),
            word("Advanced", 420, 396, "body-heading"),
        ]
        self.assertEqual(ocr.find_label(words, "Accounts", navigation=True)["left"], 82)
        self.assertEqual(ocr.find_label(words, "Copilot", navigation=True)["left"], 82)
        self.assertEqual(ocr.find_label(words, "Notifications", navigation=True)["top"], 268)
        self.assertEqual(ocr.find_label(words, "Advanced", navigation=True)["left"], 82)

    def test_phrase_bounds_use_only_the_requested_words(self):
        words = [word("GitHub", 80, 300, "a"), word("username", 120, 300, "a"), word("Organization", 640, 300, "a")]
        self.assertEqual(ocr.find_label(words, "github username"), dict(left=80, top=300, width=70, height=12))
        with self.assertRaises(RuntimeError):
            ocr.find_label(words, "Missing")

    def test_field_locator_does_not_match_a_description(self):
        words = [word(text, index * 40, 200, "body") for index, text in enumerate("Configure a GitHub username and organization here".split())]
        words += [word("Organization", 640, 300, "field")]
        self.assertEqual(ocr.find_label(words, "Organization", field=True)["top"], 300)

    def test_a_field_label_longer_than_five_words_is_still_a_field_label(self):
        # Windows OCR from native run 39139528913 read this six-word Tempo
        # label as one line; the five-word group guard rejected it.
        actual = [("Start", 72), ("time", 102), ("in", 132), ("the", 145), ("account", 168), ("timezone", 217)]
        words = [dict(text=text, left=left, top=620, width=26, height=13, line="22") for text, left in actual]
        label = ocr.find_label(words, "Start time in the account timezone", field=True)
        self.assertEqual(label, dict(left=72, top=620, width=171, height=13))
        # A longer prose line that merely starts with the label stays excluded.
        prose = words + [dict(text="here", left=260, top=620, width=26, height=13, line="22")]
        with self.assertRaises(RuntimeError):
            ocr.find_label(prose, "Start time in the account timezone", field=True)

    def test_navigation_uses_the_heading_not_the_reload_button(self):
        words = [word("Settings", 80, 100, "heading"), word("Reload", 800, 100, "button"), word("synced", 840, 100, "button"), word("settings", 880, 100, "button"), word("Accounts", 80, 150, "nav")]
        self.assertEqual(ocr.find_label(words, "Accounts", navigation=True)["top"], 150)


    def test_content_scope_excludes_global_tab_titles_at_each_capture_scale(self):
        for scale in (1, 1.5, 2, 3):
            for label in ("Jobs", "History", "Schedules", "Launch", "New job", "alpha", "Development"):
                with self.subTest(scale=scale, label=label):
                    words = [word("File", 100, 20, "menu"), word("Edit", 140, 20, "menu"),
                        word("View", 180, 20, "menu"), word("Help", 280, 20, "menu"),
                        word(label, 100, 55, "global-tab"), word(label, 100, 110, "view")]
                    for item in words:
                        for key in ("left", "top", "width", "height"):
                            item[key] *= scale
                    with self.assertRaises(ocr.AmbiguousLabel):
                        ocr.find_label(words, label)
                    self.assertEqual(ocr.find_label(words, label, content=True)["top"], 110 * scale)
                    with self.assertRaises(RuntimeError):
                        ocr.find_label(words[:-1], label, content=True)

    def test_settings_navigation_ignores_the_clipped_global_tab_heading(self):
        # Windows job 124177959929, settings/retained-drafts original OCR.
        words = json.loads(Path(__file__).with_name("fixtures").joinpath("settings-global-tab-words.json").read_text())
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.find_label(words, "Notifications", navigation=True)
        self.assertEqual(ocr.find_label(words, "Notifications", navigation=True, content=True),
            dict(left=471, top=159, width=75, height=10))

    def test_content_scope_anchors_the_menu_even_when_file_occurs_in_view_labels(self):
        words = [word("File", 100, 20, "menu"), word("Edit", 140, 20, "menu"),
            word("View", 180, 20, "menu"), word("Help", 280, 20, "menu"),
            word("Settings", 100, 55, "global-tab"), word("Settings", 100, 110, "heading"),
            word("Weather", 100, 150, "nav"), word("File", 100, 250, "view-file"),
            word("File", 100, 300, "another-file"), word("Help", 280, 300, "view-help")]
        self.assertEqual(ocr.find_label(words, "Weather", navigation=True, content=True)["top"], 150)
        # A second full menu must fail, rather than choose a row by order.
        words += [word(label, left, 350, "second-menu") for label, left
            in (("File",100),("Edit",140),("View",180),("Help",280))]
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.find_label(words, "Weather", navigation=True, content=True)

    def test_content_scope_still_rejects_competing_view_controls(self):
        words = [word("File", 100, 20, "menu"), word("Edit", 140, 20, "menu"),
                        word("View", 180, 20, "menu"), word("Help", 280, 20, "menu"),
            word("Jobs", 100, 55, "global-tab"), word("Jobs", 100, 110, "view"),
            word("Jobs", 300, 110, "another-control")]
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.find_label(words, "Jobs", content=True)
        with self.assertRaises(RuntimeError):
            ocr.find_label(words[2:], "Jobs", content=True)

    def test_chrome_rows_accepts_buddy_edit_view_help_when_file_is_misread(self):
        # Ubuntu pr-list-actions-dark: Tesseract read File as Fle while Buddy,
        # Edit, View, Help remained ordered on the top menu row.
        words = [word("Buddy", 45, 11, "menu"), word("Fle", 90, 11, "menu"),
            word("Edit", 125, 11, "menu"), word("View", 160, 11, "menu"),
            word("Help", 200, 11, "menu"),
            word("Dashboard", 70, 44, "tab"),
            word("#8", 662, 369, "pr"), word("Paginated", 687, 368, "pr")]
        self.assertEqual(ocr.chrome_rows(words), (23, 56))
        self.assertEqual(ocr.find_label(words, "#8 Paginated", content=True)["top"], 368)
        # Wave 1 centered title ("HemSoft Developments BUDDY") sits right of Edit/View/Help.
        wave1_misread = [
            word("ile", 95, 13, "menu"), word("Edit", 126, 10, "menu"),
            word("View", 165, 10, "menu"), word("Help", 212, 10, "menu"),
            word("HemSoft", 455, 10, "menu"), word("BUDDY", 631, 11, "menu"),
            word("Dashboard", 347, 44, "tab"),
        ]
        self.assertEqual(ocr.chrome_rows(wave1_misread), (23, 56))
        # All four menu labels together stay one unique menu row, never two.
        full = [word("Buddy", 45, 11, "menu"), word("File", 90, 11, "menu"),
            word("Edit", 125, 11, "menu"), word("View", 160, 11, "menu"),
            word("Help", 200, 11, "menu"), word("Dashboard", 70, 44, "tab")]
        self.assertEqual(ocr.chrome_rows(full), (23, 56))
        # Competing File+View+Help and Buddy+Edit+View+Help rows are ambiguous.
        competing = full + [word(label, left, 300, "second") for label, left
            in (("Buddy", 45), ("Edit", 125), ("View", 160), ("Help", 200))]
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.chrome_rows(competing)
        # Duplicate, reversed, or unanchored Edit+View+Help rows still fail.
        for bad in (
            words + [word("Buddy", 10, 11, "dup")],
            [word("Buddy", 220, 11, "menu"), word("Edit", 125, 11, "menu"),
             word("View", 160, 11, "menu"), word("Help", 200, 11, "menu"),
             word("Dashboard", 70, 44, "tab")],
            [word("Edit", 125, 11, "menu"), word("View", 160, 11, "menu"),
             word("Help", 200, 11, "menu"), word("Dashboard", 70, 44, "tab")],
        ):
            with self.assertRaises(RuntimeError):
                ocr.chrome_rows(bad)

    def test_workspace_target_scales_cropped_band_and_preserves_ambiguity(self):
        with tempfile.TemporaryDirectory() as root:
            image = Path(root) / "locator.png"
            image.write_bytes(b"owned capture")
            misread_full = [word("GitHub:", 312, 44, "tab"), word("Repostories", 361, 44, "tab")]
            misread_crop = [word("GitHub:", 312, 10, "tab"), word("Repostries", 359, 10, "tab")]
            scaled_hit = [word("GitHub:", 936, 30, "tab"),
                dict(text="Repositories", left=1077, top=30, width=189, height=27, line="tab")]
            with patch.object(ocr.sys, "platform", "darwin"), \
                    patch.object(ocr, "workspace_geometry", return_value=(34, 68)), \
                    patch.object(ocr.subprocess, "run"), \
                    patch.object(ocr, "recognize", side_effect=[misread_full, misread_crop, scaled_hit]) as recognize:
                found = ocr.workspace_target(image, "Repositories")
                self.assertEqual(found, dict(left=359.0, top=44.0, width=63.0, height=9.0))
                self.assertEqual(recognize.call_count, 3)
            self.assertTrue(image.with_suffix(".workspace-band.ocr.json").is_file())
            self.assertTrue(image.with_suffix(".workspace-band.ocr-scale3.ocr.json").is_file())
            # Ambiguity on the original crop fails immediately without scaled retries.
            ambiguous_crop = [word("Repositories", 100, 10, "tab"), word("Repositories", 300, 10, "tab")]
            with patch.object(ocr.sys, "platform", "darwin"), \
                    patch.object(ocr, "workspace_geometry", return_value=(34, 68)), \
                    patch.object(ocr.subprocess, "run"), \
                    patch.object(ocr, "recognize", side_effect=[misread_full, ambiguous_crop]) as recognize:
                with self.assertRaises(ocr.AmbiguousLabel):
                    ocr.workspace_target(image, "Repositories")
                self.assertEqual(recognize.call_count, 2)
            # Windows stays on the 1x band to avoid exceeding OcrEngine.MaxImageDimension.
            with patch.object(ocr.sys, "platform", "win32"), \
                    patch.object(ocr, "workspace_geometry", return_value=(34, 68)), \
                    patch.object(ocr.subprocess, "run"), \
                    patch.object(ocr, "recognize_windows", side_effect=[misread_full, misread_crop]) as native:
                with self.assertRaises(RuntimeError):
                    ocr.workspace_target(image, "Repositories")
                self.assertEqual(native.call_count, 2)
            # When an open Bookmarks sidebar shifts tabs across the (0.8, 0.1) strip,
            # workspace_target falls back to the farther-right blank strip (0.86, 0.05).
            strips = []
            def geometry_fallback(path, strip=None):
                strips.append(strip)
                if strip == (.86, .05):
                    return (31, 66)
                raise RuntimeError("The workspace chrome bands do not match the shell layout")
            with patch.object(ocr.sys, "platform", "linux"), \
                    patch.object(ocr, "workspace_geometry", side_effect=geometry_fallback), \
                    patch.object(ocr.subprocess, "run"), \
                    patch.object(ocr, "recognize", side_effect=[misread_full, misread_crop, scaled_hit]):
                found = ocr.workspace_target(image, "Repositories")
                self.assertEqual(found, dict(left=359.0, top=41.0, width=63.0, height=9.0))
            self.assertEqual(strips, [None, (.8, .1), (.86, .05)])

    def test_icon_prefixed_control_label_beats_prose_without_hiding_competing_controls(self):
        # Apple Vision reads RefreshCw + "Refresh" as ["S", "Refresh"] alongside
        # the Todoist banner "Previous tasks were retained. Refresh to load a stable list."
        prose = [
            word("Previous", 360, 185, "banner"), word("tasks", 415, 185, "banner"),
            word("retained.", 460, 185, "banner"), word("Refresh", 520, 185, "banner"),
            word("to", 570, 185, "banner"), word("load", 590, 185, "banner"),
        ]
        icon_button = [word("S", 881, 95, "btn"), word("Refresh", 902, 95, "btn")]
        found = ocr.find_label(icon_button + prose, "Refresh")
        self.assertEqual(found["left"], 902)
        self.assertEqual(found["top"], 95)
        # A bare exact label still takes precedence over an icon-prefixed match.
        bare_button = [word("Refresh", 600, 95, "bare")]
        bare_found = ocr.find_label(icon_button + bare_button + prose, "Refresh")
        self.assertEqual(bare_found["left"], 600)
        # Two competing icon-prefixed controls still fail as ambiguous.
        second_icon = [word("R", 881, 140, "btn2"), word("Refresh", 902, 140, "btn2")]
        with self.assertRaises(ocr.AmbiguousLabel):
            ocr.find_label(icon_button + second_icon + prose, "Refresh")

    def test_field_anchor_accepts_single_glyph_icon_prefix_but_rejects_word_prefix(self):
        # Vision reads RefreshCw + "Refresh" as ["C", "Refresh"] in Bookmarks light theme,
        # which bounds ("between", "Fixture", "Refresh", "Search").
        words = [
            word("C", 1008, 90, "refresh"), word("Refresh", 1025, 90, "refresh"),
            word("D", 64, 105, "tree"), word("Fixture", 82, 105, "tree"),
            word("Search", 359, 146, "search"),
            word("G", 395, 289, "card"), word("Fixture", 412, 289, "card"),
        ]
        found = ocr.find_label(words, "Fixture", between=("Refresh", "Search"))
        self.assertEqual((found["left"], found["top"]), (82, 105))
        # Multi-character word prefixes must still never satisfy field=True.
        with self.assertRaises(RuntimeError):
            ocr.find_label([word("Premium", 100, 90, "row"), word("Model", 145, 90, "row"),
                word("ID", 190, 90, "row")], "Model ID", field=True)
        # Trailing prose in the same spatial group after a single-glyph prefix must not satisfy field=True.
        with self.assertRaises(RuntimeError):
            ocr.find_label([word("A", 100, 90, "row"), word("Refresh", 145, 90, "row"),
                word("hint", 190, 90, "row")], "Refresh", field=True)
        # A bare start-of-group field match still wins over an icon-prefixed match.
        bare = [word("Refresh", 300, 90, "bare"), word("now", 360, 90, "bare")]
        self.assertEqual(ocr.find_label(words + bare, "Refresh", field=True)["left"], 300)


if __name__ == "__main__":
    unittest.main()

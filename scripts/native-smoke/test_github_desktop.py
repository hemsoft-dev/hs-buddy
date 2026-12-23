"""Bind GitHub evidence to the installed binary and its actual route content."""
import hashlib
import base64
import importlib.util
import json
import struct
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location("github_desktop", Path(__file__).with_name("github-desktop.py"))
desktop = importlib.util.module_from_spec(spec)
spec.loader.exec_module(desktop)


def word(text, left, top, width=40, height=12):
    return dict(text=text, left=left, top=top, width=width, height=height)


FOOTER_TOP = 800


def footer(*extra):
    return [word("5", 10, FOOTER_TOP), word("PRs", 20, FOOTER_TOP), word("0", 80, FOOTER_TOP),
        word("schedules", 90, FOOTER_TOP), word("0", 180, FOOTER_TOP), word("jobs", 190, FOOTER_TOP), *extra]


class StatusBar(unittest.TestCase):
    def test_footer_row_needs_the_assistant_brand_and_sync_items(self):
        complete = footer(word("Next", 260, FOOTER_TOP), word("sync", 300, FOOTER_TOP), word("4m", 340, FOOTER_TOP),
            word("Copilot", 560, FOOTER_TOP), word("Buddy", 640, FOOTER_TOP))
        desktop.verify_status_bar(complete)
        syncing = footer(word("Syncing", 260, FOOTER_TOP), word("PR", 320, FOOTER_TOP), word("lists...", 350, FOOTER_TOP),
            word("Copilot", 560, FOOTER_TOP), word("Buddy", 640, FOOTER_TOP))
        desktop.verify_status_bar(syncing)
        off = footer(word("Auto-refresh", 260, FOOTER_TOP), word("off", 360, FOOTER_TOP),
            word("Copilot", 560, FOOTER_TOP), word("Buddy", 640, FOOTER_TOP))
        desktop.verify_status_bar(off)

    def test_items_elsewhere_in_the_window_do_not_count(self):
        # The assistant panel's own heading must not stand in for the footer item.
        content = footer(word("Next", 260, FOOTER_TOP), word("sync", 300, FOOTER_TOP), word("Buddy", 640, FOOTER_TOP),
            word("Copilot", 900, 80))
        with self.assertRaisesRegex(RuntimeError, "missing Copilot"):
            desktop.verify_status_bar(content)
        with self.assertRaisesRegex(RuntimeError, "missing PR sync"):
            desktop.verify_status_bar(footer(word("Copilot", 560, FOOTER_TOP), word("Buddy", 640, FOOTER_TOP)))
        with self.assertRaisesRegex(RuntimeError, "No native status footer"):
            desktop.verify_status_bar([word("Copilot", 560, FOOTER_TOP), word("Buddy", 640, FOOTER_TOP)])

    def test_check_status_bar_falls_back_to_macos_vision_when_tesseract_misreads_sync(self):
        complete = footer(word("Next", 260, FOOTER_TOP), word("sync", 300, FOOTER_TOP), word("14m", 340, FOOTER_TOP),
            word("Copilot", 560, FOOTER_TOP), word("Buddy", 640, FOOTER_TOP))
        misread = footer(word("Next", 260, FOOTER_TOP), word("syne", 300, FOOTER_TOP), word("14m", 340, FOOTER_TOP),
            word("Copilot", 560, FOOTER_TOP), word("Buddy", 640, FOOTER_TOP))
        with TemporaryDirectory() as temporary:
            image = Path(temporary) / "status-bar-dark.png"
            image.write_bytes(b"png")
            with patch.object(desktop.sys, "platform", "darwin"), \
                    patch.dict("os.environ", {"BUDDY_SETTINGS_OCR_HELPER": "/tmp/buddy-ocr-words"}), \
                    patch.object(desktop, "analysis_images", return_value=[image]), \
                    patch.object(desktop.settings.ocr, "recognize", return_value=misread), \
                    patch.object(desktop.settings.ocr, "recognize_macos", return_value=complete) as vision:
                desktop.check_status_bar(image)
            vision.assert_called_once_with(image)
            self.assertEqual(json.loads(image.with_suffix(".status-words-darwin.json").read_text()), complete)

            # Ambiguity from Vision must propagate directly rather than being wrapped.
            with patch.object(desktop.sys, "platform", "darwin"), \
                    patch.dict("os.environ", {"BUDDY_SETTINGS_OCR_HELPER": "/tmp/buddy-ocr-words"}), \
                    patch.object(desktop, "analysis_images", return_value=[image]), \
                    patch.object(desktop.settings.ocr, "recognize", return_value=misread), \
                    patch.object(desktop.settings.ocr, "recognize_macos", side_effect=desktop.settings.ocr.AmbiguousLabel("two footers")):
                with self.assertRaises(desktop.settings.ocr.AmbiguousLabel):
                    desktop.check_status_bar(image)


class InstalledEvidence(unittest.TestCase):
    def test_review_fixture_uses_visible_retained_routes_when_tooltip_covers_sidebar(self):
        evidence = json.loads(Path(__file__).with_name('fixtures').joinpath(
            'github-review-tooltip-occlusion.json').read_text(encoding='utf-8'))
        with self.assertRaisesRegex(RuntimeError, 'None of the requested visible labels'):
            desktop.settings.ocr.sidebar_label(evidence['occluded'], 'My PRs')
        mac = json.loads(Path(__file__).with_name('fixtures').joinpath(
            'github-review-macos-tooltip.json').read_text(encoding='utf-8'))
        bottom = mac['geometry']['workspace'][1]
        with self.assertRaisesRegex(RuntimeError, 'None of the requested visible labels'):
            desktop.settings.ocr.sidebar_label(mac['words'], 'My PRs', workspace_bottom=bottom)
        mac_content = desktop.settings.ocr.content_words(mac['words'], workspace_bottom=bottom)
        row = desktop.settings.ocr.locate_label(mac_content, '#7 First private navigation review')
        without_row = [word for word in mac_content if not (
            row['top'] <= word['top'] < row['top'] + row['height']
            and row['left'] <= word['left'] < row['left'] + row['width'])]
        with self.assertRaises(RuntimeError):
            desktop.settings.ocr.locate_label(without_row, '#7 First private navigation review')
        for session in ('x11', 'windows', 'macos'):
            with self.subTest(session=session), TemporaryDirectory() as temporary:
                output = Path(temporary).resolve()
                config = output / 'config.json'
                config.write_text(json.dumps(dict(native={}, notifications={})))
                api = Mock(requests=[])
                def drive(name, actions, record):
                    words = mac['words'] if session == 'macos' else evidence['occluded'] if session == 'x11' else evidence['clear']
                    navigation = []
                    for kind, *values in actions:
                        # The continued failure proves hover does not clear
                        # this frame. Never substitute a hypothetical image.
                        if kind == 'workspace':
                            self.assertEqual(session, 'x11')
                            desktop.settings.ocr.locate_label(
                                desktop.settings.ocr.workspace_words(words), values[0])
                            navigation.append(kind)
                            break
                        if kind == 'sidebar':
                            desktop.settings.ocr.sidebar_label(words, values[0],
                                **({'workspace_bottom': bottom} if session == 'macos' else {}))
                            navigation.append(kind)
                            break
                        if kind == 'wait_content':
                            self.assertEqual(session, 'macos')
                            content = desktop.settings.ocr.content_words(words, workspace_bottom=bottom)
                            desktop.settings.ocr.locate_label(content, values[0])
                            navigation.append(kind)
                            break
                    self.assertEqual(navigation, [{'x11': 'workspace', 'windows': 'sidebar', 'macos': 'wait_content'}[session]])
                    self.assertNotIn(('hover', 'title'), actions)
                    api.requests.append(dict(method='POST', path='/repos/team/private/issues/7/comments',
                        account='fixture-one', body=dict(body='@coderabbitai full review')))
                    return output / name
                with patch.object(desktop, 'check'):
                    desktop.qualify_review_sound(Mock(drive=drive, session=session), config, output, api)

    def test_review_completion_requires_one_scoped_request_and_restores_settings(self):
        cases = ((receipt, aliased) for receipt in (None, "wrong-account", "duplicate", "correct")
            for aliased in (False, True))
        for receipt, aliased in cases:
            with self.subTest(receipt=receipt, aliased=aliased), TemporaryDirectory() as temporary:
                if aliased:
                    # Reproduce a lexical alias without requiring symlink
                    # privileges or a runner's particular short-path spelling.
                    segment = Path(temporary) / "alias-segment"
                    segment.mkdir()
                    temporary = str(segment / "..")
                output = Path(temporary).resolve()
                config = output / "config.json"
                original = dict(playSoundOnReviewComplete=False, reviewCompleteSoundPath="", retained="yes")
                config.write_text(json.dumps(dict(native={}, notifications=original)))
                api = Mock(requests=[])
                def drive(name, actions, record):
                    current = json.loads(config.read_text())
                    self.assertTrue(current["notifications"]["playSoundOnReviewComplete"])
                    sound = Path(current["notifications"]["reviewCompleteSoundPath"])
                    self.assertTrue(sound.is_file())
                    self.assertTrue(sound.is_relative_to(output))
                    if receipt:
                        api.requests.append(dict(method="POST", path="/repos/team/private/issues/7/comments",
                            account="fixture-two" if receipt == "wrong-account" else "fixture-one",
                            body=dict(body="@coderabbitai full review")))
                        if receipt == "duplicate":
                            api.requests.append(dict(api.requests[-1]))
                    return output / name
                with patch.object(desktop, "check") as check:
                    if receipt == "correct":
                        desktop.qualify_review_sound(Mock(drive=drive), config, output, api)
                        check.assert_called_once()
                    else:
                        with self.assertRaisesRegex(RuntimeError, "exactly one scoped"):
                            desktop.qualify_review_sound(Mock(drive=drive), config, output, api)
                        check.assert_not_called()
                self.assertEqual(json.loads(config.read_text())["notifications"], original)

    def test_restarted_qualification_requires_the_actual_needs_review_fixture_row(self):
        capture = json.loads(Path(__file__).with_name('fixtures').joinpath('github-restored-needs-review.json').read_text())
        original_check = desktop.check
        class CheckedRestoredList(Exception):
            pass
        for missing in (None, 'Needs Review', '#8 Paginated fixture follow-up'):
            with self.subTest(missing=missing), TemporaryDirectory() as temporary:
                output = Path(temporary) / 'profile'
                def drive(name, *args, **kwargs):
                    if name == 'review-dark':
                        config = output / 'config.json'
                        value = json.loads(config.read_text())
                        value['native']['github'] = dict(viewModes={'pr-list-my-prs': 'list'})
                        config.write_text(json.dumps(value))
                    directory = output / name
                    directory.mkdir()
                    return directory
                checked = []
                def check(path, *markers, **kwargs):
                    checked.append(path.name)
                    if path.name != 'restored-sidebar-list-dark.png':
                        return
                    original_check(path, *markers, **kwargs)
                    raise CheckedRestoredList
                def run(*args, **kwargs):
                    if args[0] == 'ffmpeg':
                        return ''
                    mode = int(args[args.index('--psm') + 1])
                    text = next((layout['text'] for layout in capture['layouts']
                        if layout['image'] == Path(args[1]).name and layout['mode'] == mode), '')
                    return text.replace(missing.casefold(), '') if missing else text
                driver = Mock()
                driver.drive.side_effect = drive
                backend = Mock()
                backend.query.return_value = dict(viewModes={'pr-list-my-prs': 'list'})
                api = Mock(requests=[dict(method='POST', path='/issues/7/comments', account='fixture-one',
                    body=dict(body='Installed native fixture comment'))])
                with patch.object(desktop, 'installed_binary', return_value={}), \
                        patch.object(desktop, 'mutate'), patch.object(desktop, 'verify_detail_requests'), \
                        patch.object(desktop, 'require_activity'), patch.object(desktop.settings, 'Driver', return_value=driver), \
                        patch.object(desktop, 'check', side_effect=check), patch.object(desktop.settings, 'run', side_effect=run):
                    expected = RuntimeError if missing else CheckedRestoredList
                    with self.assertRaises(expected):
                        desktop.qualify(Path('owned-buddy'), output, 'windows', 'fixture', backend, api)
                self.assertEqual(checked[-1], 'restored-sidebar-list-dark.png')
                self.assertEqual(driver.drive.call_count, 2)

    def test_the_workbench_opens_a_personal_namespace_and_removes_it_again(self):
        for failure in (None, RuntimeError("drive failed")):
            with self.subTest(failure=failure), TemporaryDirectory() as temporary:
                output = Path(temporary)
                config = output / 'config.json'
                accounts = [dict(username='fixture-one', org='fixture-org')]
                config.write_text(json.dumps(dict(github=dict(accounts=accounts), native={})))
                driver = Mock()
                def drive(name, actions):
                    # The scene sees the personal account in its configuration.
                    self.assertIn(dict(username='fixture-one', org='fixture-person'),
                        json.loads(config.read_text())['github']['accounts'])
                    if failure:
                        raise failure
                    return output
                driver.drive.side_effect = drive
                with patch.object(desktop, 'mutate', return_value='account-id') as mutate, \
                        patch.object(desktop, 'check') as check:
                    if failure:
                        with self.assertRaises(RuntimeError):
                            desktop.qualify_workbench(driver, config, Mock())
                    else:
                        desktop.qualify_workbench(driver, config, Mock())
                self.assertEqual([call.args[1] for call in mutate.call_args_list],
                    ['githubAccounts:create', 'githubAccounts:remove'])
                self.assertEqual(mutate.call_args_list[1].args[2], dict(id='account-id'))
                self.assertEqual(json.loads(config.read_text())['github']['accounts'], accounts)
                actions = driver.drive.call_args.args[1]
                self.assertIn(('content', 'fixture-person / fixture-one'), actions)
                self.assertIn(('wait_scroll_text', 'Fixture workbench issue', 'Current workbench'), actions)
                if failure:
                    check.assert_not_called()
                else:
                    check.assert_called_once_with(output / 'workbench-dark.png', 'Current workbench',
                        'workbench-demo', 'Fixture workbench issue')

    def run_workbench_cleanup(self, create=None, remove=None, drive=None, restore=None, checked=None):
        """Run qualify_workbench with the given failures; return the raised
        error, the configured accounts afterwards, and the mutations made."""
        with TemporaryDirectory() as temporary:
            output = Path(temporary)
            config = output / 'config.json'
            accounts = [dict(username='fixture-one', org='fixture-org')]
            config.write_text(json.dumps(dict(github=dict(accounts=accounts), native={})))
            driver = Mock()
            driver.drive.side_effect = drive or (lambda name, actions: output)
            def mutate(backend, name, args):
                failure = create if name == 'githubAccounts:create' else remove
                if failure:
                    raise failure
                return 'account-id'
            write_text = Path.write_text
            def restoring(path, text, *args, **kwargs):
                # The first write adds the account; the second is the restore.
                if restore and 'fixture-person' not in text:
                    raise restore
                return write_text(path, text, *args, **kwargs)
            raised = None
            with patch.object(desktop, 'mutate', side_effect=mutate) as mutated, \
                    patch.object(desktop, 'check', side_effect=checked), \
                    patch.object(Path, 'write_text', restoring):
                try:
                    desktop.qualify_workbench(driver, config, Mock())
                except Exception as error:
                    raised = error
            saved = json.loads(config.read_text())['github']['accounts']
            return raised, saved, [call.args[1] for call in mutated.call_args_list]

    def test_a_failed_account_create_still_restores_the_configuration(self):
        failure = RuntimeError("create failed")
        raised, saved, mutations = self.run_workbench_cleanup(create=failure)
        self.assertIs(raised, failure)
        self.assertEqual(saved, [dict(username='fixture-one', org='fixture-org')])
        # No account was created, so none is removed.
        self.assertEqual(mutations, ['githubAccounts:create'])

    def test_a_failed_account_removal_is_a_note_on_the_scenes_own_error(self):
        failure = RuntimeError("drive failed")
        def drive(name, actions):
            raise failure
        raised, saved, mutations = self.run_workbench_cleanup(
            drive=drive, remove=ConnectionError("remove failed"))
        self.assertIs(raised, failure)
        self.assertEqual(raised.__notes__, ['Fixture account removal failed: ConnectionError'])
        # The configuration was repaired before the removal was attempted.
        self.assertEqual(saved, [dict(username='fixture-one', org='fixture-org')])
        self.assertEqual(mutations, ['githubAccounts:create', 'githubAccounts:remove'])

    def test_a_failed_cleanup_after_a_passing_scene_fails_the_scene(self):
        removal = ConnectionError("remove failed")
        raised, saved, _ = self.run_workbench_cleanup(remove=removal)
        self.assertIs(raised, removal)
        self.assertEqual(saved, [dict(username='fixture-one', org='fixture-org')])

    def test_a_failed_screenshot_check_is_raised_with_cleanup_failures_as_notes(self):
        failure = RuntimeError("Current workbench is missing")
        raised, saved, mutations = self.run_workbench_cleanup(
            checked=failure, remove=ConnectionError("remove failed"))
        self.assertIs(raised, failure)
        self.assertEqual(raised.__notes__, ['Fixture account removal failed: ConnectionError'])
        # Cleanup still ran after the failed check.
        self.assertEqual(saved, [dict(username='fixture-one', org='fixture-org')])
        self.assertEqual(mutations, ['githubAccounts:create', 'githubAccounts:remove'])

    def test_a_failed_configuration_restore_still_removes_the_account(self):
        restore = OSError("disk full")
        removal = ConnectionError("remove failed")
        raised, _, mutations = self.run_workbench_cleanup(restore=restore, remove=removal)
        self.assertIs(raised, restore)
        self.assertEqual(raised.__notes__, ['Fixture account removal also failed: ConnectionError'])
        self.assertEqual(mutations, ['githubAccounts:create', 'githubAccounts:remove'])

    def approval(self, **changes):
        request = dict(method='POST', path='/repos/fixture-org/native-demo/pulls/8/reviews', account='fixture-one',
            body=dict(event='APPROVE', body='Approved', commit_id=desktop.github_backend.SHA))
        request.update(changes)
        return request

    def run_list_actions(self, theme, requests=(), failure=None):
        with TemporaryDirectory() as temporary:
            output = Path(temporary)
            config = output / 'config.json'
            original = json.dumps(dict(native=dict(activeSection='dashboard'), ui={}))
            config.write_text(original)
            api = Mock(requests=[dict(method='GET', path='/earlier', account='fixture-one', body=None),
                self.approval(path='/repos/fixture-org/native-demo/pulls/7/reviews')])
            seen = {}
            def drive(name, actions, record):
                seen.update(name=name, actions=actions, record=record,
                    section=json.loads(config.read_text())['native']['activeSection'])
                if failure:
                    raise failure
                api.requests.extend(requests)
                return output / name
            with patch.object(desktop, 'check') as check:
                raised = None
                try:
                    desktop.qualify_list_actions(Mock(drive=drive), config, api, theme=theme)
                except Exception as error:
                    raised = error
            restored = config.read_text() == original
        return seen, check, raised, restored

    def test_the_list_menu_is_right_clicked_on_the_row_and_checked_in_each_theme(self):
        for theme in ('dark', 'light'):
            with self.subTest(theme=theme):
                seen, check, raised, restored = self.run_list_actions(theme, [self.approval()])
                self.assertIsNone(raised)
                self.assertTrue(restored)
                self.assertEqual(seen['section'], 'github')
                actions = seen['actions']
                self.assertEqual(actions[:6], [('sidebar', 'Needs Review'), ('wait_content', desktop.LIST_ROW),
                    ('content_menu', desktop.LIST_ROW), ('wait_text', 'Copy Link'),
                    ('capture', f'pr-list-context-menu-{theme}'), ('key', 'Escape')])
                directory = Path(seen['name'])
                menu = check.call_args_list[0]
                self.assertEqual(menu.args[0].name, f'pr-list-context-menu-{theme}.png')
                self.assertEqual(menu.args[1:], (desktop.LIST_ROW_UNDER_MENU, *desktop.LIST_MENU))
                self.assertEqual(menu.kwargs, {})
                self.assertIn('Address Unresolved', desktop.LIST_MENU)
                self.assertEqual(seen['record'], theme == 'dark')
                if theme == 'dark':
                    # The row's own button, then the PR page's confirmation.
                    self.assertEqual(actions[7:], [('content', 'Approve…'), ('wait_content', 'Confirm action'),
                        ('content', 'Confirm action'), ('wait_content', 'Commit approved'),
                        ('capture', 'pr-list-approve-dark')])
                    self.assertEqual(check.call_args_list[1].args[0].name, 'pr-list-approve-dark.png')
                    self.assertEqual(check.call_args_list[1].args[1:], (desktop.LIST_ROW, 'Approved', 'Commit approved'))
                else:
                    self.assertEqual(len(actions), 7)
                    self.assertEqual(check.call_count, 1)

    def test_the_dark_pass_needs_exactly_one_approval_of_the_row_at_its_head(self):
        # An approval from before the scene does not count; the scene's must.
        for requests in ([], [self.approval(account='fixture-two')],
                [self.approval(body=dict(event='APPROVE', body='Approved', commit_id='b' * 40))],
                [self.approval(), self.approval()],
                [self.approval(), self.approval(path='/repos/fixture-org/native-demo/pulls/9/reviews')]):
            with self.subTest(requests=requests):
                _, _, raised, restored = self.run_list_actions('dark', requests)
                self.assertIsInstance(raised, RuntimeError)
                self.assertIn('approv', str(raised))
                self.assertTrue(restored)

    def test_a_failed_list_drive_still_restores_the_configuration(self):
        failure = RuntimeError('menu did not open')
        _, check, raised, restored = self.run_list_actions('dark', failure=failure)
        self.assertIs(raised, failure)
        self.assertTrue(restored)
        check.assert_not_called()

    def run_issue_menu(self, theme, requests=(), failure=None):
        with TemporaryDirectory() as temporary:
            output = Path(temporary)
            config = output / 'config.json'
            original = json.dumps(dict(native=dict(activeSection='dashboard'), ui={}))
            config.write_text(original)
            # A write from before the step does not count against it.
            api = Mock(requests=[self.approval()])
            seen = {}
            def drive(name, actions, record):
                seen.update(name=name, actions=actions, record=record,
                    section=json.loads(config.read_text())['native']['activeSection'])
                # The opened Ralph form saves its section.
                value = json.loads(config.read_text())
                value['native']['activeSection'] = 'ralph'
                config.write_text(json.dumps(value))
                if failure:
                    raise failure
                api.requests.extend(requests)
                return output / name
            with patch.object(desktop, 'check') as check:
                raised = None
                try:
                    desktop.qualify_issue_row_menu(Mock(drive=drive), config, api, theme=theme)
                except Exception as error:
                    raised = error
            restored = config.read_text() == original
        return seen, check, raised, restored

    ISSUE_READ = dict(method='GET', path='/repos/fixture-org/native-demo/issues/11', account='fixture-one', body=None)

    def test_the_issue_menu_is_right_clicked_on_the_row_and_checked_in_each_theme(self):
        reads = [dict(method='GET', path='/repos/fixture-org/native-demo/issues', account='fixture-one', body=None),
            self.ISSUE_READ]
        for theme in ('dark', 'light'):
            with self.subTest(theme=theme):
                seen, check, raised, restored = self.run_issue_menu(theme, reads)
                self.assertIsNone(raised)
                self.assertTrue(restored)
                self.assertEqual(seen['section'], 'github')
                self.assertEqual(seen['name'], f'issue-row-menu-{theme}')
                actions = seen['actions']
                self.assertEqual(actions[:8], [('content', 'Filters & navigation'), ('content', 'Repositories'),
                    ('content', 'fixture-org/native-demo'), ('tab', 'Open issues'), ('wait_content', desktop.ISSUE_ROW),
                    ('content_menu', desktop.ISSUE_ROW), ('wait_text', 'Copy Link'), ('capture', f'issue-row-menu-{theme}')])
                menu = check.call_args_list[0]
                self.assertEqual(menu.args[0].name, f'issue-row-menu-{theme}.png')
                self.assertEqual(menu.args[1:], (desktop.ISSUE_ROW_UNDER_MENU, *desktop.ISSUE_MENU))
                # Electron's order: View Details, Start Ralph Loop, Copy Link, Open on GitHub.
                self.assertEqual(desktop.ISSUE_MENU, ('View Details', 'Start Ralph Loop', 'Copy Link', 'Open on GitHub'))
                self.assertEqual(seen['record'], theme == 'dark')
                if theme == 'dark':
                    # Content scope keeps the wait off the "Launch Ralph" workspace tab.
                    self.assertEqual(actions[8:], [('content', 'Start Ralph Loop…'), ('wait_content', 'Launch'),
                        ('sleep', 1), ('capture', 'issue-row-ralph-dark'),
                        ('wait_scroll_text', 'Synthetic issue body'), ('capture', 'issue-row-ralph-body-dark')])
                    form = check.call_args_list[1]
                    self.assertEqual(form.args[0].name, 'issue-row-ralph-dark.png')
                    self.assertEqual(form.args[1:], ('Ralph Loop', 'Launch', 'Fix GitHub Issue #11', 'fix/issue-11'))
                    body = check.call_args_list[2]
                    self.assertEqual(body.args[0].name, 'issue-row-ralph-body-dark.png')
                    self.assertEqual(body.args[1:], ('Fix GitHub Issue #11', 'Synthetic issue body'))
                else:
                    self.assertEqual(actions[8:], [('key', 'Escape'), ('sleep', 1)])
                    self.assertEqual(check.call_count, 1)

    def test_start_ralph_loop_must_read_issue_11_as_the_listed_account(self):
        # A read from before the step, another account's or another issue's does not count.
        for requests in ([], [dict(self.ISSUE_READ, account='fixture-two')],
                [dict(self.ISSUE_READ, path='/repos/fixture-org/native-demo/issues/12')]):
            with self.subTest(requests=requests):
                _, _, raised, restored = self.run_issue_menu('dark', requests)
                self.assertIsInstance(raised, RuntimeError)
                self.assertIn('did not read #11', str(raised))
                self.assertTrue(restored)
        # The light pass only opens the menu.
        _, _, raised, _ = self.run_issue_menu('light', [])
        self.assertIsNone(raised)

    def test_the_issue_menu_step_fails_on_a_github_write_and_restores_the_configuration(self):
        write = dict(method='POST', path='/repos/fixture-org/native-demo/issues/11/comments', account='fixture-one',
            body=dict(body='x'))
        _, _, raised, restored = self.run_issue_menu('dark', [write])
        self.assertIsInstance(raised, RuntimeError)
        self.assertIn('wrote', str(raised))
        self.assertTrue(restored)
        # A GraphQL mutation is a write too; a GraphQL query is not.
        mutation = dict(method='POST', path='/graphql', account='fixture-one', query='mutation NativeResolve',
            body=None, variables={})
        _, _, raised, restored = self.run_issue_menu('dark', [mutation])
        self.assertIsInstance(raised, RuntimeError)
        self.assertIn('GraphQL mutation', str(raised))
        self.assertTrue(restored)
        _, _, raised, _ = self.run_issue_menu('dark', [dict(mutation, query='query NativeIssues'), self.ISSUE_READ])
        self.assertIsNone(raised)
        failure = RuntimeError('menu did not open')
        _, check, raised, restored = self.run_issue_menu('dark', failure=failure)
        self.assertIs(raised, failure)
        self.assertTrue(restored)
        check.assert_not_called()

    THREAD_READ = dict(method='POST', path='/graphql', account='fixture-one', query='query NativeAddressThreads',
        body=None, variables=dict(owner='fixture-org', repo='native-demo', number=8, after=None))
    COMMENT_READ = dict(method='POST', path='/graphql', account='fixture-one',
        query='query NativeAddressThreadComments', body=None, variables=dict(id='PRRT_eight', after=None))

    def run_address_comments(self, requests=(), failure=None):
        with TemporaryDirectory() as temporary:
            output = Path(temporary)
            config = output / 'config.json'
            original = json.dumps(dict(native=dict(activeSection='dashboard'), ui=dict(assistantOpen=False)))
            config.write_text(original)
            api = Mock(requests=[dict(self.THREAD_READ, account='fixture-two')])
            seen = {}
            def drive(name, actions, record):
                seen.update(name=name, actions=actions, record=record,
                    section=json.loads(config.read_text())['native']['activeSection'])
                # The opened assistant saves ui.assistantOpen.
                value = json.loads(config.read_text())
                value['ui']['assistantOpen'] = True
                config.write_text(json.dumps(value))
                if failure:
                    raise failure
                api.requests.extend(requests)
                return output / name
            with patch.object(desktop, 'check') as check, patch.object(desktop, 'check_column') as column:
                raised = None
                try:
                    desktop.qualify_address_comments(Mock(drive=drive), config, api)
                except Exception as error:
                    raised = error
            restored = config.read_text() == original
            seen['column'] = column
        return seen, check, raised, restored

    def test_address_unresolved_comments_is_chosen_from_the_row_menu_and_shows_the_queued_payload(self):
        seen, check, raised, restored = self.run_address_comments([self.THREAD_READ, self.COMMENT_READ])
        self.assertIsNone(raised)
        self.assertTrue(restored, 'the opened assistant is closed again')
        self.assertEqual(seen['section'], 'github')
        self.assertTrue(seen['record'])
        self.assertEqual(seen['actions'], [('sidebar', 'Needs Review'), ('wait_content', desktop.LIST_ROW),
            ('content_menu', desktop.LIST_ROW), ('wait_text', 'Address Unresolved Comments'),
            ('content', 'Address Unresolved Comments'), ('wait_text', 'Queued prompt'),
            ('sleep', 2), ('capture', 'address-comments-dark')])
        check.assert_called_once()
        self.assertEqual(check.call_args.args[0].name, 'address-comments-dark.png')
        self.assertEqual(check.call_args.args[1:], ('Copilot Assistant', 'Queued prompt'))
        # #8's unresolved thread path, which no other fixture PR has, read in
        # the queued block's column only.
        column = seen['column']
        column.assert_called_once()
        self.assertEqual(column.call_args.args[0].name, 'address-comments-dark.png')
        self.assertEqual(column.call_args.args[1:], ('Queued prompt', 'Queued prompt', 'pagination.rs'))

    def test_address_unresolved_comments_must_read_pr_8_as_the_list_account_and_write_nothing(self):
        write = dict(method='POST', path='/repos/fixture-org/native-demo/issues/8/comments', account='fixture-one',
            query='', body=dict(body='x'), variables=None)
        mutation = dict(self.COMMENT_READ, query='mutation NativeResolve')
        # A list reload's query, with its fragment after it, is a read.
        reload = dict(self.THREAD_READ, query='\nquery NativePullRequests', variables=dict(query='is:pr'))
        resolved = dict(self.COMMENT_READ, variables=dict(id='PRRT_eight_done', after=None))
        cases = (
            ([], 'did not read #8'),
            # A read from before the scene, by another account, does not count.
            ([dict(self.THREAD_READ, account='fixture-two'), self.COMMENT_READ], 'did not read #8'),
            ([dict(self.THREAD_READ, variables=dict(owner='fixture-org', repo='native-demo', number=7, after=None)),
                self.COMMENT_READ], 'did not read #8'),
            ([self.THREAD_READ], 'comments other than'),
            ([self.THREAD_READ, self.COMMENT_READ, resolved], 'comments other than'),
            ([self.THREAD_READ, self.COMMENT_READ, write], 'wrote'),
            ([self.THREAD_READ, self.COMMENT_READ, reload, mutation], 'GraphQL mutation'),
            ([self.THREAD_READ, self.COMMENT_READ, reload, dict(mutation, query='mutation NativeReply',
                variables=None)], 'GraphQL mutation'),
        )
        for requests, message in cases:
            with self.subTest(requests=requests):
                _, _, raised, restored = self.run_address_comments(requests)
                self.assertIsInstance(raised, RuntimeError)
                self.assertIn(message, str(raised))
                self.assertTrue(restored)

    def test_list_reloads_and_thread_reads_are_queries(self):
        reload = dict(self.THREAD_READ, query='\nquery NativePullRequests', variables=dict(query='is:pr'))
        _, _, raised, _ = self.run_address_comments([self.THREAD_READ, self.COMMENT_READ, reload])
        self.assertIsNone(raised)
        self.assertEqual(desktop.graphql_operation(dict(query='mutation NativeReply')), 'mutation')

    def test_the_fixture_answers_8_with_its_own_thread_and_logs_the_variables(self):
        backend = desktop.github_backend
        api = backend.GitHubBackend(accounts=('fixture-one',))
        query = 'query NativeAddressThreads($owner:String!) {x}'
        status, value, _ = api.respond('fixture-one', 'POST', '/graphql',
            dict(query=query, variables=dict(owner='fixture-org', repo='native-demo', number=8, after=None)))
        self.assertEqual(status, 200)
        self.assertEqual(value['data']['repository']['pullRequest']['headRefOid'], backend.SHA)
        nodes = value['data']['repository']['pullRequest']['reviewThreads']['nodes']
        self.assertEqual([(node['id'], node['isResolved'], node['path']) for node in nodes],
            [('PRRT_eight_done', True, 'src/pagination.rs'), ('PRRT_eight', False, 'src/pagination.rs')])
        status, value, _ = api.respond('fixture-one', 'POST', '/graphql',
            dict(query=query, variables=dict(owner='fixture-org', repo='native-demo', number=7, after=None)))
        self.assertNotIn('pagination', json.dumps(value))
        status, value, _ = api.respond('fixture-one', 'POST', '/graphql',
            dict(query='query NativeAddressThreadComments($id:ID!) {x}', variables=dict(id='PRRT_eight', after=None)))
        node = value['data']['node']
        self.assertEqual((node['id'], node['isResolved']), ('PRRT_eight', False))
        self.assertEqual(node['pullRequest']['number'], 8)
        self.assertEqual(node['pullRequest']['headRefOid'], backend.SHA)
        self.assertEqual(node['comments']['nodes'][0]['body'], backend.ADDRESS_COMMENT)

    def test_a_failed_address_comments_drive_still_restores_the_configuration(self):
        failure = RuntimeError('menu did not open')
        _, check, raised, restored = self.run_address_comments(failure=failure)
        self.assertIs(raised, failure)
        self.assertTrue(restored)
        check.assert_not_called()

    def test_activity_requires_exact_deltas_and_does_not_reset_existing_totals(self):
        before = dict(tabsOpened=12, prsViewed=30, prsReviewed=4)
        backend = Mock()
        backend.query.return_value = dict(tabsOpened=17, prsViewed=32, prsReviewed=5)
        desktop.require_activity(backend, before, dict(tabsOpened=5, prsViewed=2, prsReviewed=1))
        backend.query.assert_called_once_with("buddyStats:get")
        for incorrect in (dict(tabsOpened=16, prsViewed=32, prsReviewed=5),
                dict(tabsOpened=18, prsViewed=32, prsReviewed=5), {}):
            backend.query.return_value = incorrect
            with self.assertRaisesRegex(RuntimeError, "differs from explicit opens"):
                desktop.require_activity(backend, before, dict(tabsOpened=5, prsViewed=2, prsReviewed=1))

    def test_activity_with_launches_requires_one_closed_session_each(self):
        before = dict(tabsOpened=12, appLaunches=7, totalUptimeMs=5000)
        backend = Mock()
        backend.query.return_value = dict(tabsOpened=14, appLaunches=9, totalUptimeMs=9000)
        desktop.require_activity(backend, before, dict(tabsOpened=2), launches=2)
        for incorrect in (dict(tabsOpened=14, appLaunches=8, totalUptimeMs=9000),
                dict(tabsOpened=14, appLaunches=9, totalUptimeMs=5000),
                dict(tabsOpened=14, appLaunches=9, totalUptimeMs=9000, lastSessionStart=1)):
            backend.query.return_value = incorrect
            with self.subTest(after=incorrect), self.assertRaisesRegex(RuntimeError, "Native sessions differ"):
                desktop.require_activity(backend, before, dict(tabsOpened=2), launches=2)

    def test_recorded_browser_needs_one_complete_mixed_contrast_layout(self):
        fixture = json.loads(Path(__file__).with_name('fixtures').joinpath('browser-mixed-contrast.json').read_text(encoding='utf-8'))
        calls = []
        def recognize(*args, **kwargs):
            calls.append(args)
            if args[0] == 'ffmpeg': return ''
            mode = int(args[args.index('--psm') + 1])
            if str(args[1]).endswith('.ocr-scale3-inverted.png'):
                return fixture['invertedComplete'] if mode == 6 else fixture['original'][0]
            offset = 3 if str(args[1]).endswith('.ocr-scale3.png') else 0
            return fixture['original'][offset + (11, 3, 6).index(mode)]
        with TemporaryDirectory() as temporary, patch.object(desktop.settings, 'run', side_effect=recognize):
            image = Path(temporary) / 'blocked.png'
            image.write_bytes(b'untouched original')
            desktop.check(image, 'PROBE PAGE', 'Downloads are blocked', 'Bookmarks', 'Buddy Probe')
            self.assertEqual(image.read_bytes(), b'untouched original')
            self.assertIn('probe page', image.with_suffix('.ocr.txt').read_text(encoding='utf-8'))
        self.assertIn('scale=iw*3:ih*3:flags=neighbor,format=gray,negate', [a[a.index('-vf')+1] for a in calls if a[0]=='ffmpeg'])

    def test_inverted_layout_cannot_hide_forbidden_account_data(self):
        def recognize(*args, **kwargs):
            if args[0] == 'ffmpeg': return ''
            return 'First private Second private' if str(args[1]).endswith('.ocr-scale3-inverted.png') else 'missing'
        with TemporaryDirectory() as temporary, patch.object(desktop.settings, 'run', side_effect=recognize):
            with self.assertRaisesRegex(RuntimeError, 'Another account'):
                desktop.check(Path(temporary) / 'mixed.png', 'First private', absent=('Second private',))

    def test_recorded_ubuntu_page_keeps_its_title_and_page_in_one_layout(self):
        fixture = json.loads(Path(__file__).with_name('fixtures').joinpath('browser-mixed-contrast.json').read_text(encoding='utf-8'))['ubuntu']
        def recognize(*args, **kwargs):
            if args[0] == 'ffmpeg': return ''
            mode = int(args[args.index('--psm') + 1])
            if str(args[1]).endswith('.ocr-scale3-inverted.png'):
                return fixture['invertedComplete'] if mode == 11 else fixture['original'][0]
            offset = 3 if str(args[1]).endswith('.ocr-scale3.png') else 0
            return fixture['original'][offset + (11, 3, 6).index(mode)]
        with TemporaryDirectory() as temporary, patch.object(desktop.settings, 'run', side_effect=recognize):
            desktop.check(Path(temporary) / 'page.png', 'FIXTURE PAGE', 'Visit 1', 'Buddy Fixture OK')

    def browser_footer_fixture(self):
        return json.loads(Path(__file__).with_name('fixtures').joinpath('browser-status-footer.json').read_text(encoding='utf-8'))

    @patch.object(desktop.sys, 'platform', 'win32')
    def test_actual_windows_browser_capture_uses_strict_smooth_footer_measurement(self):
        evidence = json.loads(Path(__file__).with_name('fixtures').joinpath(
            'browser-windows-footer-counts.json').read_text(encoding='utf-8'))
        for missing in (False, True):
            with self.subTest(missing=missing), TemporaryDirectory() as temporary:
                image = Path(temporary) / 'page-dark.png'
                header = b'\x89PNG\r\n\x1a\n' + b'\0' * 8
                image.write_bytes(header + struct.pack('>II', evidence['width'], evidence['height']))
                original = image.read_bytes()
                crops = []
                def run(*args, **kwargs):
                    self.assertEqual(args[0], 'ffmpeg')
                    width, height = struct.unpack('>II', Path(args[args.index('-i') + 1]).read_bytes()[16:24])
                    filters = args[args.index('-vf') + 1]
                    if filters.startswith('crop='):
                        crops.append(filters)
                        height = int(filters.split(':')[1])
                    else:
                        scale = 2 if 'iw*2' in filters else 3
                        width *= scale
                        height *= scale
                    Path(args[-1]).write_bytes(header + struct.pack('>II', width, height))
                    return ''
                def recognize(path, mode):
                    words = evidence['layouts'].get(path.with_suffix(f'.footer-ocr-{mode}.json').name, [])
                    return [word for word in words if not desktop.settings.ocr.normalize(word['text']).endswith('jobs')] if missing else words
                with patch.object(desktop.settings, 'run', side_effect=run), \
                        patch.object(desktop.settings.ocr, 'recognize', side_effect=recognize), \
                        patch.object(desktop.settings.ocr, 'recognize_windows', return_value=[]):
                    if missing:
                        with self.assertRaisesRegex(RuntimeError, 'no unique native status footer'):
                            list(desktop.browser_analysis(image))
                        self.assertEqual(crops, [])
                    else:
                        list(desktop.browser_analysis(image))
                        self.assertEqual(crops, ['crop=iw:753:0:0:exact=1'])
                self.assertEqual(image.read_bytes(), original)

    @patch.object(desktop.sys, 'platform', 'win32')
    def test_windows_footer_fallback_does_not_hide_ambiguity_or_tool_failures(self):
        for error in (desktop.settings.ocr.AmbiguousLabel('competing footer labels'),
                subprocess.CalledProcessError(1, ['tesseract'])):
            with self.subTest(error=type(error).__name__), \
                    patch.object(desktop.settings.ocr, 'status_content_image', side_effect=error) as status, \
                    patch.object(desktop.settings.ocr, 'analysis_images') as analysis:
                with self.assertRaises(type(error)):
                    list(desktop.browser_analysis(Path('owned.png')))
                status.assert_called_once()
                analysis.assert_not_called()

    def replay_browser_footer(self, temporary, *, missing_page=False, missing_footer=False):
        fixture = self.browser_footer_fixture()
        image = Path(temporary) / 'blocked-dark.png'
        image.write_bytes(b'\x89PNG\r\n\x1a\n' + b'\0' * 8 + struct.pack('>II', fixture['width'], fixture['height']))
        crops = []
        def run(*args, **kwargs):
            if args[0] == 'ffmpeg':
                source = Path(args[args.index('-i') + 1])
                width, height = struct.unpack('>II', source.read_bytes()[16:24])
                filters = args[args.index('-vf') + 1]
                if filters.startswith('crop='):
                    crops.append(filters)
                    height = int(filters.split(':')[1])
                else:
                    width *= 3; height *= 3
                Path(args[-1]).write_bytes(b'\x89PNG\r\n\x1a\n' + b'\0' * 8 + struct.pack('>II', width, height))
                return ''
            name, mode = Path(args[1]).name, int(args[args.index('--psm') + 1])
            if '.browser-ocr' in name:
                text = next((attempt['text'] for attempt in fixture['scoped'] if attempt['image'] == name and attempt['mode'] == mode), '')
                return text.replace('PROBE PAGE', '') if missing_page else text
            offset = 6 if 'inverted' in name else 3 if 'scale3' in name else 0
            return fixture['original'][offset + (11, 3, 6).index(mode)]
        def recognize(path, mode):
            if missing_footer: return []
            return next((layout['words'] for layout in fixture['footerLayouts'] if layout['image'] == path.name and layout['mode'] == mode), [])
        return image, crops, run, recognize

    @patch.object(desktop.sys, "platform", "win32")
    def test_real_windows_browser_capture_needs_footer_excluded_from_one_layout(self):
        with TemporaryDirectory() as temporary:
            image, crops, run, recognize = self.replay_browser_footer(temporary)
            original = image.read_bytes()
            with patch.object(desktop.settings, 'run', side_effect=run), patch.object(desktop.settings.ocr, 'recognize', side_effect=recognize):
                with self.assertRaisesRegex(RuntimeError, 'one OCR layout'):
                    desktop.check(image, 'PROBE PAGE', 'Downloads are blocked', 'Bookmarks', 'Buddy Probe')
                desktop.check(image, 'PROBE PAGE', 'Downloads are blocked', 'Bookmarks', 'Buddy Probe', browser=True)
            self.assertEqual(crops, ['crop=iw:759:0:0:exact=1'])
            self.assertEqual(image.read_bytes(), original)
            self.assertNotIn('schedules', image.with_suffix('.ocr.txt').read_text())

    @patch.object(desktop.sys, "platform", "win32")
    def test_browser_footer_scope_cannot_supply_missing_page_text(self):
        with TemporaryDirectory() as temporary:
            image, _, run, recognize = self.replay_browser_footer(temporary, missing_page=True)
            with patch.object(desktop.settings, 'run', side_effect=run), patch.object(desktop.settings.ocr, 'recognize', side_effect=recognize):
                with self.assertRaisesRegex(RuntimeError, 'one OCR layout'):
                    desktop.check(image, 'PROBE PAGE', 'Downloads are blocked', 'Bookmarks', 'Buddy Probe', browser=True)

    @patch.object(desktop.sys, "platform", "win32")
    def test_browser_scope_requires_a_visible_footer_and_propagates_ambiguity(self):
        with TemporaryDirectory() as temporary:
            image, _, run, recognize = self.replay_browser_footer(temporary, missing_footer=True)
            with patch.object(desktop.settings, 'run', side_effect=run), \
                    patch.object(desktop.settings.ocr, 'recognize', side_effect=recognize), \
                    patch.object(desktop.settings.ocr, 'recognize_windows', return_value=[]):
                with self.assertRaisesRegex(RuntimeError, 'no unique native status footer'):
                    desktop.check(image, 'PROBE PAGE', browser=True)
            with patch.object(desktop.settings.ocr, 'recognize', side_effect=desktop.settings.ocr.AmbiguousLabel('competing footer')) as recognize:
                with self.assertRaises(desktop.settings.ocr.AmbiguousLabel):
                    desktop.check(image, 'PROBE PAGE', browser=True)
                self.assertEqual(recognize.call_count, 1)

    @patch.object(desktop.sys, "platform", "win32")
    def test_windows_browser_footer_falls_back_to_winrt_when_tesseract_misses_dark_footer(self):
        winrt_footer = [
            dict(text="PRs", left=39, top=765, width=20, height=12, line="1"),
            dict(text="schedules", left=144, top=765, width=60, height=12, line="1"),
            dict(text="jobs", left=238, top=765, width=23, height=12, line="1"),
        ]
        with TemporaryDirectory() as temporary:
            image, crops, run, recognize = self.replay_browser_footer(temporary, missing_footer=True)
            with patch.object(desktop.settings, 'run', side_effect=run), \
                    patch.object(desktop.settings.ocr, 'recognize', side_effect=recognize), \
                    patch.object(desktop.settings.ocr, 'recognize_windows', return_value=winrt_footer) as native:
                list(desktop.browser_analysis(image))
            native.assert_called_once_with(image)
            self.assertEqual(crops, ['crop=iw:759:0:0:exact=1'])
            self.assertEqual(json.loads(image.with_suffix('.footer-ocr-win32.json').read_text()), winrt_footer)

    def test_unix_browser_footer_falls_back_to_gamma_negation_for_dark_footer(self):
        # Scaled 3x footer coordinates (765 * 3 = 2295, height 12 * 3 = 36) -> bottom = int((2295 - 18) / 3) = 759.
        gamma_footer = [
            dict(text="PRs", left=117, top=2295, width=60, height=36, line="1"),
            dict(text="schedules", left=432, top=2295, width=180, height=36, line="1"),
            dict(text="jobs", left=714, top=2295, width=69, height=36, line="1"),
        ]
        for platform in ("linux", "darwin"):
            with self.subTest(platform=platform), TemporaryDirectory() as temporary:
                image, crops, run, _ = self.replay_browser_footer(temporary, missing_footer=True)
                def recognize(path, mode):
                    return gamma_footer if path.name.endswith('.footer-gamma.png') and mode == 3 else []
                with patch.object(desktop.sys, "platform", platform), \
                        patch.object(desktop.settings, 'run', side_effect=run), \
                        patch.object(desktop.settings.ocr, 'recognize', side_effect=recognize):
                    candidates = list(desktop.browser_analysis(image))
                self.assertEqual(crops, ['crop=iw:759:0:0:exact=1'])
                self.assertEqual(candidates[-1].name, 'blocked-dark.browser-ocr.ocr-scale3-inverted-gamma.png')
                self.assertEqual(json.loads(image.with_suffix('.footer-gamma.footer-ocr-3.json').read_text()), gamma_footer)

    def test_unix_gamma_footer_fallback_propagates_ambiguity_and_tool_failures(self):
        for platform in ("linux", "darwin"):
            for error in (desktop.settings.ocr.AmbiguousLabel('competing footer'),
                    subprocess.CalledProcessError(1, ['tesseract'])):
                with self.subTest(platform=platform, error=type(error).__name__), \
                        patch.object(desktop.sys, "platform", platform), \
                        patch.object(desktop.settings.ocr, 'status_content_image', side_effect=error), \
                        patch.object(desktop.settings, 'run') as run:
                    with self.assertRaises(type(error)):
                        list(desktop.browser_analysis(Path('owned.png')))
                    run.assert_not_called()
            with self.subTest(platform=platform, case="gamma_ambiguous"), TemporaryDirectory() as temporary:
                image, crops, run, _ = self.replay_browser_footer(temporary, missing_footer=True)
                calls = []
                def recognize(path, mode):
                    if path.name.endswith('.footer-gamma.png'):
                        calls.append(mode)
                        raise desktop.settings.ocr.AmbiguousLabel('competing gamma footer')
                    return []
                with patch.object(desktop.sys, "platform", platform), \
                        patch.object(desktop.settings, 'run', side_effect=run), \
                        patch.object(desktop.settings.ocr, 'recognize', side_effect=recognize):
                    with self.assertRaises(desktop.settings.ocr.AmbiguousLabel):
                        list(desktop.browser_analysis(image))
                self.assertEqual(calls, [11])
                self.assertEqual(crops, [])

    def refresh_fixture(self):
        return json.loads(Path(__file__).with_name('fixtures').joinpath('github-refresh-acknowledgement.json').read_text())

    def review_actions(self):
        class Captured(Exception):
            pass
        driver = Mock()
        driver.drive.side_effect = Captured
        with TemporaryDirectory() as temporary, \
                patch.object(desktop, 'installed_binary', return_value={}), \
                patch.object(desktop, 'mutate'), \
                patch.object(desktop.settings, 'Driver', return_value=driver):
            with self.assertRaises(Captured):
                desktop.qualify(Path('owned-buddy'), Path(temporary) / 'profile', 'macos', 'fixture', Mock(), Mock())
        return driver.drive.call_args.args[1]

    def review_refresh_action(self):
        return self.review_actions()[-1]

    def test_actual_mode_clicks_select_sidebar_when_current_heading_repeats_the_label(self):
        words = json.loads(Path(__file__).with_name('fixtures').joinpath('github-pr-mode-sidebar.json').read_text())['words']
        minimal = [word for word in words if word['text'] in ('File', 'View', 'Help', 'Dashboard', 'Back', 'My', 'PRs')
            and word['top'] < 300]
        with self.assertRaises(desktop.settings.ocr.AmbiguousLabel):
            desktop.settings.ocr.locate_label(minimal, 'My PRs', content=True)
        actions = [action for action in self.review_actions() if action[1:] == ('My PRs',)]
        self.assertEqual(len(actions), 2)
        for action in actions:
            with patch.object(desktop.settings.ocr.sys, 'platform', 'linux'), \
                    patch.object(desktop.settings.ocr, 'recognize', return_value=words):
                target = desktop.settings.ocr.locate_image(Path('captured.png'), action[1],
                    content=action[0] == 'content', sidebar=action[0] == 'sidebar') if action[0] == 'sidebar' else \
                    desktop.settings.ocr.locate_label(words, action[1], content=action[0] == 'content')
            self.assertEqual(target, dict(left=109, top=87, width=49, height=13))

    def test_sidebar_scope_uses_measured_geometry_on_each_platform_and_scale(self):
        original = json.loads(Path(__file__).with_name('fixtures').joinpath('github-pr-mode-sidebar.json').read_text())['words']
        for platform in ('linux', 'darwin', 'win32'):
            for scale in (1, 1.25, 2):
                words = [dict(word, **{key: word[key] * scale for key in ('left', 'top', 'width', 'height')}) for word in original]
                with self.subTest(platform=platform, scale=scale), \
                        patch.object(desktop.settings.ocr.sys, 'platform', platform), \
                        patch.object(desktop.settings.ocr, 'recognize', return_value=words), \
                        patch.object(desktop.settings.ocr, 'recognize_windows', return_value=words):
                    target = desktop.settings.ocr.locate_image(Path('captured.png'), 'My PRs', sidebar=True)
                    self.assertEqual(target, {key: value * scale for key, value in
                        dict(left=109, top=87, width=49, height=13).items()})

    def test_sidebar_scope_works_when_windows_ocr_omits_disabled_back(self):
        words = json.loads(Path(__file__).with_name('fixtures').joinpath('github-windows-disabled-back.json').read_text())['words']
        self.assertNotIn('Back', [word['text'] for word in words])
        target = desktop.settings.ocr.sidebar_label(words, 'Needs Review')
        self.assertEqual(target, dict(left=118, top=124, width=86, height=10))

    def test_mac_sidebar_uses_captured_chrome_bands_when_file_is_misread(self):
        fixture = json.loads(Path(__file__).with_name('fixtures').joinpath('github-macos-sidebar-chrome.json').read_text())
        words, pixels = fixture['words'], base64.b64decode(fixture['pixelsBase64'])
        ocr = desktop.settings.ocr
        with self.assertRaisesRegex(RuntimeError, 'menu row'):
            ocr.chrome_rows(words)
        target = [word for word in words if word['line'] == '11/1/1']
        boundary = next(word for word in words if word['text'] == 'Repositories')
        readable = [dict(word, text='File') if word['text'] == 'Fie' else word for word in words]
        duplicate_menu = readable + [dict(word, top=word['top']+30, line='duplicate-menu')
            for word in readable if word['text'] in ('File', 'view', 'Help')]
        cases = [
            ('captured', words, pixels, None),
            ('missing target', [word for word in words if word not in target], pixels, RuntimeError),
            ('duplicate target', words + [dict(word, top=word['top']+18, line='duplicate') for word in target], pixels, ocr.AmbiguousLabel),
            ('missing boundary', [word for word in words if word != boundary], pixels, RuntimeError),
            ('duplicate boundary', words + [dict(boundary, top=boundary['top']+35, line='duplicate')], pixels, ocr.AmbiguousLabel),
            ('invalid chrome', words, bytes(len(pixels)), RuntimeError),
            ('duplicate chrome', duplicate_menu, pixels, ocr.AmbiguousLabel),
        ]
        for name, measured, bands, error in cases:
            with self.subTest(name=name), TemporaryDirectory() as temporary:
                image = Path(temporary) / 'capture.png'
                image.write_bytes(b'\x89PNG\r\n\x1a\n' + b'\0' * 8 + struct.pack('>II', fixture['width'], fixture['height']))
                driver = object.__new__(desktop.settings.Driver)
                driver.session = 'macos'
                with patch.object(ocr.sys, 'platform', 'darwin'), \
                        patch.object(ocr, 'recognize', return_value=measured) as recognize, \
                        patch.object(ocr.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, bands)), \
                        patch.object(desktop.settings, 'record_measurement') as receipt:
                    if error:
                        with self.assertRaises(error):
                            driver.locate(Mock(), image, 'sidebar', 'Needs Review')
                        receipt.assert_not_called()
                    else:
                        self.assertEqual(driver.locate(Mock(), image, 'sidebar', 'Needs Review'),
                            dict(left=108, top=121, width=89, height=11))
                        self.assertEqual(recognize.call_count, 2)
                        self.assertTrue(all(call.args[1] == 11 for call in recognize.call_args_list))
                        self.assertEqual(receipt.call_count, 2)

    def test_mac_sidebar_measures_clear_chrome_after_all_four_modes_open_tabs(self):
        fixture = json.loads(Path(__file__).with_name('fixtures').joinpath('github-macos-crowded-tabs.json').read_text())
        ocr = desktop.settings.ocr
        with TemporaryDirectory() as temporary:
            image = Path(temporary) / 'capture.png'
            image.write_bytes(b'\x89PNG\r\n\x1a\n' + b'\0' * 8 + struct.pack('>II', fixture['width'], fixture['height']))
            crowded = base64.b64decode(fixture['strips'][0]['pixelsBase64'])
            # The occupied strip remains invalid under the unchanged band guards.
            with patch.object(ocr.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, crowded)):
                with self.assertRaisesRegex(RuntimeError, 'bands do not match'):
                    ocr.workspace_geometry(image)
            def measure(command, **kwargs):
                filters = command[command.index('-vf')+1]
                for strip in fixture['strips']:
                    prefix = f"crop={strip['width']}:{fixture['height']//3}:{strip['left']}:0:exact=1,"
                    if filters.startswith(prefix):
                        return subprocess.CompletedProcess([], 0, base64.b64decode(strip['pixelsBase64']))
                self.fail(f'No captured pixels for measurement {filters}')
            driver = object.__new__(desktop.settings.Driver)
            driver.session = 'macos'
            with patch.object(ocr.sys, 'platform', 'darwin'), \
                    patch.object(ocr, 'recognize', return_value=fixture['words']) as recognize, \
                    patch.object(ocr.subprocess, 'run', side_effect=measure), \
                    patch.object(desktop.settings, 'record_measurement') as receipt:
                self.assertEqual(driver.locate(Mock(), image, 'sidebar', 'My PRs'),
                    dict(left=109, top=86, width=48, height=13))
                self.assertEqual(recognize.call_count, 2)
                self.assertEqual(receipt.call_count, 2)

    def test_sidebar_scope_rejects_missing_or_competing_controls_and_boundaries(self):
        words = json.loads(Path(__file__).with_name('fixtures').joinpath('github-pr-mode-sidebar.json').read_text())['words']
        target_words = [word for word in words if word['line'] == '9/1/1']
        # Keep the workspace title and page heading. Neither may stand in for
        # a missing sidebar control, even though the visible text is identical.
        without_target = [word for word in words if word not in target_words]
        with self.assertRaises(RuntimeError):
            desktop.settings.ocr.sidebar_label(without_target, 'My PRs')
        duplicates = [dict(word, line='duplicate-sidebar', top=word['top'] + 20) for word in target_words]
        with self.assertRaises(desktop.settings.ocr.AmbiguousLabel):
            desktop.settings.ocr.sidebar_label(words + duplicates, 'My PRs')
        with self.assertRaises(RuntimeError):
            desktop.settings.ocr.sidebar_label([word for word in words if word['text'] != 'Repositories'], 'My PRs')
        anchor = next(word for word in words if word['text'] == 'Repositories')
        with self.assertRaises(desktop.settings.ocr.AmbiguousLabel):
            desktop.settings.ocr.sidebar_label(words + [dict(anchor, line='duplicate-boundary', top=anchor['top']+35)], 'My PRs')

    def test_sidebar_scope_uses_collapsed_pr_header_when_repositories_is_hidden(self):
        # Put the sidebar "GitHub" heading on the same row as the workspace tab bar (top=36)
        # so content_words strips it, proving collapsed PR lookup needs no "GitHub" anchor.
        collapsed = [
            dict(text='File', left=10, top=8, width=24, height=12, line='m'),
            dict(text='Edit', left=42, top=8, width=24, height=12, line='m'),
            dict(text='View', left=74, top=8, width=28, height=12, line='m'),
            dict(text='Help', left=110, top=8, width=28, height=12, line='m'),
            dict(text='GitHub', left=60, top=36, width=44, height=12, line='t'),
            dict(text='Dashboard', left=280, top=36, width=64, height=12, line='t'),
            dict(text='My', left=72, top=120, width=18, height=12, line='s1'),
            dict(text='PRs', left=94, top=120, width=22, height=12, line='s1'),
            dict(text='Needs', left=72, top=152, width=36, height=12, line='s2'),
            dict(text='Review', left=112, top=152, width=42, height=12, line='s2'),
            dict(text='Needs', left=280, top=80, width=38, height=14, line='h1'),
            dict(text='Review', left=322, top=80, width=44, height=14, line='h1'),
            dict(text='Filters', left=920, top=80, width=38, height=12, line='h2'),
            dict(text='&', left=962, top=80, width=10, height=12, line='h2'),
            dict(text='navigation', left=976, top=80, width=60, height=12, line='h2'),
        ]
        target = desktop.settings.ocr.sidebar_label(collapsed, 'Needs Review')
        self.assertEqual((target['left'], target['top']), (72, 152))
        my_prs = desktop.settings.ocr.sidebar_label(collapsed, 'My PRs')
        self.assertEqual((my_prs['left'], my_prs['top']), (72, 120))

    def test_windows_driver_passes_the_explicit_sidebar_action_to_its_owned_input_helper(self):
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            driver = object.__new__(desktop.settings.Driver)
            driver.session, driver.profile = 'windows', root
            driver.config, driver.executable, driver.checkout = root/'config.json', root/'owned.exe', root
            driver.large_size, driver.backend = (1200, 820), Mock(url='http://127.0.0.1:9')
            with patch.object(desktop.settings, 'run') as execute:
                driver.drive('sidebar', [('sidebar', 'My PRs')])
            args = execute.call_args.args
            self.assertIn('sidebar64:' + desktop.settings.b64('My PRs'),
                args[args.index('-Actions')+1].split(','))

    def test_mac_sidebar_click_keeps_two_fresh_stable_measurements(self):
        words = json.loads(Path(__file__).with_name('fixtures').joinpath('github-pr-mode-sidebar.json').read_text())['words']
        driver = object.__new__(desktop.settings.Driver)
        driver.session = 'macos'
        with TemporaryDirectory() as temporary, \
                patch.object(desktop.settings.ocr.sys, 'platform', 'darwin'), \
                patch.object(desktop.settings.ocr, 'recognize', return_value=words) as recognize, \
                patch.object(desktop.settings, 'record_measurement') as receipt:
            target = driver.locate(Mock(), Path(temporary)/'capture.png', 'sidebar', 'My PRs')
            self.assertEqual(target, dict(left=109, top=87, width=49, height=13))
            self.assertEqual(recognize.call_count, 2)
            self.assertEqual(receipt.call_count, 2)
            self.assertTrue(all(call.kwargs['scope']['sidebar'] for call in receipt.call_args_list))

    def select_refresh(self, words, action):
        return desktop.settings.ocr.locate_label(words, action[1],
            content=action[0] == 'content', between=action[2:] if action[0] == 'between' else None)

    def test_recorded_refresh_guard_alternates_between_static_prose_and_toolbar(self):
        fixture = self.refresh_fixture()
        targets = [desktop.settings.ocr.locate_label(fixture['wordLayouts'][frame['layout']], 'Refresh', content=True)
            for frame in fixture['layouts']['original']]
        self.assertEqual(targets, [frame['target'] for frame in fixture['layouts']['original']])
        self.assertTrue(all(not desktop.settings.stable(a, b) for a, b in zip(targets, targets[1:])))
        for diff in fixture['differences']:
            self.assertEqual(diff['changedPixels']['toolbarRefresh'], 0)
            self.assertEqual(diff['changedPixels']['acknowledgementRefresh'], 0)
            self.assertEqual(diff['otherPixels'], 0)

    def test_actual_review_flow_selects_the_toolbar_in_one_layout_per_capture(self):
        fixture, action = self.refresh_fixture(), self.review_refresh_action()
        selected = []
        for original, scoped in zip(fixture['layouts']['original'], fixture['layouts']['scoped']):
            for frame in (original, scoped):
                try:
                    target = self.select_refresh(fixture['wordLayouts'][frame['layout']], action)
                    break
                except desktop.settings.ocr.AmbiguousLabel:
                    raise
                except RuntimeError:
                    continue
            else:
                self.fail('No single captured layout identifies the toolbar Refresh')
            self.assertEqual(target, scoped['target'])
            selected.append(target)
        self.assertTrue(desktop.settings.stable(*selected))

    def test_acknowledgement_prose_cannot_substitute_for_a_missing_toolbar_button(self):
        fixture = self.refresh_fixture()
        words = fixture['wordLayouts'][fixture['layouts']['original'][0]['layout']]
        with self.assertRaises(RuntimeError):
            self.select_refresh(words, self.review_refresh_action())

    def test_refresh_requires_both_visible_toolbar_boundaries(self):
        fixture = self.refresh_fixture()
        words = fixture['wordLayouts'][fixture['layouts']['scoped'][0]['layout']]
        action = self.review_refresh_action()
        for missing in ('filter', 'conversation'):
            subset = [word for word in words if missing not in desktop.settings.ocr.normalize(word['text'])]
            with self.assertRaises(RuntimeError):
                self.select_refresh(subset, action)

    def review_fixture(self):
        return json.loads(Path(__file__).with_name('fixtures').joinpath('review-result-wrapped-words.json').read_text(encoding='utf-8'))

    def test_actual_flat_review_ocr_cannot_qualify_the_wrapped_notice(self):
        fixture = self.review_fixture()
        with TemporaryDirectory() as temporary, patch.object(desktop.settings, 'run', return_value=fixture['rawTesseractText']):
            with self.assertRaisesRegex(RuntimeError, 'one OCR layout'):
                desktop.check(Path(temporary) / 'review.png', 'Captured review', 'Freshness has not been checked')

    def test_actual_review_word_positions_qualify_the_complete_detail_column(self):
        fixture = self.review_fixture()
        with TemporaryDirectory() as temporary, patch.object(desktop.settings.ocr, 'recognize', return_value=fixture['words']) as recognize:
            image = Path(temporary) / 'review.png'
            image.write_bytes(b'untouched original')
            desktop.check_column(image, 'Captured review', 'Captured review', 'Freshness has not been checked')
            self.assertEqual(recognize.call_count, 1)
            self.assertEqual(image.read_bytes(), b'untouched original')
            text = image.with_suffix('.column-ocr.txt').read_text(encoding='utf-8')
            self.assertIn('Freshness has not been checked', text)

    def test_other_column_cannot_supply_a_missing_notice_word(self):
        words = [word for word in self.review_fixture()['words']
                 if not (word['left'] >= 330 and word['text'] == 'not')]
        words.append(dict(text='not', left=80, top=485, width=18, height=9, line='neighbor'))
        with TemporaryDirectory() as temporary, patch.object(desktop.settings.ocr, 'recognize', return_value=words), \
                patch.object(desktop.settings, 'run', return_value=''):
            with self.assertRaisesRegex(RuntimeError, 'one OCR column layout'):
                desktop.check_column(Path(temporary) / 'review.png', 'Captured review', 'Captured review', 'Freshness has not been checked')

    def test_column_markers_from_separate_layouts_cannot_be_combined(self):
        words = self.review_fixture()['words']
        def recognize(_image, mode):
            omitted = {'not', 'been', 'checked'} if mode == 11 else {'Freshness', 'has'}
            return [word for word in words if not (word['left'] >= 330 and word['text'] in omitted)]
        with TemporaryDirectory() as temporary, patch.object(desktop.settings.ocr, 'recognize', side_effect=recognize), \
                patch.object(desktop.settings, 'run', return_value=''):
            with self.assertRaisesRegex(RuntimeError, 'one OCR column layout'):
                desktop.check_column(Path(temporary) / 'review.png', 'Captured review', 'Captured review', 'Freshness has not been checked')

    def test_competing_detail_column_anchor_is_not_retried_away(self):
        words = self.review_fixture()['words'] + [
            dict(text='Captured', left=340, top=600, width=53, height=13, line='other'),
            dict(text='review:', left=398, top=600, width=40, height=10, line='other'),
            dict(text='another', left=442, top=600, width=50, height=10, line='other')]
        with TemporaryDirectory() as temporary, patch.object(desktop.settings.ocr, 'recognize', return_value=words) as recognize:
            with self.assertRaises(desktop.settings.ocr.AmbiguousLabel):
                desktop.check_column(Path(temporary) / 'review.png', 'Captured review', 'Freshness has not been checked')
            self.assertEqual(recognize.call_count, 1)

    def test_column_engine_failure_remains_the_primary_failure(self):
        with TemporaryDirectory() as temporary, patch.object(desktop.settings.ocr, 'recognize', side_effect=RuntimeError('OCR engine failed')) as recognize:
            with self.assertRaisesRegex(RuntimeError, 'OCR engine failed'):
                desktop.check_column(Path(temporary) / 'review.png', 'Captured review', 'Freshness has not been checked')
            self.assertEqual(recognize.call_count, 1)

    def test_small_glyphs_use_an_analysis_copy_without_changing_the_original(self):
        calls = []

        def recognize(*arguments, **_kwargs):
            calls.append(arguments)
            if arguments[0] == "ffmpeg":
                return ""
            return ("src/navigation.rs native navigation Patch unavailable" if
                str(arguments[1]).endswith(".ocr-scale3.png") else "stc/navigation.s native navigation Patch unavailable")

        with TemporaryDirectory() as temporary, patch.object(desktop.settings, "run", side_effect=recognize):
            image = Path(temporary) / "diff.png"
            image.write_bytes(b"untouched original")
            desktop.check(image, "navigation.rs", "native navigation", "Patch unavailable")
            self.assertEqual(image.read_bytes(), b"untouched original")
            self.assertIn("src/navigation.rs", image.with_suffix(".ocr.txt").read_text(encoding="utf-8"))
        scalers = [call for call in calls if call[0] == "ffmpeg"]
        self.assertEqual(len(scalers), 1)
        self.assertIn("scale=iw*3:ih*3:flags=neighbor", scalers[0])
        self.assertEqual(len([call for call in calls if call[0] == "tesseract"]), 4)

    def test_partial_ocr_result_cannot_hide_an_account_leak(self):
        with TemporaryDirectory() as temporary, patch.object(desktop.settings, "run", return_value="Second private") as recognize:
            with self.assertRaisesRegex(RuntimeError, "Another account"):
                desktop.check(Path(temporary) / "github.png", "First private", absent=("Second private",))
            self.assertEqual(recognize.call_count, 1)

    def test_analysis_tool_errors_are_not_retried_or_replaced(self):
        def recognize(*arguments, **_kwargs):
            if arguments[0] == "ffmpeg":
                raise RuntimeError("Analysis tool failed")
            return "missing visible content"
        with TemporaryDirectory() as temporary, patch.object(desktop.settings, "run", side_effect=recognize):
            with self.assertRaisesRegex(RuntimeError, "Analysis tool failed"):
                desktop.check(Path(temporary) / "github.png", "First private")

    def test_diff_markers_must_match_exactly_in_one_native_ocr_layout(self):
        outputs = {
            11: "stc/navigation.s native navigation Patch unavailable",
            3: "src/navigationrs native navigation Patch unavailable",
            6: "src/navigation.rs native navigation Patch unavailable",
        }
        modes = []

        def recognize(*arguments, **kwargs):
            mode = int(arguments[arguments.index("--psm") + 1])
            modes.append(mode)
            self.assertEqual(kwargs.get("encoding"), "utf-8")
            return outputs[mode]

        with TemporaryDirectory() as temporary, patch.object(desktop.settings, "run", side_effect=recognize):
            image = Path(temporary) / "diff.png"
            desktop.check(image, "navigation.rs", "native navigation", "Patch unavailable")
            self.assertIn("src/navigation.rs", image.with_suffix(".ocr.txt").read_text(encoding="utf-8"))
        self.assertEqual(modes, [11, 3, 6])

    def test_partial_markers_from_different_layouts_cannot_be_combined(self):
        outputs = {11: "navigation.rs", 3: "native navigation", 6: "Patch unavailable"}
        def recognize(*args, **_kwargs):
            return "" if args[0] == "ffmpeg" else outputs[int(args[args.index("--psm") + 1])]
        with TemporaryDirectory() as temporary, patch.object(desktop.settings, "run", side_effect=recognize):
            with self.assertRaises(RuntimeError):
                desktop.check(Path(temporary) / "diff.png", "navigation.rs", "native navigation", "Patch unavailable")

    def test_cross_account_data_cannot_be_retried_away_by_another_ocr_layout(self):
        with TemporaryDirectory() as temporary, patch.object(desktop.settings, "run", return_value="First private Second private") as recognize:
            with self.assertRaisesRegex(RuntimeError, "Another account"):
                desktop.check(Path(temporary) / "github.png", "First private", absent=("Second private",))
            self.assertEqual(recognize.call_count, 1)

    def test_ocr_engine_failure_is_not_treated_as_missing_text(self):
        with TemporaryDirectory() as temporary, patch.object(desktop.settings, "run", side_effect=RuntimeError("OCR engine failed")) as recognize:
            with self.assertRaisesRegex(RuntimeError, "OCR engine failed"):
                desktop.check(Path(temporary) / "github.png", "First private")
            self.assertEqual(recognize.call_count, 1)

    def test_utf8_ocr_receipts_are_read_independently_of_the_windows_code_page(self):
        read_text = Path.read_text

        def windows_default(path, *args, **kwargs):
            kwargs.setdefault("encoding", "cp1252")
            return read_text(path, *args, **kwargs)

        with TemporaryDirectory() as temporary:
            image = Path(temporary) / "github.png"
            with patch.object(desktop.settings, "run", return_value="First private List \u201d"), patch.object(
                Path, "read_text", autospec=True, side_effect=windows_default
            ):
                desktop.check(image, "First private", "List")
            self.assertEqual(image.with_suffix(".ocr.txt").read_text(encoding="utf-8"), "first private list \u201d")

    def test_failed_navigation_preserves_the_observed_requests(self):
        requests = self.detail_requests()
        with TemporaryDirectory() as temporary:
            output = Path(temporary)
            desktop.preserve_failed_requests(output, requests, RuntimeError("original navigation failure"))
            self.assertEqual(json.loads((output / "requests.json").read_text()), requests)

    def test_diagnostic_write_failure_does_not_replace_the_original_failure(self):
        output = Mock()
        output.__truediv__ = Mock(return_value=Mock(write_text=Mock(side_effect=OSError("unavailable"))))
        failure = RuntimeError("original navigation failure")
        desktop.preserve_failed_requests(output, self.detail_requests(), failure)
        self.assertEqual(str(failure), "original navigation failure")
        self.assertEqual(failure.__notes__, ["Request diagnostic failed: OSError"])

    def detail_requests(self):
        graphql = [dict(account="fixture-one", method="POST", path="/graphql", query="query " + operation)
            for operation in ("NativePullComments", "NativePullReviews", "NativePullCommits", "NativePullThreads", "NativeThreadComments")]
        rest = [dict(account="fixture-one", method="GET", path="/repos/fixture-org/native-demo" + path)
            for path in ("/pulls/7/files", "/commits/head/check-runs", "/commits/head/statuses", "/issues/7/timeline")]
        return graphql + rest

    def test_click_receipts_cannot_substitute_for_loading_the_review_tab(self):
        requests = self.detail_requests()
        desktop.verify_detail_requests(requests)
        requests = [request for request in requests if "NativePullReviews" not in request.get("query", "")]
        with self.assertRaisesRegex(RuntimeError, "NativePullReviews"):
            desktop.verify_detail_requests(requests)

    def test_another_accounts_detail_requests_do_not_qualify_the_selected_account(self):
        requests = [dict(request, account="fixture-two") for request in self.detail_requests()]
        with self.assertRaises(RuntimeError):
            desktop.verify_detail_requests(requests)

    def test_installed_version_must_match_exactly_before_accepting_its_hash(self):
        with TemporaryDirectory() as temporary:
            executable = Path(temporary) / "owned-binary"
            executable.write_bytes(b"synthetic executable")
            with patch.object(desktop.settings, "run", return_value="Buddy 0.1.13760"):
                with self.assertRaises(RuntimeError):
                    desktop.installed_binary(executable, "0.1.1376")
            with patch.object(desktop.settings, "run", return_value="Buddy 0.1.1376") as run:
                receipt = desktop.installed_binary(executable, "0.1.1376")
            run.assert_called_once_with(executable, "--version")
            self.assertEqual(receipt, dict(versionOutput="Buddy 0.1.1376",
                binarySha256=hashlib.sha256(executable.read_bytes()).hexdigest()))

    def test_route_content_is_required_without_inventing_a_visible_version_label(self):
        with TemporaryDirectory() as temporary:
            image = Path(temporary) / "github.png"
            with patch.object(desktop.settings, "run", return_value="My PRs First private"):
                desktop.check(image, "My PRs", "First private")
            with patch.object(desktop.settings, "run", return_value="My PRs Loading"):
                with self.assertRaises(RuntimeError):
                    desktop.check(image, "My PRs", "First private")
            with patch.object(desktop.settings, "run", return_value="My PRs First private Second private"):
                with self.assertRaisesRegex(RuntimeError, "Another account"):
                    desktop.check(image, "My PRs", "Second private", absent=("First private",))



# What tesseract read from pr-list-context-menu-dark.png on Ubuntu in run
# 45812387690 (psm 11; the open menu covers the end of the row title).
UBUNTU_MENU_READING = """needs review
cards
list
#8 paginated fivtre follows san
2
request al review...
fixture-orginative-demo - open - @fixture-author - feature/nay
request copilot review...
@fixture-author
open link
approve...
approve...
copy link
unbookmark native-demo
"""


# That reading with the entry native now has, in Electron's place.
MENU_READING = UBUNTU_MENU_READING.replace("request copilot review...\n",
    "request copilot review...\naddress unresolved comments\n")


class ListMenuReading(unittest.TestCase):
    def check(self, reading, *markers):
        with TemporaryDirectory() as root:
            path = Path(root) / "pr-list-context-menu-dark.png"
            with patch.object(desktop, "analysis_images", lambda image: iter([image])), \
                    patch.object(desktop.settings, "run", return_value=reading):
                desktop.check(path, *markers)

    def test_the_ubuntu_reading_of_the_open_menu_passes(self):
        self.check(MENU_READING, desktop.LIST_ROW_UNDER_MENU, *desktop.LIST_MENU)

    def test_the_whole_row_title_is_not_required_under_the_open_menu(self):
        with self.assertRaises(RuntimeError):
            self.check(MENU_READING, desktop.LIST_ROW, *desktop.LIST_MENU)

    def test_an_alternative_counts_but_a_missing_entry_still_fails(self):
        self.check("request ai review copy link", "Request AI Review|Request al Review", "Copy Link")
        with self.assertRaises(RuntimeError):
            self.check(MENU_READING.replace("copy link", ""), desktop.LIST_ROW_UNDER_MENU, *desktop.LIST_MENU)
        with self.assertRaises(RuntimeError):
            self.check(MENU_READING.replace("request al review", "request review"),
                desktop.LIST_ROW_UNDER_MENU, *desktop.LIST_MENU)

    def test_the_address_unresolved_comments_entry_is_required(self):
        with self.assertRaises(RuntimeError):
            self.check(UBUNTU_MENU_READING, desktop.LIST_ROW_UNDER_MENU, *desktop.LIST_MENU)

# What tesseract read from address-comments-dark.png on Ubuntu in run
# 46192414426 (head cde89f15): the turn had started and been added to the
# conversation, which scrolled the prompt's first line out of view.
UBUNTU_ADDRESS_READING_CDE89F15 = """© buddy file edit view help #
| i (ie 2 fixture-org / fixture-one __fixture-org / fixture-two copilot assistant ger
needs review (1
repositories | organization people teams github account model
4, mark the thread as resolved.
lu \u2018sent to copilot assistant - fixture-org/native-demo #8 - 1 unresolved
aol after addressing all threads, push the changes
and confirm the final status.
& 5 model: the model field's model - as
fixture-one - with 1 unresolved review thread
~ ars wee as context
a assistant
#8 paginated fixture follow-up sign in to the selected github account before
5 > main - updated 2026-10-15t12:00:00z pull requests: needsreview
ask a question or enter a prompt
the models offered to fixture-one could not be
checked, so this prompt uses the model field's
"""


# What tesseract read from address-comments-dark.png on Ubuntu in run
# 46198297876 (head 00b496b2): the payload held in the queued block after the
# refused sign-in, with #8's thread path in its note and in the status line.
UBUNTU_ADDRESS_READING_00B496B2 = """\u00a9 buddy file edit view help
<> dashboard x -~ github: my prs x -- github: needs review x
copilot assistant
needs review
github account
model
fixture-one
claude-sonnet-4.5
\u2018sent to copilot assistant - fixture-org/native-demo #8 - 1 unresolved
review thread (src/pagination.rs)
pull requests: needsreview
queued prompt - fixture-org/native-demo #8
#8 paginated fixture follow-up
at aaaaaaa
model: claude-sonnet-4.5 - as fixture-one \u00ab
with 1 unresolved review thread (src
ipagination.rs) as context
address the unresolved review comments on
pr #8 in fixture-orginative-demo (https:/
igithub.com/fixture-org/native-demo/pull/8).
message
ask a question or enter a prompt
"""


class AddressCommentsReading(unittest.TestCase):
    def check(self, reading):
        with TemporaryDirectory() as root:
            path = Path(root) / "address-comments-dark.png"
            with patch.object(desktop, "analysis_images", lambda image: iter([image])), \
                    patch.object(desktop.settings, "run", return_value=reading):
                desktop.check(path, "Copilot Assistant", desktop.QUEUED, desktop.ADDRESS_THREAD_PATH)

    def test_the_cde89f15_reading_without_a_queued_payload_fails(self):
        # Neither the queued block nor #8's thread path was on screen.
        with self.assertRaises(RuntimeError):
            self.check(UBUNTU_ADDRESS_READING_CDE89F15)

    def test_the_real_queued_block_reading_passes(self):
        self.check(UBUNTU_ADDRESS_READING_00B496B2)
        # Another PR's thread path does not count.
        with self.assertRaises(RuntimeError):
            self.check(UBUNTU_ADDRESS_READING_00B496B2.replace("pagination", "navigation"))
        # Nor does the conversation without the queued block.
        with self.assertRaises(RuntimeError):
            self.check(UBUNTU_ADDRESS_READING_00B496B2.replace("queued prompt", ""))

class QueuedBlockColumn(unittest.TestCase):
    """The tesseract words of the real Ubuntu capture (run 46198297876),
    replayed through the column check the scene uses."""

    @staticmethod
    def words():
        return json.loads((Path(__file__).resolve().parent / 'fixtures' / 'address-comments-queued-words.json').read_text(encoding='utf-8'))['words']

    def check(self, words):
        with TemporaryDirectory() as temporary, \
                patch.object(desktop, 'analysis_images', lambda image: iter([image])), \
                patch.object(desktop.settings.ocr, 'recognize', return_value=words):
            desktop.check_column(Path(temporary) / 'address-comments-dark.png',
                desktop.QUEUED, desktop.QUEUED, desktop.ADDRESS_THREAD_PATH)

    def test_the_real_queued_block_shows_8s_thread_path(self):
        self.check(self.words())

    def test_the_status_lines_copy_of_the_path_does_not_count(self):
        words = self.words()
        label = next(word for word in words if word['text'] == 'Queued')
        # The status line above the block still names the path.
        self.assertTrue(any('pagination' in word['text'] and word['top'] < label['top'] for word in words))
        inside = [word for word in words if not ('pagination' in word['text'] and word['top'] >= label['top'])]
        with self.assertRaisesRegex(RuntimeError, 'one OCR column layout'):
            self.check(inside)



class AIReviews(unittest.TestCase):
    """PRReviewsPanel.tsx and PRThreadsPanel.tsx in the installed scene."""
    THREAD_READ = dict(method='POST', path='/graphql', account='fixture-one', query='query NativeAiReviewThreads',
        body=None, variables=dict(owner='fixture-org', repo='native-demo', number=8, after=None))

    def run_ai_reviews(self, theme, requests=(), failure=None):
        with TemporaryDirectory() as temporary:
            output = Path(temporary)
            config = output / 'config.json'
            original = json.dumps(dict(native=dict(activeSection='dashboard'), ui={}))
            config.write_text(original)
            # A read from before the pass never counts for it.
            api = Mock(requests=[dict(self.THREAD_READ)])
            seen = dict(mutations=[])
            def drive(name, actions, record):
                seen.update(name=name, actions=actions, record=record,
                    section=json.loads(config.read_text())['native']['activeSection'])
                if failure:
                    raise failure
                api.requests.extend(requests)
                return output / name
            def mutate(_, path, arguments):
                seen['mutations'].append((path, arguments))
                return 'result-id' if path == 'copilotResults:create' else None
            with patch.object(desktop, 'check') as check, patch.object(desktop, 'mutate', side_effect=mutate):
                raised = None
                try:
                    desktop.qualify_ai_reviews(Mock(drive=drive), config, Mock(), api, theme=theme)
                except Exception as error:
                    raised = error
            restored = config.read_text() == original
        return seen, check, raised, restored

    def test_the_tab_is_opened_on_8_and_checked_in_each_theme_with_the_banner_in_dark(self):
        for theme in ('dark', 'light'):
            with self.subTest(theme=theme):
                seen, check, raised, restored = self.run_ai_reviews(theme, [self.THREAD_READ])
                self.assertIsNone(raised)
                self.assertTrue(restored)
                self.assertEqual(seen['section'], 'github')
                self.assertFalse(seen['record'])
                tab = [('sidebar', 'Needs Review'), ('wait_content', desktop.LIST_ROW), ('content', desktop.LIST_ROW),
                    ('tab', 'AI Reviews|Al Reviews'), ('wait_content', 'Latest completed'),
                    ('wait_scroll_text', 'Open review result', 'Latest completed'), ('capture', f'pr-ai-reviews-{theme}')]
                listed = check.call_args_list[0]
                self.assertEqual(listed.args[0].name, f'pr-ai-reviews-{theme}.png')
                self.assertEqual(listed.args[1:], ('AI Reviews|Al Reviews', 'Latest completed', 'deadbeefcafe', 'Open review result'))
                if theme == 'dark':
                    self.assertEqual(seen['actions'], tab + [('tab', 'Conversation'),
                        ('wait_scroll_up', 'Nudge author…'),
                        ('reveal_text', 'Open review', 'Nudge author…'), ('wait_text', 'Refresh needed'),
                        ('capture', 'pr-ai-review-banner-dark')])
                    banner = check.call_args_list[1]
                    self.assertEqual(banner.args[0].name, 'pr-ai-review-banner-dark.png')
                    self.assertEqual(banner.args[1:], ('Last AI review|Last Al review', 'deadbeefcafe', 'Refresh needed', 'Open review'))
                else:
                    self.assertEqual(seen['actions'], tab)
                    self.assertEqual(check.call_count, 1)

    def test_the_dark_pass_seeds_one_completed_run_whose_head_is_not_the_fixtures(self):
        seen, _, raised, _ = self.run_ai_reviews('dark', [self.THREAD_READ])
        self.assertIsNone(raised)
        paths = [path for path, _ in seen['mutations']]
        self.assertEqual(paths, ['copilotResults:create', 'copilotResults:complete', 'prReviewRuns:create',
            'prReviewRuns:completeByResult'])
        run = seen['mutations'][2][1]
        self.assertEqual((run['owner'], run['repo'], run['prNumber'], run['resultId']),
            ('fixture-org', 'native-demo', 8, 'result-id'))
        self.assertNotEqual(run['reviewedHeadSha'], desktop.github_backend.SHA)
        self.assertEqual(run['reviewedHeadSha'][:12], desktop.AI_REVIEW_SHORT)
        self.assertEqual(run['reviewedThreadStats'], dict(total=2, unresolved=1, outdated=0))
        self.assertEqual(self.run_ai_reviews('light')[0]['mutations'], [], 'the light pass reuses the run')

    def test_the_banner_must_read_8s_threads_as_the_shown_account_and_write_nothing(self):
        write = dict(method='POST', path='/repos/fixture-org/native-demo/issues/8/comments', account='fixture-one',
            query='', body=dict(body='x'), variables=None)
        cases = (
            ([], 'did not read'),
            ([dict(self.THREAD_READ, account='fixture-two')], 'did not read'),
            ([dict(self.THREAD_READ, variables=dict(number=7))], 'did not read'),
            # PR 8 of another repository, or of another owner, is not #8.
            ([dict(self.THREAD_READ, variables=dict(owner='fixture-org', repo='limited', number=8, after=None))],
                'did not read'),
            ([dict(self.THREAD_READ, variables=dict(owner='other-org', repo='native-demo', number=8, after=None))],
                'did not read'),
            ([self.THREAD_READ, write], 'wrote'),
            ([self.THREAD_READ, dict(self.THREAD_READ, query='mutation NativeResolve')], 'did not read|GraphQL mutation'),
        )
        for requests, message in cases:
            with self.subTest(requests=requests):
                _, _, raised, restored = self.run_ai_reviews('dark', requests)
                self.assertIsInstance(raised, RuntimeError)
                self.assertTrue(any(part in str(raised) for part in message.split('|')))
                self.assertTrue(restored)

    def test_a_failed_drive_still_restores_the_configuration(self):
        failure = RuntimeError('tab did not open')
        _, check, raised, restored = self.run_ai_reviews('dark', failure=failure)
        self.assertIs(raised, failure)
        self.assertTrue(restored)
        check.assert_not_called()

    def test_the_fixture_answers_the_banners_thread_read_per_pull_request(self):
        backend = desktop.github_backend
        api = backend.GitHubBackend(accounts=('fixture-one',))
        query = 'query NativeAiReviewThreads($owner:String!) {x}'
        counts = {}
        for number in (7, 8):
            status, value, _ = api.respond('fixture-one', 'POST', '/graphql',
                dict(query=query, variables=dict(owner='fixture-org', repo='native-demo', number=number, after=None)))
            self.assertEqual(status, 200)
            connection = value['data']['repository']['pullRequest']['reviewThreads']
            self.assertFalse(connection['pageInfo']['hasNextPage'])
            counts[number] = [(node['isResolved'], node['isOutdated']) for node in connection['nodes']]
        self.assertEqual(counts, {7: [(False, False)], 8: [(True, False), (False, False)]})
        # Another repository's PR 8 has no thread states.
        status, value, _ = api.respond('fixture-one', 'POST', '/graphql',
            dict(query=query, variables=dict(owner='fixture-org', repo='workbench-demo', number=8, after=None)))
        self.assertEqual((status, value['data']['repository']), (200, None))

    def test_second_account_detail_reads_match_recorded_operation_name_only(self):
        # github-backend.py strips everything from '(' onward when recording queries.
        desktop.require_second_account_detail_reads([
            dict(account="fixture-two", query="query NativePull", variables=dict(number=9)),
            dict(account="fixture-one", query="query NativePullRequests", variables=dict(number=9)),
        ])
        with self.assertRaisesRegex(RuntimeError, "did not load it as fixture-two"):
            desktop.require_second_account_detail_reads([
                dict(account="fixture-two", query="query NativePullRequests", variables=dict(number=9)),
            ])
        with self.assertRaisesRegex(RuntimeError, "leaked a request to fixture-one"):
            desktop.require_second_account_detail_reads([
                dict(account="fixture-two", query="query NativePull", variables=dict(number=9)),
                dict(account="fixture-one", query="query NativePull", variables=dict(number=9)),
            ])


if __name__ == "__main__":
    unittest.main()

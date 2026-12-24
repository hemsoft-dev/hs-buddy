"""Actual installed Todoist UI, real OS vault and owned loopback service only."""
import argparse
from contextlib import contextmanager
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import struct
import sys

from desktop import finish_cleanup, fixture

HERE = Path(__file__).resolve().parent


def load(name):
    spec = importlib.util.spec_from_file_location('todoist_desktop_' + name.replace('-', '_'), HERE / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


todoist = load('todoist-fixture')
github = load('github-desktop')
settings = github.settings


class ScenarioFixture(todoist.Fixture):
    """Arm the next failure only after the app completed a real full read."""
    def __init__(self, marker):
        self.fail_after_read = None
        self.complete_tasks = False
        self.remove_after_project_read = None
        self.removal_ready = False
        self.cursor_change_armed = False
        self.cursor_first_pages = 0
        self.cursor_change_applied = False
        super().__init__(marker)

    def arm(self, scenario):
        if scenario not in ('offline', 'expired', 'task-read', 'cursor-change'):
            raise ValueError('Unsupported Todoist failure scenario')
        with self.lock:
            self.complete_tasks = False
            self.fail_after_read = scenario
            if scenario == 'cursor-change':
                self.cursor_first_pages = 0
                self.cursor_change_applied = False

    def _get(self, route, query):
        value = super()._get(route, query)
        if route == 'tasks' and value['next_cursor'] is None:
            self.complete_tasks = True
        elif route == 'user' and self.complete_tasks and self.fail_after_read:
            if self.fail_after_read == 'offline':
                self.disconnect = True
            elif self.fail_after_read == 'task-read':
                self.fail_next_tasks = True
            elif self.fail_after_read == 'cursor-change':
                self.cursor_change_armed = True
            else:
                self.expired = True
            self.fail_after_read = None
            self.complete_tasks = False
        if (route == 'tasks' and self.remove_after_project_read
                and query.get('project_id') == [self.remove_after_project_read]
                and value['next_cursor'] is None):
            self.removal_ready = True
        elif route == 'user' and self.removal_ready:
            project = next(project for project in self.projects if project['id'] == self.remove_after_project_read)
            project['is_archived'] = True
            self.removal_ready = False
            self.remove_after_project_read = None
        if route == 'tasks' and not query.get('project_id') and self.cursor_change_armed:
            if 'cursor' not in query:
                self.cursor_first_pages += 1
            if self.cursor_first_pages == 2:
                # Remove a row already returned by the guarded first page.
                # The next offset skips a different, previously unseen row.
                next(task for task in self.tasks if task['id'] == 'task-overdue')['is_deleted'] = True
                self.cursor_change_armed = False
                self.cursor_change_applied = True
        return value

    def arm_removed_project(self, identifier):
        with self.lock:
            if not any(project['id'] == identifier for project in self.projects):
                raise ValueError('Unknown owned project')
            self.remove_after_project_read = identifier
            self.removal_ready = False

    def add_permission_projects(self):
        with self.lock:
            for index, (identifier, name, role) in enumerate([
                    ('project-complete', 'Synthetic Complete Only', 'COMPLETE_ONLY'),
                    ('project-readonly', 'Synthetic Read Only', 'FUTURE_ROLE')]):
                self.projects.append(dict(id=identifier, name=name, color='blue', parent_id=None,
                    child_order=index+3, workspace_id=12345, role=role))
                self.tasks.append(todoist._task('task-'+identifier, name+' task', identifier))

    def add_large_account(self):
        with self.lock:
            self.page_cap = 100
            for index in range(17):
                self.projects.append(dict(id=f'project-bulk-{index}', name=f'Synthetic Bulk {index}',
                    color='blue', parent_id=None, child_order=index+5))
            self.tasks.extend(todoist._task(f'bulk-task-{index}', f'Synthetic bulk task {index}',
                f'project-bulk-{index//300}') for index in range(5001))


@contextmanager
def environment(changes):
    previous = {key: os.environ.get(key) for key in changes}
    try:
        os.environ.update({key: str(value) for key, value in changes.items()})
        yield
    finally:
        for key, value in previous.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value


def posts(api):
    # Count every command or unknown POST, including rejected authentication.
    # Only strict two-field read-only Sync requests are excluded, and their
    # complete traffic remains separately recorded and checked.
    return [row for row in api.snapshot()['traffic'] if row['method'] == 'POST' and not row.get('syncRead', False)]


def check_read_only_navigation(api, initial):
    current = api.snapshot()
    before = json.dumps({name: initial[name] for name in ('tasks', 'projects', 'created')}, sort_keys=True, ensure_ascii=False, separators=(',', ':')).encode('utf-8')
    after = json.dumps({name: current[name] for name in ('tasks', 'projects', 'created')}, sort_keys=True, ensure_ascii=False, separators=(',', ':')).encode('utf-8')
    if posts(api) or before != after:
        raise RuntimeError('Read-only Todoist navigation changed fixture data or sent a mutation')
    return current


def pending_bytes(config):
    paths = list(config.parent.glob('native-todoist-change-*.json'))
    if len(paths) != 1 or paths[0].is_symlink():
        raise RuntimeError('Expected exactly one original native Todoist recovery record')
    return paths[0].read_bytes()


def check_task(api, identifier, **expected):
    task = next(row for row in api.snapshot()['tasks'] if row['id'] == identifier)
    for key, value in expected.items():
        if task[key] != value:
            raise RuntimeError(f'Todoist UI did not apply the expected synthetic {key}')


CARRY_IMPORTED = "Electron Todoist token imported into this profile's protected store."
CARRY_KEPT = 'The existing native Todoist token was kept.'
# Spaces make it a value the import could never save, so a repeat succeeds
# only by keeping the native token without reading the environment.
UNREADABLE_REPEAT_TOKEN = 'synthetic repeat value never read'


def set_ui(config, ui):
    value = json.loads(config.read_text())
    value['ui'] = dict(ui)
    config.write_text(json.dumps(value), encoding='utf-8')


def check_carry_outputs(imported, kept):
    """Each run printed its own static outcome and neither value."""
    for text, expected in ((imported, CARRY_IMPORTED), (kept, CARRY_KEPT)):
        if expected not in text or todoist.TOKEN in text or UNREADABLE_REPEAT_TOKEN in text:
            raise RuntimeError('The Electron Todoist import did not report its expected static outcome')


FORGET_STEPS = (('content', 'Forget saved token'), ('wait_text', 'The saved Todoist token was removed'))

# Electron, and so the native import, prefers a nonblank Windows Machine-scope
# TODOIST_API_TOKEN over the process value the scene sets.
MACHINE_ENVIRONMENT = r'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
MACHINE_TOKEN_REFUSED = ('This runner has a Machine-scope TODOIST_API_TOKEN, which the import would prefer '
    'over the synthetic token, so the carry-over was not attempted and nothing was launched or captured.')
MACHINE_UNREADABLE = ('The Windows Machine-scope environment could not be read, so the carry-over was not '
    'attempted and nothing was launched or captured.')
CARRIED_UNVERIFIED = ('The carried Todoist credential did not reach the synthetic fixture, so it may not be '
    'the synthetic token. No Tasks view was captured.')
CLEANUP_UNVERIFIED = ('No launch reached the synthetic fixture, so the Todoist vault was not opened in the UI '
    'for cleanup and nothing was captured.')
# A no-capture launch long enough for the Tasks view to connect at start.
PROBE_SECONDS = 8


def read_machine_token():
    """The raw Machine-scope value, or None. Never printed or returned upward."""
    import winreg
    try:
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, MACHINE_ENVIRONMENT) as key:
            return winreg.QueryValueEx(key, 'TODOIST_API_TOKEN')[0]
    except FileNotFoundError:
        return None


def machine_token_present(platform=None, read=read_machine_token):
    """Whether Windows has a Machine-scope TODOIST_API_TOKEN the import could load.

    Only a blank string is ignored, as the import ignores it; any other value,
    of any registry type, counts. Other platforms have no Machine scope. The
    value itself never leaves this function.
    """
    if (sys.platform if platform is None else platform) != 'win32':
        return False
    try:
        value = read()
    except OSError:
        raise RuntimeError(MACHINE_UNREADABLE) from None
    return value is not None and not (isinstance(value, str) and not value.strip())


def reached_fixture(driver, api, name):
    """Launch once with no capture. True when the app sent the fixture any request.

    The Tasks view picks the fixture client only for the synthetic fixture
    token; any other stored value goes to the production client and never
    reaches this loopback fixture. So fixture traffic during this launch
    proves the stored credential is the synthetic one, without reading it.
    """
    before = len(api.snapshot()['traffic'])
    driver.drive(name, [('sleep', PROBE_SECONDS)])
    return len(api.snapshot()['traffic']) > before


def forget_carried_token(driver, api, verified):
    """Remove the synthetic token an import may have written.

    Forget deletes an absent entry too, so this runs whenever the import was
    attempted, including one that wrote the token and then failed read-back.
    The UI is opened only once a launch reached the fixture (`verified`, or a
    probe here), so a value that is not the synthetic token is never shown.
    The launch then shows tasks, with Forget behind Connection, or the
    connection form when the fixture connection fails; both are tried.
    """
    if not verified and not reached_fixture(driver, api, 'forget-probe-light'):
        raise RuntimeError(CLEANUP_UNVERIFIED)
    connected = [('wait_text', 'Synthetic today task'), ('content', 'Connection'), *FORGET_STEPS]
    try:
        driver.drive('carried-token-forget-light', connected)
    except Exception:
        driver.drive('carried-token-forget-form-light', list(FORGET_STEPS))


def carry_over(executable, driver, api, config, dark, check_carried):
    """Import the Electron token into the empty vault once, then repeat.

    A Machine-scope token refuses the step before anything runs. After the
    imports, a no-capture launch must reach the fixture before the Tasks view
    is captured. The cleanup leaves the vault empty and the light theme, as
    before, even when an import fails part-way. Each cleanup has its own
    guard, so a failed theme restore cannot skip the Forget, and neither
    cleanup can replace an earlier failure: a later one is added to it as a
    note.
    """
    if machine_token_present():
        raise RuntimeError(MACHINE_TOKEN_REFUSED)
    ui = json.loads(config.read_text())['ui']
    attempted = verified = False
    failure = None
    try:
        set_ui(config, dark)
        attempted = True
        with environment(dict(TODOIST_API_TOKEN=todoist.TOKEN)):
            imported = settings.run(executable, '--import-electron-todoist')
        # The vault now holds a token, so a repeat keeps it without reading
        # the environment: even a value that could never be saved succeeds,
        # and nothing is sent anywhere.
        with environment(dict(TODOIST_API_TOKEN=UNREADABLE_REPEAT_TOKEN)):
            kept = settings.run(executable, '--import-electron-todoist')
        check_carry_outputs(imported, kept)
        verified = reached_fixture(driver, api, 'credential-probe-dark')
        if not verified:
            raise RuntimeError(CARRIED_UNVERIFIED)
        check_carried()
    except BaseException as error:
        failure = error
        raise
    finally:
        restore_failure = None
        try:
            finish_cleanup(lambda: set_ui(config, ui), failure, 'Restoring the fixture theme')
        except Exception as error:
            restore_failure = error
        if attempted:
            finish_cleanup(lambda: forget_carried_token(driver, api, verified), failure or restore_failure,
                'Forgetting the carried Todoist token')
        if restore_failure is not None:
            raise restore_failure


def captures(output):
    result = []
    for path in sorted(output.glob('*/*.png')):
        if path.stem in ('locator', 'wait-status', 'wait-settle', 'failed-click') or '.ocr-analysis-' in path.name:
            continue
        data = path.read_bytes()
        if data[:8] != b'\x89PNG\r\n\x1a\n':
            raise RuntimeError('Invalid Todoist capture')
        width, height = struct.unpack('>II', data[16:24])
        result.append(dict(path=path.relative_to(output).as_posix(), width=width, height=height,
                           sha256=hashlib.sha256(data).hexdigest()))
    if not result:
        raise RuntimeError('Missing installed Todoist captures')
    return result


def qualify(executable, output, session, version, backend):
    binary = github.installed_binary(executable, version)
    config = fixture(output, 'dark')
    value = json.loads(config.read_text())
    value['native']['activeSection'] = 'tasks'
    config.write_text(json.dumps(value), encoding='utf-8')
    driver = settings.Driver(executable, output, session, backend, HERE.parent.parent)
    with environment(dict(BUDDY_TODOIST_FIXTURE='1', BUDDY_CONFIG_PATH=config,
            BUDDY_CONVEX_URL=backend.url, RUST_LOG='warn,reqwest=trace,hyper=trace')):
        api = ScenarioFixture.start(config)
        api.add_permission_projects()
        primary = None
        try:
            initial = api.snapshot()
            (output / 'initial-tasks.json').write_text(json.dumps(initial, indent=2), encoding='utf-8')
            connected = driver.drive('connect-dark', [
                ('wait_text', 'No API token is saved'), ('capture', 'missing-token-dark'),
                ('input', 'Todoist API token', todoist.TOKEN, {'labelBottomOffset': 32}), ('content', 'Save and connect'),
                ('wait_text', 'Synthetic today task'), ('capture', 'today-dark'),
                ('content', 'Collapse Overdue'), ('wait_text', 'Expand Overdue'), ('capture', 'today-overdue-collapsed-dark'),
                ('content', 'Expand Overdue'), ('wait_text', 'Synthetic overdue task'), ('capture', 'today-overdue-expanded-dark'),
                ('content', 'Upcoming'), ('reveal_text', 'Synthetic upcoming task', 'Synthetic today task'), ('capture', 'upcoming-dark'),
                ('content', 'Projects'), ('content', 'Synthetic Beta'),
                ('wait_scroll_text', 'No due date', 'Synthetic undated task'),
                ('capture', 'project-undated-dark'), ('resize', 900, 650), ('key', 'Tab'),
                ('capture', 'projects-compact-keyboard-dark'),
            ])
            github.check(connected / 'today-dark.png', 'America/Winnipeg', 'Synthetic today task', 'Overdue')
            github.check(connected / 'today-overdue-collapsed-dark.png', 'Expand Overdue', 'Synthetic today task',
                         absent=('Synthetic overdue task',))
            github.check(connected / 'today-overdue-expanded-dark.png', 'Collapse Overdue', 'Synthetic overdue task',
                         'Synthetic today task')
            github.check(connected / 'project-undated-dark.png', 'Synthetic undated task', 'No due date')
            github.check(connected / 'projects-compact-keyboard-dark.png',
                         'Synthetic undated task', 'No due date', 'Synthetic Beta',
                         'Complete', 'Edit', 'Delete')
            navigation = check_read_only_navigation(api, initial)
            navigation_path = output / 'navigation-state.json'
            navigation_path.write_text(json.dumps(navigation, indent=2), encoding='utf-8')

            api.arm('cursor-change')
            changed = driver.drive('cursor-change-dark', [
                ('wait_text', 'Synthetic today task'), ('content', 'Refresh'),
                ('wait_text', 'Todoist changed while loading'), ('capture', 'skipped-row-retained-dark'),
                ('content', 'Refresh'), ('wait_text', 'Tasks refreshed'), ('capture', 'stable-after-change-dark'),
            ])
            github.check(changed / 'skipped-row-retained-dark.png', 'changed while loading', 'Synthetic overdue task')
            github.check(changed / 'stable-after-change-dark.png', 'Synthetic today task', absent=('Synthetic overdue task',))
            if not api.cursor_change_applied or posts(api):
                raise RuntimeError('Concurrent cursor change did not preserve read-only retained-task recovery')

            api.drop_next_ack = True
            lost = driver.drive('lost-ack-dark', [
                ('wait_text', 'Synthetic today task'), ('content', 'New task'),
                ('input', 'Task name', 'Synthetic created task 界', {'labelBottomOffset': 32}),
                ('wait_scroll_text', 'Save task'), ('content', 'Save task'),
                ('wait_text', 'The change is unconfirmed'), ('capture', 'lost-ack-dark'),
            ])
            github.check(lost / 'lost-ack-dark.png', 'unconfirmed', 'Retry saved change')
            original = pending_bytes(config)
            (output / 'original-recovery.json').write_bytes(original)
            if len(posts(api)) != 1 or api.snapshot()['created'] != 1:
                raise RuntimeError('The unconfirmed task was not sent exactly once')
            check_task(api, 'task-created-1', content='Synthetic created task 界')

            light = json.loads(fixture(output / 'light-template', 'light').read_text())['ui']
            value = json.loads(config.read_text())
            value['ui'].update(light)
            config.write_text(json.dumps(value), encoding='utf-8')
            # First reopen only. A separate process proves recovery never resends.
            recovered = driver.drive('recovered-light', [
                ('wait_text', 'Retry saved change'), ('capture', 'recovered-light'),
                ('content', 'Discard saved recovery'),
                ('wait_scroll_above', 'Keep recovery', 'Filter tasks'), ('capture', 'discard-confirmation-light'),
                ('content', 'Keep recovery'),
                ('content', 'Refresh'), ('wait_text', 'Tasks refreshed'),
            ])
            if pending_bytes(config) != original or len(posts(api)) != 1:
                raise RuntimeError('Restart or refresh changed/resubmitted the recovery record')
            retried = driver.drive('retry-light', [
                ('wait_text', 'Retry saved change'), ('content', 'Retry saved change'),
                ('wait_text', 'Todoist confirmed the change'), ('capture', 'confirmed-retry-light'),
                ('content', 'Projects'), ('content', 'Synthetic Alpha'),
                ('wait_scroll_text', 'Synthetic created task', 'Synthetic today task'),
                ('capture', 'created-task-light'),
                ('content', 'Synthetic Empty'), ('wait_text', 'No tasks in this view'),
                ('capture', 'empty-project-light'),
            ])
            requests = [row for row in api.snapshot()['requests'] if row['method'] == 'POST' and not row.get('syncRead', False)]
            if len(posts(api)) != 2 or len(requests) != 2 or requests[0]['commands'] != requests[1]['commands'] or api.snapshot()['created'] != 1:
                raise RuntimeError('Explicit retry did not preserve one immutable creation command')
            if list(config.parent.glob('native-todoist-change-*.json')):
                raise RuntimeError('Acknowledged retry left a recovery record')

            # Narrow the real list before operating its row, so identical action
            # labels cannot accidentally target a different synthetic task.
            edited = driver.drive('edit-light', [
                ('wait_text', 'Synthetic today task'), ('content', 'Projects'), ('content', 'Synthetic Beta'),
                ('input', 'Filter tasks', 'Synthetic undated task', {'labelBottomOffset': 32}), ('wait_text', 'Synthetic undated task'),
                # Enter in Task name submits the form, as in Electron.
                ('content', 'Edit'), ('input', 'Task name', 'Synthetic undated task revised', {'labelBottomOffset': 32}),
                ('key', 'Return'),
                ('wait_text', 'Todoist confirmed the change'), ('capture', 'edited-light'),
                # Scope Complete below the task's label row so the "Synthetic Complete Only"
                # project pill at the top of Projects cannot collide with it.
                ('between', 'Complete', 'Labels: synthetic'), ('wait_text', 'Todoist confirmed the change'), ('capture', 'completed-light'),
                ('input', 'Filter tasks', 'Synthetic recurring task', {'labelBottomOffset': 32}), ('wait_text', 'Synthetic recurring task'),
                ('between', 'Complete', 'Labels: synthetic'), ('wait_text', 'Todoist confirmed the change'),
                ('capture', 'recurring-completed-light'),
                ('content', 'Delete'),
                ('wait_scroll_text', 'Confirm deletion', 'Labels: synthetic'),
                ('content', 'Confirm deletion'),
                ('wait_text', 'Todoist confirmed the change'), ('capture', 'deleted-light'),
            ], record=True)
            check_task(api, 'task-undated', content='Synthetic undated task revised', checked=True)
            check_task(api, 'task-recurring', is_deleted=True, due=todoist._due('2026-11-03', recurring=True))
            if len(posts(api)) != 6:
                raise RuntimeError('Editing, completing or deleting sent an unexpected task write')

            # The completion reply waits 6 seconds, so the capture one second
            # after the click shows the list while the request is in flight.
            with api.lock:
                api.hold_next_close = 6
            permissions = driver.drive('project-permissions-light', [
                ('wait_text', 'Synthetic today task'), ('content', 'Projects'), ('content', 'Synthetic Complete Only'),
                ('wait_text', 'This project permits completing tasks only'), ('capture', 'complete-only-light'),
                ('between', 'Complete', 'Labels: synthetic'), ('sleep', 1), ('capture', 'complete-in-flight-light'),
                ('wait_text', 'Todoist confirmed the change'),
                ('wait_text', 'No tasks in this view'), ('capture', 'complete-only-completed-light'),
                ('content', 'Synthetic Read Only'), ('wait_text', 'Tasks are read-only'),
                ('capture', 'read-only-project-light'),
            ])
            github.check(permissions / 'complete-only-light.png', 'completing tasks only', 'Synthetic Complete Only task')
            # Electron hides a task as soon as Complete is clicked.
            in_flight = permissions / 'complete-in-flight-light.png'
            github.check(in_flight, 'completing tasks only', absent=('Synthetic Complete Only task',))
            with api.lock:
                replied, held = api.held_close_replied_at, api.hold_next_close
            if held or replied is None or in_flight.stat().st_mtime >= replied:
                raise RuntimeError('The in-flight capture was not taken before Todoist answered the completion')
            github.check(permissions / 'read-only-project-light.png', 'read-only', 'Synthetic Read Only task')
            check_task(api, 'task-project-complete', checked=True)
            if len(posts(api)) != 7:
                raise RuntimeError('Project permission navigation sent an unexpected task write')

            api.reject_next_auth = True
            driver.drive('connection-recheck-light', [
                ('wait_text', 'Todoist rejected this connection'), ('capture', 'initial-auth-error-light'),
                ('content', 'Recheck saved connection'), ('wait_text', 'Synthetic today task'),
                ('capture', 'saved-connection-rechecked-light'),
            ])
            if len(posts(api)) != 7:
                raise RuntimeError('Rechecking a failed saved connection sent a task mutation')

            for scenario, problem in [('offline', 'Could not reach Todoist'), ('expired', 'Todoist rejected this connection')]:
                api.arm(scenario)
                phase = driver.drive(scenario + '-light', [
                    ('wait_text', 'Synthetic today task'), ('content', 'Refresh'), ('wait_text', problem),
                    ('capture', scenario + '-retained-light'), ('resize', 900, 650),
                    ('capture', scenario + '-compact-light'),
                    # At 900x650, the narrow sidebar ellipsizes the button label
                    # differently per OS font ("Recheck saved conne..." on Ubuntu,
                    # "Recheck saved connecti..." on macOS); "Recheck saved" is unique.
                    ('content', 'Connection'), ('content', 'Recheck saved connection|Recheck saved'),
                    ('wait_text', problem), ('capture', scenario + '-reconnect-retained-light'),
                ])
                github.check(phase / (scenario + '-retained-light.png'), problem, 'Synthetic today task')
                github.check(phase / (scenario + '-reconnect-retained-light.png'), problem, 'Synthetic today task', 'synthetic-todoist-account')
                if len(posts(api)) != 7:
                    raise RuntimeError('An unsuccessful read sent another task mutation')
                with api.lock:
                    api.disconnect = False
                    api.expired = False

            api.arm('task-read')
            retained = driver.drive('failed-replacement-read-light', [
                ('wait_text', 'Synthetic today task'), ('content', 'Connection'), ('content', 'Recheck saved connection'),
                ('wait_text', 'Todoist could not finish this request'), ('capture', 'replacement-read-retained-light'),
            ])
            github.check(retained / 'replacement-read-retained-light.png', 'could not finish', 'Synthetic today task', 'synthetic-todoist-account')
            if len(posts(api)) != 7:
                raise RuntimeError('A failed replacement read sent a task write')

            api.add_large_account()
            scoped = driver.drive('large-account-scopes-light', [
                ('wait_text', 'Synthetic today task'), ('content', 'Load all tasks'),
                ('wait_text', 'Choose a smaller scope'), ('capture', 'large-account-limit-light'),
                ('content', 'Load calendar tasks'), ('wait_text', 'Task scope loaded'),
                ('reveal_text', 'Synthetic upcoming task', 'Synthetic today task'), ('capture', 'calendar-scope-light'),
                ('content', 'Projects'), ('content', 'Synthetic Alpha'),
                ('wait_scroll_text', 'Synthetic created task', 'Synthetic today task'),
                ('capture', 'project-scope-undated-light'),
            ])
            github.check(scoped / 'large-account-limit-light.png', 'smaller scope', 'Load calendar tasks')
            github.check(scoped / 'project-scope-undated-light.png', 'Synthetic created task', 'No due date')
            if len(posts(api)) != 7:
                raise RuntimeError('Loading smaller task scopes sent a mutation')

            api.arm_removed_project('project-empty')
            fallback = driver.drive('removed-project-reconnect-light', [
                ('wait_text', 'Synthetic today task'), ('content', 'Projects'), ('content', 'Synthetic Empty'),
                ('wait_text', 'No tasks in this view'), ('content', 'Connection'),
                ('content', 'Recheck saved connection'), ('wait_text', 'The previous project is unavailable'),
                ('reveal_text', 'Synthetic upcoming task', 'Synthetic today task'), ('capture', 'scope-fallback-light'),
            ])
            github.check(fallback / 'scope-fallback-light.png', 'previous project is unavailable', 'Synthetic upcoming task', 'Loaded scope:')
            if not next(project for project in api.snapshot()['projects'] if project['id'] == 'project-empty')['is_archived'] or len(posts(api)) != 7:
                raise RuntimeError('Unavailable-project reconnect did not use a read-only fallback')

            before_forget = api.snapshot()['tasks']
            driver.drive('forget-token-light', [
                ('wait_text', 'Synthetic today task'), ('content', 'Connection'),
                ('content', 'Forget saved token'), ('wait_text', 'The saved Todoist token was removed'),
                ('capture', 'token-removed-light'),
            ])
            driver.drive('forgotten-restart-light', [
                ('wait_text', 'No API token is saved'), ('capture', 'missing-after-restart-light'),
            ])
            if api.snapshot()['tasks'] != before_forget or len(posts(api)) != 7:
                raise RuntimeError('Removing the local credential changed service tasks')

            # Electron keeps no Todoist store of its own: it reads
            # TODOIST_API_TOKEN. The explicit headless import carries that
            # value into this now-empty native vault once, and the next
            # launch connects with it. The capture uses the dark theme.
            dark = json.loads(fixture(output / 'dark-template', 'dark').read_text())['ui']

            def check_carried():
                carried = driver.drive('credential-carried-dark', [
                    ('wait_text', 'Synthetic today task'), ('capture', 'todoist-credential-carried-dark'),
                ])
                github.check(carried / 'todoist-credential-carried-dark.png', 'Synthetic today task',
                    absent=('No API token is saved',))
                if api.snapshot()['tasks'] != before_forget or len(posts(api)) != 7:
                    raise RuntimeError('Carrying the Electron token over changed service tasks')

            carry_over(executable, driver, api, config, dark, check_carried)

            for path in output.glob('*/app.log'):
                text = path.read_text(encoding='utf-8', errors='replace')
                if any(private in text for private in (todoist.TOKEN, 'Synthetic created task', 'Synthetic undated task')):
                    raise RuntimeError('Private Todoist content appeared in app tracing')
            final = api.snapshot()
            sync_reads = [row for row in final['traffic'] if row.get('syncRead', False)]
            if not sync_reads or any(row['method'] != 'POST' or row['path'] != '/api/v1/sync'
                    or row['resourceTypes'] not in (['user'], ['items', 'projects']) for row in sync_reads):
                raise RuntimeError('Read-only Sync watermark traffic was not verified')
            (output / 'requests.json').write_text(json.dumps(final, indent=2), encoding='utf-8')
            receipt = dict(result='passed', version=version, session=session, **binary,
                largeWindow=driver.large_size, compactWindow=[900, 650], screenshots=captures(output),
                readOnlyNavigationCommandPosts=0, taskWriteAttempts=7, createdTasks=1,
                readOnlyNavigationServiceStateUnchanged=True,
                navigationStateSha256=hashlib.sha256(navigation_path.read_bytes()).hexdigest(),
                readOnlySyncRequests=len(sync_reads), readOnlySyncWatermarksVerified=True,
                concurrentCursorChangeRetainedCompleteTasks=True,
                restrictedProjectCompletionVerified=True, unknownProjectRoleReadOnly=True,
                failedReconnectRetainedAccountTasks=True, failedReplacementReadRetainedAccountTasks=True,
                largeAccountScopedReadsVerified=True,
                removedProjectReconnectFallbackVerified=True,
                recurringCompletionAdvancedExactlyOneDay=True,
                originalRecoverySha256=hashlib.sha256(original).hexdigest(), sameCommandRetried=True,
                realOsCredentialStore=True, secureTokenSurvivedProcessRestart=True,
                secureTokenRemovalVerifiedAfterRestart=True,
                initialConnectionErrorRecheckedWithoutTokenEntry=True,
                electronTokenCarriedOnce=True, machineScopeTokenAbsent=True,
                carriedTokenReachedFixtureBeforeCapture=True,
                # The repeat's exit outcome and the retained credential. That the
                # repeat never reads the source is a Rust unit test, not this scene.
                repeatImportKeptOutcomeAndCredential=True,
                repeatImportNoSourceReadTest='buddy-core todoist::credentials::electron_import::tests::'
                    'an_existing_native_token_is_kept_and_the_source_is_never_read',
                expiredAndOfflineReadRetainedTasks=True, privateTraceContentAbsent=True,
                dataSource='Owned numeric loopback Todoist fixture and isolated anonymous Convex')
        except BaseException as failure:
            primary = failure
            try:
                (output / 'failed-requests.json').write_text(json.dumps(api.snapshot(), indent=2), encoding='utf-8')
            except BaseException as diagnostic:
                failure.add_note('Todoist request diagnostics failed: ' + type(diagnostic).__name__)
            raise
        finally:
            finish_cleanup(api.close, primary, 'Todoist fixture shutdown')
        (output / 'qualification.json').write_text(json.dumps(receipt, indent=2), encoding='utf-8')


def main():
    if os.environ.get('GITHUB_ACTIONS') != 'true' or os.environ.get('BUDDY_SETTINGS_FIXTURE') != '1':
        raise RuntimeError('Todoist qualification requires an owned disposable GitHub Actions desktop')
    parser = argparse.ArgumentParser()
    parser.add_argument('--executable', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--session', choices=('windows', 'macos', 'x11'), required=True)
    parser.add_argument('--version', required=True)
    args = parser.parse_args()
    terminal = load('terminal-desktop')
    output = terminal.owned_output(args.output)
    with settings.SettingsBackend(HERE.parent.parent) as backend:
        qualify(args.executable.resolve(strict=True), output, args.session, args.version, backend)


if __name__ == '__main__':
    main()

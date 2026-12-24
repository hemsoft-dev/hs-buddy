"""Installed workspace-tab context menus on disposable CI desktops.

Three workspace tabs are open in each pass: the Dashboard and My PRs tabs every
launch restores, and the repository list opened from the GitHub view. The
GitHub data is the synthetic loopback API the GitHub qualification uses, and
activity goes to the same disposable anonymous Convex deployment. A right-click
on a tab is the driver's `workspace_menu` action: the tab is found by its title
like a left click, and only the mouse button differs.
"""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys

from desktop import fixture, require_closed_sessions

HERE = Path(__file__).resolve().parent
CHECKOUT = HERE.parent.parent
ACCOUNTS = ("fixture-one", "fixture-two")
# The menus were laid out beside the 210px sidebar native had before
# ui.paneSizes. A wider sidebar reaches under the menu, and the pointer left
# on a command then hovers a sidebar link whose tooltip covers the tab row
# (Ubuntu, run 45529412262). 200 of 1,200 holds the sidebar at its 200px
# minimum at both window sizes, left of where the 210px one ended.
PANE_SIZES = (200, 1000)
DASHBOARD, MY_PRS, REPOSITORIES = "Dashboard", "My PRs", "Repositories"
# The 200px workspace tab cap ellipsizes "fixture-org Repositories" differently
# per OS font ("fixture-org Reposito..." on Ubuntu, "fixture-org Repositori..."
# on macOS) while keeping full "Repositories" in the popover.
REPOSITORIES_TAB = "Repositories|Repositori|Reposito|fixture-org"
FILTERS_AND_NAV = "Filters & navigation"
# Left to right once the repository list is open (rust/crates/buddy-app/src/app.rs).
TABS = (DASHBOARD, MY_PRS, REPOSITORIES_TAB)
# shell/tab_bar.rs lists Close first; every other command names it uniquely.
CLOSE_OTHERS, CLOSE_RIGHT = "Close Others", "Close to the Right"
COMMANDS = (CLOSE_OTHERS, CLOSE_RIGHT, "Close All", "Move Left", "Move Right")
# Commands no tab count disables. A wait reads one of them in one OCR line.
MENU_OPEN = "Close All|Move Left|Move Right"
ALWAYS_ENABLED = ("Close All", "Move Left", "Move Right")
# Only the Dashboard draws this header button (dashboard/header.rs), at the
# window's right edge, and only the GitHub workspace draws this filter label
# (github_view.rs `top()`), below the account and route rows (Dashboard shares
# the GitHub sidebar). A menu opened on a tab covers neither.
DASHBOARD_ONLY, GITHUB_ONLY = "Customize", "Filter loaded items"


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), HERE / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


terminal = load("terminal-desktop")
github = terminal.github
settings = terminal.settings
COUNTERS = load("settings-activity").COUNTERS
SESSION_COUNTERS = load("settings-activity").SESSION_COUNTERS


def require_runner():
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("BUDDY_SETTINGS_FIXTURE") != "1":
        raise RuntimeError("Tab menu desktop qualification requires a disposable GitHub Actions runner")


def open_tabs():
    """Add the third tab, and wait for the list that gives it its title.

    The repository list is a read. Opening it is Electron's organization
    expansion, which counts reposBrowsed and nothing else, so a pass that only
    opens tabs and menus must leave every other counter as it found it.
    """
    return [
        ("content", FILTERS_AND_NAV),
        ("content", REPOSITORIES),
        ("wait_content", "fixture-org/native-demo"),
    ]


def dismissed_actions(theme, compact):
    """Right-click an inactive tab, capture its menu, then dismiss it with Escape.

    The Dashboard is active, so both GitHub tabs are inactive. The large pass
    targets the last tab, whose menu shows Close to the Right disabled; the
    compact pass targets the middle tab, where every command is enabled.
    """
    actions = open_tabs() + [("workspace", DASHBOARD)]
    # The compact pass settles after its resize instead of reading a card.
    actions += [("resize", 900, 650), ("sleep", 1)] if compact else [("wait_content", "PRs Viewed")]
    return actions + [("capture", f"tabs-{theme}"),
        ("workspace_menu", MY_PRS if compact else REPOSITORIES_TAB),
        ("wait_text", MENU_OPEN), ("capture", f"menu-{theme}"),
        ("key", "Escape"), ("sleep", 1), ("capture", f"dismissed-{theme}")]


def command_actions():
    """Enabled bulk commands close tabs; once unavailable they are inert.

    A disabled command neither runs nor closes its menu, so the menu is still
    open after it is chosen. The repository list is active when the first menu
    opens on the inactive My PRs tab.
    """
    return open_tabs() + [
        ("capture", "three-tabs-dark"),
        ("workspace_menu", MY_PRS), ("wait_text", MENU_OPEN), ("capture", "right-enabled-dark"),
        # Closing the active repository tab shows My PRs, which reloads its
        # list and, with it, its tab title. No text is unique to that list.
        ("content", CLOSE_RIGHT), ("sleep", 2), ("capture", "closed-right-dark"),
        # My PRs is now the last of two tabs: nothing is to its right.
        ("workspace_menu", MY_PRS), ("wait_text", MENU_OPEN),
        ("content", CLOSE_RIGHT), ("wait_text", MENU_OPEN), ("capture", "right-disabled-dark"),
        ("content", CLOSE_OTHERS), ("sleep", 1), ("capture", "closed-others-dark"),
        # My PRs is now the only tab: there are no others.
        ("workspace_menu", MY_PRS), ("wait_text", MENU_OPEN),
        ("content", CLOSE_OTHERS), ("wait_text", MENU_OPEN), ("capture", "others-disabled-dark"),
        # An enabled command closes the menu. Moving the only tab changes nothing.
        ("content", "Move Left"), ("sleep", 1), ("capture", "single-tab-dark"),
    ]


def tab_row_words(capture):
    """The words in the workspace tab row, read with the tab locator's own parts.

    The same OCR engine per platform and the same row boundaries as a click on
    a tab. When OCR cannot read the menu above the row, the row is the painted
    tab band, as it is for the locator.
    """
    ocr = settings.ocr
    words = ocr.recognize_windows(capture) if sys.platform == "win32" else ocr.recognize(capture, 11)
    capture.with_suffix(".tab-row-ocr.json").write_text(json.dumps(words), encoding="utf-8")
    try:
        return ocr.workspace_words(words)
    except ocr.AmbiguousLabel:
        raise
    except RuntimeError:
        try:
            top, bottom = ocr.workspace_geometry(capture)
        except RuntimeError:
            top, bottom = ocr.workspace_geometry(capture, strip=(.8, .1))
        return [word for word in words if top <= word["top"] + word["height"] / 2 < bottom]


def crop_band(capture, top, bottom):
    """The painted tab band alone, cropped as the tab locator crops it."""
    band = capture.with_suffix(".tab-band.png")
    subprocess.run(["ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-i", str(capture),
        "-vf", f"crop=iw:{bottom-top}:0:{top}:exact=1", "-frames:v", "1", str(band)],
        capture_output=True, check=True, timeout=30,
        creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
    return band


def tab_band_words(capture):
    """Read the cropped tab band, the tab locator's own second attempt.

    A focus ring around a tab can garble its title in a full-frame read: on
    Ubuntu (run 44860271775) "GitHub: My PRs" read as "[Gubs My PRE)" after
    Escape returned focus to that tab. The band alone reads it cleanly.
    """
    ocr = settings.ocr
    try:
        top, bottom = ocr.workspace_geometry(capture)
    except RuntimeError:
        top, bottom = ocr.workspace_geometry(capture, strip=(.8, .1))
    band = crop_band(capture, top, bottom)
    words = ocr.recognize_windows(band) if sys.platform == "win32" else ocr.recognize(band, 11)
    band.with_suffix(".ocr.json").write_text(json.dumps(words), encoding="utf-8")
    return words


def tab_band_scaled_words(band):
    """Try 3x neighbor and 3x inverted Tesseract passes on an existing tab band."""
    if sys.platform == "win32" or not band.is_file():
        return
    ocr = settings.ocr
    flags = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0

    def run_ffmpeg(*args):
        subprocess.run([str(arg) for arg in args], capture_output=True, check=True,
            timeout=30, creationflags=flags)

    for candidate in ocr.analysis_images(band, run_ffmpeg):
        if candidate == band:
            continue
        words = ocr.recognize(candidate, 11)
        candidate.with_suffix(".ocr.json").write_text(json.dumps(words), encoding="utf-8")
        yield words


def require_tab_row(capture, present, absent=()):
    """Require open and closed workspace tabs by the titles in the tab row.

    A title counts as closed only on a frame whose remaining titles the same
    read found, so an unreadable row cannot pass for a closed tab. The GitHub
    view repeats these names below the row, where they never count. When the
    full-frame read misses an open title, the cropped band is read instead
    (including 3x Unix Tesseract analysis copies if 1x misreads a glyph), and
    every title, open and closed, is then judged on that one read.
    """
    if not present:
        raise RuntimeError("A closed tab needs another title read from the same frame")

    def check_present(words):
        for title in present:
            settings.ocr.locate_label(words, title)

    row = tab_row_words(capture)
    try:
        check_present(row)
    except settings.ocr.AmbiguousLabel:
        raise
    except RuntimeError as missing:
        try:
            row = tab_band_words(capture)
        except RuntimeError as failure:
            raise failure from missing
        try:
            check_present(row)
        except settings.ocr.AmbiguousLabel:
            raise
        except RuntimeError as band_missing:
            matched = None
            failure = band_missing
            for candidate_words in tab_band_scaled_words(capture.with_suffix(".tab-band.png")):
                try:
                    check_present(candidate_words)
                    matched = candidate_words
                    break
                except settings.ocr.AmbiguousLabel:
                    raise
                except RuntimeError as error:
                    failure = error
            if matched is None:
                raise failure from missing
            row = matched
    for title in absent:
        try:
            settings.ocr.locate_label(row, title)
        except settings.ocr.AmbiguousLabel:
            raise
        except RuntimeError:
            continue
        raise RuntimeError(f"The {title!r} workspace tab is still open in {capture.name}")


def require_unchanged(before, after, name, browsed=0, launches=0):
    """Tabs and their menus recorded nothing beyond the repository-list opens
    and what every launch records: the Dashboard Electron's tab list opens
    when its window starts, and one closed session.

    `browsed` is how many times the repository list was opened since `before`,
    and `launches` how many times the app was started.
    """
    changes = {key: after.get(key, 0) - before.get(key, 0) for key in COUNTERS}
    expected = {key: browsed if key == "reposBrowsed" else launches if key == "tabsOpened" else 0
        for key in COUNTERS if key not in SESSION_COUNTERS}
    if {key: changes[key] for key in expected} != expected:
        raise RuntimeError(f"Tab menus changed the backend in {name}: {changes}")
    try:
        require_closed_sessions(before, after, launches)
    except RuntimeError as failure:
        raise RuntimeError(f"Tab menus changed the backend in {name}: {failure}") from None
    return changes


def require_reads_only(requests):
    """No tab menu or bulk close may write to GitHub."""
    for request in requests:
        graphql = request.get("path") == "/graphql"
        if request.get("method") != ("POST" if graphql else "GET") or (
                graphql and request.get("query", "").lstrip().startswith("mutation")):
            raise RuntimeError("A workspace tab menu pass wrote to the synthetic GitHub API")


def use_light_theme(config, output):
    preset = json.loads(fixture(output / "light-template", "light").read_text())["ui"]
    terminal.write_config(config, lambda value: value["ui"].update(preset))


def measured(driver, backend, baseline, name, actions, journal):
    """Drive one recorded pass, then compare the backend with the scene's start."""
    flow = driver.drive(name, actions, record=True)
    after = backend.query("buddyStats:get")
    # The baseline is the scene's start, so earlier passes' list opens and
    # launches remain.
    opened = actions.count(open_tabs()[0])
    total = sum(entry["browsed"] for entry in journal.values()) + opened
    launches = len(journal) + 1
    journal[name] = dict(after=after, browsed=opened, launches=launches,
        changes=require_unchanged(baseline, after, name, total, launches))
    return flow


def check_dismissed(flow, theme, compact):
    """The menu opened over the Dashboard, and Escape left the tabs as they were."""
    github.check(flow / f"tabs-{theme}.png", DASHBOARD_ONLY, absent=ALWAYS_ENABLED)
    # The right-clicked GitHub tab is inactive: the Dashboard stays behind its
    # menu. A disabled command is dimmed, so only enabled ones are required.
    enabled = COMMANDS if compact else tuple(command for command in COMMANDS if command != CLOSE_RIGHT)
    github.check(flow / f"menu-{theme}.png", *enabled, DASHBOARD_ONLY, absent=(GITHUB_ONLY,))
    github.check(flow / f"dismissed-{theme}.png", DASHBOARD_ONLY, absent=(*ALWAYS_ENABLED, GITHUB_ONLY))
    require_tab_row(flow / f"dismissed-{theme}.png", TABS)


def check_commands(flow):
    """Enabled commands closed exactly their tabs; disabled ones left the menu open."""
    github.check(flow / "three-tabs-dark.png", MY_PRS, absent=ALWAYS_ENABLED)
    require_tab_row(flow / "three-tabs-dark.png", TABS)
    github.check(flow / "right-enabled-dark.png", *COMMANDS)
    github.check(flow / "closed-right-dark.png", MY_PRS, absent=ALWAYS_ENABLED)
    require_tab_row(flow / "closed-right-dark.png", (DASHBOARD, MY_PRS), absent=(REPOSITORIES_TAB,))
    github.check(flow / "right-disabled-dark.png", *ALWAYS_ENABLED)
    github.check(flow / "closed-others-dark.png", MY_PRS, absent=ALWAYS_ENABLED)
    require_tab_row(flow / "closed-others-dark.png", (MY_PRS,), absent=(DASHBOARD, REPOSITORIES_TAB))
    github.check(flow / "others-disabled-dark.png", *ALWAYS_ENABLED)
    github.check(flow / "single-tab-dark.png", MY_PRS, absent=ALWAYS_ENABLED)
    require_tab_row(flow / "single-tab-dark.png", (MY_PRS,), absent=(DASHBOARD, REPOSITORIES_TAB))


def suppress_daily_snapshot_cron(backend):
    """Pre-seed today's copilot-usage-snapshot run as running before baseline.

    convex/crons.ts fires scheduleScanner:markSnapshotsDue daily at 06:00 UTC.
    Once fixture GitHub accounts exist, a run crossing 06:00 UTC creates a
    pending snapshot run and increments runsTriggered by 1. Seeding a running
    snapshot run before creating accounts and reading the baseline keeps
    markSnapshotsDue a no-op without giving workers a pending run to claim.
    """
    job_id = github.mutate(backend, "jobs:create", dict(
        name="copilot-usage-snapshot",
        description="Suppress daily 06:00 UTC snapshot cron during tab-menu fixture",
        workerType="exec",
        config=dict(command="__copilot_snapshot__", timeout=3_600_000),
    ))
    run_id = github.mutate(backend, "runs:create", dict(
        jobId=job_id,
        triggeredBy="schedule",
    ))
    github.mutate(backend, "runs:markRunning", dict(id=run_id))


def qualify(executable, output, session, version, backend, api):
    binary = github.installed_binary(executable, version)
    config = fixture(output, "dark")

    def configure(value):
        value["github"]["accounts"] = [dict(username=user, org="fixture-org") for user in ACCOUNTS]
        value["native"]["activeSection"] = "github"
        # The large Dashboard pass waits for this card's "PRs Viewed" label.
        value["ui"]["dashboardCards"]["workspace-pulse"] = True
    terminal.write_config(config, configure)
    (output / "github-fixture.allow").write_text("hs-buddy native GitHub qualification v1")
    suppress_daily_snapshot_cron(backend)
    for user in ACCOUNTS:
        github.mutate(backend, "githubAccounts:create", dict(username=user, org="fixture-org"))
    driver = settings.Driver(executable, output, session, backend, CHECKOUT)
    baseline, journal = backend.query("buddyStats:get"), {}

    def drive(name, actions):
        # A pass that quits on the Dashboard saves it as the next launch's
        # section; every pass must start in the GitHub view, on My PRs. The
        # Dashboard is "no section", and the app then omits the whole
        # `native` object from the file (Ubuntu, run 44854538756).
        terminal.write_config(config, lambda value: value.setdefault("native", {}).update(activeSection="github"))
        terminal.write_config(config, lambda value: value.setdefault("ui", {}).update(paneSizes=list(PANE_SIZES)))
        return measured(driver, backend, baseline, name, actions, journal)
    check_dismissed(drive("menu-dark", dismissed_actions("dark", False)), "dark", False)
    check_commands(drive("commands-dark", command_actions()))
    use_light_theme(config, output)
    check_dismissed(drive("menu-light", dismissed_actions("light", True)), "light", True)
    require_reads_only(api.requests)
    (output / "requests.json").write_text(json.dumps(api.requests, indent=2), encoding="utf-8")
    (output / "backend-activity.json").write_text(json.dumps(dict(counters=COUNTERS, before=baseline, passes=journal),
        indent=2), encoding="utf-8")
    (output / "qualification.json").write_text(json.dumps(dict(result="passed", version=version, session=session,
        **binary, largeWindow=driver.large_size, desktopUi=True,
        dataSource="Synthetic loopback GitHub API with fake credentials and an isolated anonymous Convex deployment",
        checks=["three workspace tabs", "right-click menu on an inactive tab", "active tab unchanged by the menu",
            "Escape dismissal leaves every tab", "Close to the Right closes later tabs and is inert on the last tab",
            "Close Others closes the other tabs and is inert on the only tab", "interaction recordings",
            "only repository-list activity in any pass", "one Dashboard open and one closed session per launch",
            "no GitHub write",
            f"dark {driver.large_size[0]}x{driver.large_size[1]}", "light 900x650"]),
        indent=2), encoding="utf-8")


def main():
    # Check the host before argparse, filesystem access, or any input.
    require_runner()
    parser = argparse.ArgumentParser()
    parser.add_argument("--executable", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--session", choices=("windows", "macos", "x11"), required=True)
    parser.add_argument("--version", required=True)
    args = parser.parse_args()
    output = terminal.owned_output(args.output)
    executable = args.executable.resolve(strict=True)
    with settings.SettingsBackend(CHECKOUT) as backend, github.GitHubBackend() as api, \
            github.fixture_environment(api.url):
        try:
            qualify(executable, output, args.session, args.version, backend, api)
        except Exception as failure:
            github.preserve_failed_requests(output, api.requests, failure)
            raise


if __name__ == "__main__":
    main()

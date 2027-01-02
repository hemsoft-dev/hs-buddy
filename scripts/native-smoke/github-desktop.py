"""Exercise an installed release with two synthetic accounts on an owned desktop."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import sys
import os
from pathlib import Path
import urllib.request
import wave

from desktop import fixture, require_closed_sessions, require_version
import importlib.util

HERE = Path(__file__).resolve().parent


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), HERE / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


settings = load("settings-desktop")
github_backend = load("github-backend")
GitHubBackend = github_backend.GitHubBackend
sidebar_layout = load("sidebar-layout")


@contextmanager
def fixture_environment(endpoint):
    changes = dict(BUDDY_GITHUB_FIXTURE="1", BUDDY_GITHUB_FIXTURE_URL=endpoint)
    saved = {key: os.environ.get(key) for key in changes}
    try:
        os.environ.update(changes)
        yield
    finally:
        for key, value in saved.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value


def mutate(backend, path, arguments):
    payload = json.dumps(dict(path=path, args=arguments, format="json")).encode()
    request = urllib.request.Request(backend.url + "/api/mutation", data=payload, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(request, timeout=10) as response:
        result = json.load(response)
    if result.get("status") != "success":
        raise RuntimeError("The disposable Convex fixture mutation failed")
    return result["value"]


def reset_section(config):
    value = json.loads(config.read_text(encoding="utf-8-sig"))
    value["native"]["activeSection"] = "github"
    config.write_text(json.dumps(value), encoding="utf-8")


def require_activity(backend, before, expected, launches=None):
    """Exact counter deltas; with `launches`, also that many closed sessions."""
    after = backend.query("buddyStats:get")
    observed = {field: after.get(field, 0) - before.get(field, 0) for field in expected}
    if observed != expected:
        raise RuntimeError(f"Native PR-list activity differs from explicit opens: {observed}, expected {expected}")
    if launches is not None:
        require_closed_sessions(before, after, launches)
    return after


def installed_binary(executable, version):
    output = settings.run(executable, "--version")
    require_version(output, version)
    return dict(versionOutput=output, binarySha256=hashlib.sha256(executable.read_bytes()).hexdigest())


def analysis_images(path):
    yield from settings.ocr.analysis_images(path, settings.run)
    # Light-theme white text on saturated blue active sidebar rows (#0078D4)
    # drops out in plain grayscale negation; gamma 2.0 lifts the negated blue
    # fill while keeping white text dark and preserving red/black content text.
    boosted = path.with_suffix(".ocr-scale3-inverted-gamma2.png")
    settings.run("ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-i", path,
        "-vf", "scale=iw*3:ih*3:flags=neighbor,format=gray,negate,eq=gamma=2.0",
        "-frames:v", "1", boosted)
    yield boosted


def browser_analysis(path):
    # Keep already-qualified profiles first. Some Windows captures read zero
    # counts as Q-prefixed labels in every default layout. Only that missing
    # footer permits the existing Linux contrast profile; ambiguity and tool
    # failures still stop immediately. Use the selected profile for the body.
    smooth = sys.platform == "linux"
    dark_footer = False
    try:
        image = settings.ocr.status_content_image(path, settings.run, suffix=".browser-ocr.png", smooth_inverted=smooth)
    except settings.ocr.MissingStatusFooter:
        if sys.platform == "win32":
            smooth = True
            try:
                image = settings.ocr.status_content_image(path, settings.run, suffix=".browser-ocr.png", smooth_inverted=smooth)
            except settings.ocr.MissingStatusFooter:
                # A bright white WebView2 page over the Wave 1 dark status bar
                # (#9d9d9d on #181818) defeats global Tesseract binarization;
                # Windows native OCR reads the untouched capture's footer row cleanly.
                words = settings.ocr.recognize_windows(path)
                path.with_suffix(".footer-ocr-win32.json").write_text(json.dumps(words), encoding="utf-8")
                footer = settings.ocr.status_footer(words)
                if not footer:
                    raise
                bottom = int(footer["top"] - footer["height"] / 2)
                image = settings.ocr.crop_content_image(path, bottom, settings.run, ".browser-ocr.png")
                dark_footer = True
        else:
            # A bright white web page over the Wave 1 dark status bar (#9d9d9d on #181818)
            # can defeat default Tesseract binarization on Linux/macOS too; a 3x negated
            # gamma=0.45 pass darkens the inverted footer labels while keeping the bar light.
            gamma_footer = path.with_suffix(".footer-gamma.png")
            settings.run("ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-i", path,
                "-vf", "scale=iw*3:ih*3:flags=neighbor,format=gray,negate,eq=gamma=0.45",
                "-frames:v", "1", gamma_footer)
            footer = None
            for mode in (11, 3, 6):
                words = settings.ocr.recognize(gamma_footer, mode=mode)
                gamma_footer.with_suffix(f".footer-ocr-{mode}.json").write_text(json.dumps(words), encoding="utf-8")
                footer = settings.ocr.status_footer(words)
                if footer:
                    break
            if not footer:
                raise
            bottom = int((footer["top"] - footer["height"] / 2) / 3)
            image = settings.ocr.crop_content_image(path, bottom, settings.run, ".browser-ocr.png")
            dark_footer = True
    yield from settings.ocr.analysis_images(image, settings.run, smooth_inverted=smooth)
    if dark_footer or sys.platform in ("darwin", "win32"):
        # Muted dark-theme inactive tabs (#9d9d9d on #2d2d2d) above a bright white
        # web page wash out in plain grayscale negation; on macOS and Windows this
        # also happens when the status footer already read on the initial pass (#1113, #1171).
        boosted = image.with_suffix(".ocr-scale3-inverted-gamma.png")
        settings.run("ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-i", image,
            "-vf", "scale=iw*3:ih*3:flags=neighbor,format=gray,negate,eq=gamma=0.45",
            "-frames:v", "1", boosted)
        yield boosted


def has_marker(text, marker):
    """Whether OCR text holds one of a marker's `|` alternatives, compared as
    settings.verify_text compares: by words, or with the spaces dropped."""
    words = " ".join(text.casefold().split())
    compact = "".join(words.split())
    return any(" ".join(wanted.casefold().split()) in words or "".join(wanted.casefold().split()) in compact
        for wanted in marker.split("|"))


def check(path, *markers, absent=(), browser=False):
    """All markers in one OCR layout. A marker with `|` lists alternative
    readings, any one of which counts."""
    plain = [marker for marker in markers if "|" not in marker]
    alternatives = [marker for marker in markers if "|" in marker]
    missing = None
    for image in (browser_analysis(path) if browser else analysis_images(path)):
        for mode in (11, 3, 6):
            complete = True
            try:
                settings.verify_text(image, *plain, mode=mode)
            except settings.MissingVisibleText as failure:
                missing, complete = failure, False
            text = image.with_suffix(".ocr.txt").read_text(encoding="utf-8")
            for marker in alternatives:
                if complete and not has_marker(text, marker):
                    missing = settings.MissingVisibleText(f"Settings screenshot is missing {marker!r}")
                    complete = False
            for marker in absent:
                if marker.casefold() in text.casefold():
                    raise RuntimeError("Another account's fixture data remained visible")
            if complete:
                if image != path:
                    path.with_suffix(".ocr.txt").write_text(text, encoding="utf-8")
                return
    raise RuntimeError("GitHub screenshot does not show all required text in one OCR layout") from missing


# Normalized OCR words of the background PR sync item: "Syncing PR lists…",
# "Next sync 4m 12s", "Auto-refresh active" or "Auto-refresh off".
SYNC_WORDS = ("syncing", "sync", "autorefresh")


def verify_status_bar(words):
    """Require the assistant indicator, the brand and the PR sync item on the
    one native status footer row, not merely anywhere in the window."""
    ocr = settings.ocr
    footer = ocr.status_footer(words)
    if footer is None:
        raise RuntimeError("No native status footer is visible")
    row = {ocr.normalize(word["text"]) for word in words
        if abs(word["top"] - footer["top"]) <= footer["height"] / 2}
    missing = [name for name, present in (
        ("Copilot", "copilot" in row), ("Buddy", "buddy" in row),
        ("PR sync", any(word in row for word in SYNC_WORDS))) if not present]
    if missing:
        raise RuntimeError("Status footer is missing " + ", ".join(missing))


def check_status_bar(path):
    failure = None
    for image in analysis_images(path):
        for mode in (11, 3, 6):
            words = settings.ocr.recognize(image, mode)
            image.with_suffix(f".status-words-{mode}.json").write_text(json.dumps(words), encoding="utf-8")
            try:
                verify_status_bar(words)
            except settings.ocr.AmbiguousLabel:
                raise
            except RuntimeError as error:
                failure = error
                continue
            return
    if sys.platform == "darwin" and os.environ.get("BUDDY_SETTINGS_OCR_HELPER"):
        words = settings.ocr.recognize_macos(path)
        path.with_suffix(".status-words-darwin.json").write_text(json.dumps(words), encoding="utf-8")
        try:
            verify_status_bar(words)
        except settings.ocr.AmbiguousLabel:
            raise
        except RuntimeError as error:
            failure = error
        else:
            return
    raise RuntimeError("Screenshot does not show the status bar items in one OCR layout") from failure


def check_column(path, anchor, *markers):
    missing = None
    wanted = [" ".join(marker.split()).casefold() for marker in markers]
    for image in analysis_images(path):
        for mode in (11, 3, 6):
            # Each attempt uses one engine/layout. Engine and IO errors remain
            # failures, and a competing visible anchor cannot be retried away.
            words = settings.ocr.recognize(image, mode)
            image.with_suffix(f".column-words-{mode}.json").write_text(json.dumps(words), encoding="utf-8")
            try:
                text = settings.ocr.column_text(words, anchor)
            except settings.ocr.AmbiguousLabel:
                raise
            except RuntimeError as failure:
                missing = failure
                continue
            image.with_suffix(f".column-ocr-{mode}.txt").write_text(text, encoding="utf-8")
            normalized = " ".join(text.split()).casefold()
            if all(marker in normalized for marker in wanted):
                path.with_suffix(".column-ocr.txt").write_text(text, encoding="utf-8")
                return
            missing = settings.MissingVisibleText("The visible detail column is missing required text")
    raise RuntimeError("The screenshot does not show all required text in one OCR column layout") from missing


def require_second_account_detail_reads(requests):
    """Opening #9 from the merged PR list must read it strictly as fixture-two.
    `github-backend.py` records each GraphQL query up to its first `(`.
    """
    pr9_reads = [
        request for request in requests
        if request.get("query", "").strip() == "query NativePull"
        and (request.get("variables") or {}).get("number") == 9
    ]
    if not any(request.get("account") == "fixture-two" for request in pr9_reads):
        raise RuntimeError("Opening #9 from the merged PR list did not load it as fixture-two")
    if any(request.get("account") == "fixture-one" for request in pr9_reads):
        raise RuntimeError("Opening #9 from the merged PR list leaked a request to fixture-one")


def verify_detail_requests(requests):
    reads = [request for request in requests if request.get("account") == "fixture-one"]
    for operation in ("NativePullComments", "NativePullReviews", "NativePullCommits",
            "NativePullThreads", "NativeThreadComments"):
        if not any(operation in request.get("query", "") for request in reads):
            raise RuntimeError(f"Installed PR navigation did not load {operation}")
    for path in ("/pulls/7/files", "/check-runs", "/statuses", "/issues/7/timeline"):
        if not any(request.get("method") == "GET" and path in request.get("path", "") for request in reads):
            raise RuntimeError(f"Installed PR navigation did not load {path}")


def preserve_failed_requests(output, requests, failure):
    try:
        if output.is_dir():
            (output / "requests.json").write_text(json.dumps(requests, indent=2), encoding="utf-8")
    except Exception as diagnostic_error:
        failure.add_note(f"Request diagnostic failed: {type(diagnostic_error).__name__}")


def qualify_review_sound(driver, config, output, api):
    """Capture completion with isolated settings, never a production account.

    Headless native tests prove sound-request counts. This capture proves the
    installed review transition, not physical speaker output on a hosted VM.
    """
    sound = output / "review-complete.wav"
    with wave.open(str(sound), "wb") as audio:
        audio.setnchannels(1)
        audio.setsampwidth(2)
        audio.setframerate(8000)
        audio.writeframes(b"\0\0" * 800)
    saved = json.loads(config.read_text(encoding="utf-8-sig"))
    initial_notifications = saved.get("notifications", {})
    saved["notifications"] = dict(initial_notifications,
        playSoundOnReviewComplete=True, reviewCompleteSoundPath=str(sound.resolve()))
    saved["native"]["activeSection"] = "github"
    config.write_text(json.dumps(saved), encoding="utf-8")
    start = len(api.requests)
    try:
        actions = [
            ("sidebar", "My PRs"), ("content", "Filters & navigation"),
            ("input", "Filter loaded items", "First private"),
            ("content", "#7 First private navigation review"),
            ("content", "Request CodeRabbit…"), ("content", "Confirm action"),
            # Native monitoring polls every 20 seconds. This bounded wait is
            # inside the disposable installed fixture, not an agent CI loop.
            ("sleep", 22), ("wait_content", "a new or updated review is available"),
            ("capture", "review-completed-dark"),
        ]
        if driver.session == "x11":
            # The preceding activity pass retained this tab. Restore it
            # above Dashboard's tooltip, which can cover the sidebar label.
            actions[0] = ("workspace", "My PRs")
        elif driver.session == "macos":
            # The hosted Mac capture also retains My PRs, but Dashboard's
            # tooltip covers its sidebar label. Require the restored PR row
            # before filtering; this completion fixture needs no list reopen.
            actions[0] = ("wait_content", "#7 First private navigation review")
        capture = driver.drive("review-completion-dark", actions, record=True)
        requests = [request for request in api.requests[start:]
            if request["method"] == "POST" and request["path"].endswith("/issues/7/comments")]
        if len(requests) != 1 or requests[0]["account"] != "fixture-one" or requests[0]["body"] != dict(body="@coderabbitai full review"):
            raise RuntimeError("Review completion must follow exactly one scoped synthetic review request")
        check(capture / "review-completed-dark.png", "CodeRabbit", "review is available")
    finally:
        current = json.loads(config.read_text(encoding="utf-8-sig"))
        current["notifications"] = initial_notifications
        config.write_text(json.dumps(current), encoding="utf-8")


def remove_personal_account(config, backend, identity, primary):
    """Undo qualify_workbench's fixture changes: the local configuration
    first, then the Convex account if it was created. Every step runs. A
    cleanup failure is raised when the scene passed, and is otherwise a note
    on the scene's own error, which still propagates."""
    failures = []
    try:
        value = json.loads(config.read_text(encoding="utf-8-sig"))
        value["github"]["accounts"] = [account for account in value["github"]["accounts"]
            if account.get("org") != github_backend.PERSON]
        config.write_text(json.dumps(value), encoding="utf-8")
    except Exception as error:
        failures.append(("Fixture configuration restore", error))
    if identity is not None:
        try:
            mutate(backend, "githubAccounts:remove", dict(id=identity))
        except Exception as error:
            failures.append(("Fixture account removal", error))
    if not failures:
        return
    if primary is None:
        _, error = failures[0]
        for label, other in failures[1:]:
            error.add_note(f"{label} also failed: {type(other).__name__}")
        raise error
    for label, error in failures:
        primary.add_note(f"{label} failed: {type(error).__name__}")


def qualify_workbench(driver, config, backend):
    """ActiveRepositoriesSection.tsx: a personal namespace's overview ranks
    its recent issues and PRs. The organization fixture never shows it, so a
    third account opens the synthetic User namespace, then is removed again."""
    personal = dict(username="fixture-one", org=github_backend.PERSON)
    identity = None
    try:
        value = json.loads(config.read_text(encoding="utf-8-sig"))
        value["github"]["accounts"].append(personal)
        value["native"]["activeSection"] = "github"
        config.write_text(json.dumps(value), encoding="utf-8")
        # Native mirrors Convex's accounts at launch, so the account is created there too.
        identity = mutate(backend, "githubAccounts:create", personal)
        workbench = driver.drive("workbench-dark", [
            ("content", "Filters & navigation"),
            ("content", github_backend.PERSON + " / fixture-one"), ("content", "Organization"),
            ("wait_content", "Current workbench"),
            # The section sits above the repository list; its cards may be below the fold.
            ("wait_scroll_text", github_backend.WORKBENCH_ISSUE, "Current workbench"),
            ("capture", "workbench-dark"),
            # Later scenes start from the organization namespace.
            ("content", "fixture-org / fixture-one"), ("sleep", 1),
        ])
        # Checked before cleanup, so a failed cleanup is a note on this error
        # rather than hiding it.
        check(workbench / "workbench-dark.png", "Current workbench", "workbench-demo", github_backend.WORKBENCH_ISSUE)
    finally:
        remove_personal_account(config, backend, identity, sys.exc_info()[1])


# PRItem.tsx and PRContextMenu.tsx: a PR list row's Approve button and its
# right-click menu. Needs Review lists only the unapproved #8 (see the
# activity pass), so its row has the one Approve button on screen.
LIST_ROW = "#8 Paginated fixture follow-up"
# The open menu covers the end of the row title (run 45812387690 on Ubuntu read
# "#8 paginated fixture follow: un"), so its capture checks only the start.
LIST_ROW_UNDER_MENU = "#8 Paginated"
# Electron's menu entries, in Electron's order. The navigation pass
# bookmarked native-demo, so the repository entry offers to remove it.
# Tesseract read "AI" as "al" in every layout of that capture. The fixture's
# #8 lists one review thread, so Address Unresolved Comments is offered.
# Sans-serif "AI" has no visible difference between I and l, and sparse
# Tesseract reads the tab as "Al Reviews" on Ubuntu (run 46401332644), as it
# reads the list menu's "Request AI Review" (LIST_MENU).
AI_REVIEWS_TAB = "AI Reviews|Al Reviews"
LIST_MENU = ("Request AI Review|Request al Review", "Request Copilot Review", "Address Unresolved",
    "Approve", "Copy Link", "Unbookmark native-demo")
ADDRESS_ENTRY = "Address Unresolved Comments"
# The assistant's queued block. The scene's account has no Copilot sign-in on
# the runner, so the turn is refused before the session accepts it and the
# payload stays queued (J3): its header names the pull request, and its note
# the path of #8's unresolved thread, which no other fixture PR has.
QUEUED = "Queued prompt"
ADDRESS_THREAD_PATH = github_backend.ADDRESS_PATH.rsplit("/", 1)[1]


def list_menu_actions(theme):
    return [("sidebar", "Needs Review"), ("wait_content", LIST_ROW),
        ("content_menu", LIST_ROW), ("wait_text", "Copy Link"),
        ("capture", f"pr-list-context-menu-{theme}"), ("key", "Escape"), ("sleep", 1)]


def address_comments_actions():
    """Right-click #8, choose Address Unresolved Comments, and wait for the
    opened assistant's queued block with #8's payload. The turn, as
    fixture-one, is refused at sign-in, so the payload stays queued."""
    return [("sidebar", "Needs Review"), ("wait_content", LIST_ROW),
        ("content_menu", LIST_ROW), ("wait_text", ADDRESS_ENTRY), ("content", ADDRESS_ENTRY),
        # The note's path is one OCR word with its parenthesis and folder,
        # so the wait is on the header and the capture is checked for it.
        ("wait_text", QUEUED), ("sleep", 2),
        ("capture", "address-comments-dark")]


def graphql_operation(request):
    """'query' or 'mutation': the fixture records each GraphQL request's text
    up to its first parenthesis, which starts with the operation type."""
    return request.get("query", "").strip().split(" ", 1)[0]


def require_address_reads(requests):
    """The entry reads #8's thread states, then the comments of its one
    unresolved thread only, as the listed account, and writes nothing."""
    states = [request for request in requests if "NativeAddressThreads" in request.get("query", "")]
    if not states or any(request["account"] != "fixture-one"
            or request.get("variables", {}) != dict(owner="fixture-org", repo="native-demo", number=8, after=None)
            for request in states):
        raise RuntimeError("Address Unresolved Comments did not read #8's review threads as the listed account")
    comments = [request for request in requests if "NativeAddressThreadComments" in request.get("query", "")]
    if not comments or any(request["account"] != "fixture-one"
            or (request.get("variables") or {}).get("id") != github_backend.ADDRESS_THREAD for request in comments):
        raise RuntimeError("Address Unresolved Comments read comments other than #8's unresolved thread")
    if any(request["method"] != "GET" and request["path"] != "/graphql" for request in requests):
        raise RuntimeError("Address Unresolved Comments wrote to GitHub")
    if any(request["path"] == "/graphql" and graphql_operation(request) != "query" for request in requests):
        raise RuntimeError("Address Unresolved Comments wrote to GitHub through a GraphQL mutation")


def qualify_address_comments(driver, config, api):
    """Send #8's unresolved comments to the assistant from the row menu. The
    configuration, which the opened assistant changes, is restored."""
    saved = config.read_text(encoding="utf-8-sig")
    start = len(api.requests)
    try:
        reset_section(config)
        directory = driver.drive("address-comments-dark", address_comments_actions(), record=True)
        capture = directory / "address-comments-dark.png"
        check(capture, "Copilot Assistant", QUEUED)
        # The path must be in the queued block itself: the status line above
        # it repeats the path, so only the block's column is read.
        check_column(capture, QUEUED, QUEUED, ADDRESS_THREAD_PATH)
        require_address_reads(api.requests[start:])
    finally:
        config.write_text(saved, encoding="utf-8")


# IssueContextMenu.tsx: an issue list row's right-click menu, in Electron's
# order. The fixture's only open issue is #11; the menu covers the end of its
# title, so its capture checks only the start.
ISSUE_ROW = "#11 Fixture keyboard follow-up"
ISSUE_ROW_UNDER_MENU = "#11 Fixture"
ISSUE_MENU = ("View Details", "Start Ralph Loop", "Copy Link", "Open on GitHub")
RALPH_ENTRY = "Start Ralph Loop…"
# The Ralph form the entry opens after reading #11 as the list's account: as
# the issue page's handoff, the prompt quotes the issue's body, so the user
# reviews it before Launch, and the branch is fix/issue-11. The fixture
# serves #11's body (github_backend.issue); the prompt field shows at least
# five lines, as Electron's rows=5 textarea does, so the body's line is on
# screen.
ISSUE_BODY = "Synthetic issue body"
RALPH_FORM_HEADER = ("Ralph Loop", "Launch", "Fix GitHub Issue #11", "fix/issue-11")
RALPH_FORM = (*RALPH_FORM_HEADER, ISSUE_BODY)


def issue_menu_actions(theme):
    return [("content", "Filters & navigation"), ("content", "Repositories"),
        ("content", "fixture-org/native-demo"), ("tab", "Open issues"),
        ("wait_content", ISSUE_ROW), ("content_menu", ISSUE_ROW), ("wait_text", "Copy Link"),
        ("capture", f"issue-row-menu-{theme}")]


def require_issue_read(requests):
    """Start Ralph Loop read #11 itself, as the listed account."""
    if not any(request["method"] == "GET" and request["account"] == "fixture-one"
            and request["path"] == "/repos/fixture-org/native-demo/issues/11" for request in requests):
        raise RuntimeError("Start Ralph Loop did not read #11 as the listed account")


def qualify_issue_row_menu(driver, config, api, theme="dark"):
    """Right-click an issue list row for Electron's menu; in the dark pass,
    choose Start Ralph Loop and check the Ralph form it opens, pre-filled for
    #11 with its body, read as the list's account. Nothing is launched and
    nothing is written to GitHub. The configuration, which the opened Ralph
    section changes, is restored."""
    saved = config.read_text(encoding="utf-8-sig")
    start = len(api.requests)
    try:
        reset_section(config)
        actions = issue_menu_actions(theme)
        if theme == "dark":
            # Content scope: the workspace tab "Launch Ralph" also reads
            # "Launch" (Windows run 46387294547), the form's button only below it.
            # With the Ralph sidebar open, the 5-line prompt body can sit below
            # Windows' 788px viewport, so verify the header and scroll to the body.
            actions += [("content", RALPH_ENTRY), ("wait_content", "Launch"), ("sleep", 1),
                ("capture", "issue-row-ralph-dark"),
                ("wait_scroll_text", ISSUE_BODY), ("capture", "issue-row-ralph-body-dark")]
        else:
            actions += [("key", "Escape"), ("sleep", 1)]
        directory = driver.drive(f"issue-row-menu-{theme}", actions, record=theme == "dark")
        check(directory / f"issue-row-menu-{theme}.png", ISSUE_ROW_UNDER_MENU, *ISSUE_MENU)
        if theme == "dark":
            check(directory / "issue-row-ralph-dark.png", *RALPH_FORM_HEADER)
            check(directory / "issue-row-ralph-body-dark.png", "Fix GitHub Issue #11", ISSUE_BODY)
        if any(request["method"] != "GET" and request["path"] != "/graphql" for request in api.requests[start:]):
            raise RuntimeError("The issue row menu wrote to GitHub")
        if any(request["path"] == "/graphql" and graphql_operation(request) != "query"
                for request in api.requests[start:]):
            raise RuntimeError("The issue row menu wrote to GitHub through a GraphQL mutation")
        if theme == "dark":
            require_issue_read(api.requests[start:])
    finally:
        config.write_text(saved, encoding="utf-8")


# PRReviewsPanel.tsx and PRThreadsPanel.tsx: #8's saved AI review run,
# seeded in the scene's Convex deployment. Its reviewed head is not the
# fixture's head, so the Conversation banner says Refresh needed. Letters
# only, so OCR reads the 12 characters Electron shows.
AI_REVIEW_HEAD = "deadbeefcafe" + "0" * 28
AI_REVIEW_SHORT = AI_REVIEW_HEAD[:12]
AI_REVIEW_ANSWER = "Synthetic saved AI review of the paginated fixture."


def seed_ai_review(backend):
    """One completed pr-review result for #8 and its prReviewRuns row, as a
    native review saves them, with #8's thread counts (one unresolved of two)."""
    url = "https://github.com/" + github_backend.REPO + "/pull/8"
    metadata = dict(owner="fixture-org", repo="native-demo", prNumber=8, prUrl=url,
        prTitle="Paginated fixture follow-up", ghAccount="fixture-one", reviewedHeadSha=AI_REVIEW_HEAD)
    result = mutate(backend, "copilotResults:create", dict(prompt="Synthetic review prompt",
        category="pr-review", metadata=metadata))
    mutate(backend, "copilotResults:complete", dict(id=result, result=AI_REVIEW_ANSWER, model="fixture-model"))
    mutate(backend, "prReviewRuns:create", dict(owner="fixture-org", repo="native-demo", prNumber=8,
        prUrl=url, prTitle="Paginated fixture follow-up", resultId=result, prompt="Synthetic review prompt",
        model="fixture-model", ghAccount="fixture-one", reviewedHeadSha=AI_REVIEW_HEAD,
        reviewedThreadStats=dict(total=2, unresolved=1, outdated=0)))
    mutate(backend, "prReviewRuns:completeByResult", dict(resultId=result, model="fixture-model"))
    return result


def ai_reviews_actions(theme):
    """Open #8 from Needs Review, its AI Reviews tab, and in the dark pass
    its Conversation tab's Last AI review banner."""
    actions = [("sidebar", "Needs Review"), ("wait_content", LIST_ROW), ("content", LIST_ROW),
        # The run's row sits below the summary, at the fold of a 1200x820
        # window (Ubuntu, run 46411525304): scroll the pane to it.
        ("tab", AI_REVIEWS_TAB), ("wait_content", "Latest completed"),
        ("wait_scroll_text", "Open review result", "Latest completed"), ("capture", f"pr-ai-reviews-{theme}")]
    if theme == "dark":
        # The banner is read after the page: wait for its verdict, not the
        # "Loading the last AI review…" line before it.
        # Windows keeps the pane's scroll position across tabs (run
        # 46421160483 returned at the last comment): scroll to the PR's
        # description first, then reveal the banner below its actions in
        # small steps. A 1200-unit wait_scroll_text step overshot it to the
        # last comment (run 46436646786).
        actions += [("tab", "Conversation"), ("wait_scroll_up", "Nudge author…"),
            # Reveal down to the banner's buttons, below its verdict: on macOS
            # the verdict alone left Open review below the fold (46451370330).
            ("reveal_text", "Open review", "Nudge author…"), ("wait_text", "Refresh needed"),
            ("capture", "pr-ai-review-banner-dark")]
    return actions


def require_ai_review_reads(requests):
    """The banner compares #8's thread counts as the shown account, and the
    pass writes nothing to GitHub."""
    reads = [request for request in requests if "NativeAiReviewThreads" in request.get("query", "")]
    target = dict(owner="fixture-org", repo="native-demo", number=8)
    if not reads or any(request["account"] != "fixture-one"
            or {key: (request.get("variables") or {}).get(key) for key in target} != target for request in reads):
        raise RuntimeError("The Last AI review banner did not read #8's review threads as the shown account")
    if any(request["method"] != "GET" and request["path"] != "/graphql" for request in requests):
        raise RuntimeError("The AI Reviews pass wrote to GitHub")
    if any(request["path"] == "/graphql" and graphql_operation(request) != "query" for request in requests):
        raise RuntimeError("The AI Reviews pass wrote to GitHub through a GraphQL mutation")


def qualify_ai_reviews(driver, config, backend, api, theme="dark"):
    """#8's AI Reviews tab lists its seeded run; in the dark pass the run is
    seeded first and the Conversation banner says Refresh needed."""
    saved = config.read_text(encoding="utf-8-sig")
    start = len(api.requests)
    try:
        if theme == "dark":
            seed_ai_review(backend)
        reset_section(config)
        directory = driver.drive(f"pr-ai-reviews-{theme}", ai_reviews_actions(theme), record=False)
        check(directory / f"pr-ai-reviews-{theme}.png", AI_REVIEWS_TAB, "Latest completed", AI_REVIEW_SHORT,
            "Open review result")
        if theme == "dark":
            check(directory / "pr-ai-review-banner-dark.png", "Last AI review|Last Al review", AI_REVIEW_SHORT, "Refresh needed",
                "Open review")
            require_ai_review_reads(api.requests[start:])
    finally:
        config.write_text(saved, encoding="utf-8")


def require_list_approval(requests):
    """Exactly one approval of #8 at the fixture's head, as fixture-one."""
    approvals = [request for request in requests
        if request["method"] == "POST" and request["path"].endswith("/pulls/8/reviews")]
    if (len(approvals) != 1 or approvals[0]["account"] != "fixture-one"
            or approvals[0]["body"] != dict(event="APPROVE", body="Approved", commit_id=github_backend.SHA)):
        raise RuntimeError("The list approval did not reach exactly the confirmed fixture PR and head")
    if any(request["method"] == "POST" and request["path"].endswith("/reviews") and request is not approvals[0]
            for request in requests):
        raise RuntimeError("The list approval approved another pull request")


def qualify_list_actions(driver, config, api, theme="dark"):
    """Right-click a PR list row for its menu; in the dark pass, also approve
    the row's PR through the confirmation. The configuration is restored."""
    saved = config.read_text(encoding="utf-8-sig")
    start = len(api.requests)
    try:
        reset_section(config)
        actions = list_menu_actions(theme)
        if theme == "dark":
            actions += [("content", "Approve…"), ("wait_content", "Confirm action"),
                ("content", "Confirm action"), ("wait_content", "Commit approved"),
                ("capture", "pr-list-approve-dark")]
        directory = driver.drive(f"pr-list-actions-{theme}", actions, record=theme == "dark")
        check(directory / f"pr-list-context-menu-{theme}.png", LIST_ROW_UNDER_MENU, *LIST_MENU)
        if theme == "dark":
            require_list_approval(api.requests[start:])
            check(directory / "pr-list-approve-dark.png", LIST_ROW, "Approved", "Commit approved")
    finally:
        config.write_text(saved, encoding="utf-8")


def qualify(executable, output, session, version, backend, api):
    # GitHub's route does not display a version label. Bind these captures to
    # the actual installed executable, also exercised by the base UI fixture.
    binary = installed_binary(executable, version)
    config = fixture(output, "dark")
    initial = json.loads(config.read_text())
    initial["github"]["accounts"] = [dict(username=user, org="fixture-org") for user in ("fixture-one", "fixture-two")]
    initial["native"]["activeSection"] = "github"
    initial["ui"]["dashboardCards"]["workspace-pulse"] = True
    config.write_text(json.dumps(initial))
    (output / "github-fixture.allow").write_text("hs-buddy native GitHub qualification v1")
    for user in ("fixture-one", "fixture-two"):
        mutate(backend, "githubAccounts:create", dict(username=user, org="fixture-org"))
    driver = settings.Driver(executable, output, session, backend, HERE.parent.parent)
    activity_before = backend.query("buddyStats:get")
    review = driver.drive("review-dark", [
        ("capture", "list-dark"), ("content", "Filters & navigation"),
        ("input", "Filter loaded items", "First private"),
        ("content", "List"), ("capture", "filter-list-dark"),
        ("sidebar", "Needs Review"), ("sidebar", "Recently Merged"), ("sidebar", "Needs a nudge"),
        ("sidebar", "My PRs"), ("sidebar", "My PRs"), ("input", "Filter loaded items", "First private"),
        ("content", "#7 First private navigation review"), ("tab", "Reviews"),
        ("tab", "Commits"), ("tab", "Checks"), ("tab", "Files"), ("wheel", -360), ("capture", "diff-dark"),
        ("tab", "History"), ("tab", "Review threads"), ("content", "src/navigation.rs"),
        # On macOS, "PR comment" and "Review comment..." are already visible at
        # the top of the Conversation tab; a coarse -180 wheel scrolls "PR comment"
        # above the scroll container's top clip edge.
        ("content", "Back"), ("tab", "Conversation"),
        *(() if session == "macos" else (("wheel", -180),)),
        ("input", "PR comment", "Installed native fixture comment"), ("content", "Review comment"),
        ("capture", "confirmation-dark"), ("content", "Confirm action"), ("sleep", 1),
        ("capture", "write-ack-dark"),
        # The acknowledgement also says Refresh. Identify the toolbar row.
        ("between", "Refresh", "Filter loaded items", "Conversation"),
    ], record=True)
    check(review / "list-dark.png", "First private", "Second private")
    check(review / "filter-list-dark.png", "First private", "List")
    check(review / "diff-dark.png", "navigation.rs", "native navigation", "Patch unavailable")
    check(review / "confirmation-dark.png", "Confirm as", "fixture-one", "Installed native fixture comment")
    check(review / "write-ack-dark.png", "Comment posted", "Refresh")
    verify_detail_requests(api.requests)
    writes = [request for request in api.requests if request["method"] == "POST" and request["path"].endswith("/issues/7/comments")]
    if len(writes) != 1 or writes[0]["account"] != "fixture-one" or writes[0]["body"] != dict(body="Installed native fixture comment"):
        raise RuntimeError("The observed confirmed write did not reach exactly the reviewed fixture account and PR")
    saved = json.loads(config.read_text(encoding="utf-8-sig"))
    if saved["native"]["github"]["viewModes"]["pr-list-my-prs"] != "list":
        raise RuntimeError("The native list preference was not persisted")
    if backend.query("settings:get")["viewModes"]["pr-list-my-prs"] != "list":
        raise RuntimeError("The native list preference did not reach Convex")

    # The Dashboard Electron opens at launch, five PR-list opens, then
    # Electron's openTab for the PR and seven section choices: Reviews,
    # Commits, Checks, Files, History, Review threads and Conversation.
    # Electron shows a review thread inside its PR page, and Back restores a
    # view, so neither counts.
    require_activity(backend, activity_before,
        dict(tabsOpened=14, prsViewed=2, prsReviewed=1, prsMergedWatched=1), launches=1)
    # A fresh installed process must retain the backend counters without
    # treating initial restoration, refresh or selecting a retained tab as opens.
    activity = driver.drive("activity-restored-dark", [
        ("sidebar", "Needs Review"), ("sidebar", "Needs Review"),
        ("workspace", "Dashboard"), ("workspace", "Needs Review"),
        ("content", "Filters & navigation"), ("content", "Refresh"),
        ("capture", "restored-sidebar-list-dark"), ("workspace", "My PRs"),
        ("capture", "restored-pr-list-dark"), ("workspace", "Dashboard"),
        ("wait_content", "PRs Viewed"), ("capture", "workspace-activity-dark"),
    ], record=True)
    # Two Needs Review opens and the second launch's Dashboard.
    activity_after = require_activity(backend, activity_before,
        dict(tabsOpened=17, prsViewed=2, prsReviewed=3, prsMergedWatched=1), launches=2)
    # The fixture's reviewed-by source marks #7 approved. Needs Review keeps
    # the unapproved #8 from its paginated assignee source instead.
    check(activity / "restored-sidebar-list-dark.png", "Needs Review", "#8 Paginated fixture follow-up")
    check(activity / "restored-pr-list-dark.png", "My PRs", "First private")
    # The drive's wait_content step located "PRs Viewed" on screen just before
    # this capture. Whole-frame Tesseract misses that small grey label on
    # Windows in every layout (runs 45074068390 and 45361405781) although the
    # card shows it, so the capture check proves the card and the counters are
    # proven by require_activity above.
    check(activity / "workspace-activity-dark.png", "Workspace Pulse")
    (output / "activity.json").write_text(json.dumps(dict(before=activity_before, after=activity_after,
        checks=["four explicit modes", "repeated current mode", "repeated loaded mode retained across tabs",
            "no refresh write", "no retained-tab write",
            "restart persistence", "one closed session per launch"]), indent=2))

    qualify_review_sound(driver, config, output, api)
    reset_section(config)
    navigation_before = backend.query("buddyStats:get")
    navigation = driver.drive("navigation-dark", [
        ("content", "Filters & navigation"), ("content", "Repositories"), ("content", "fixture-org/native-demo"), ("tab", "Commits"),
        ("content", "Improve native navigation"), ("content", "Back"), ("tab", "Open issues"),
        ("content", "#11 Fixture keyboard follow-up"), ("content", "Back"), ("tab", "Closed issues"),
        ("tab", "Open PRs"), ("tab", "Closed PRs"), ("tab", "Overview"), ("capture", "repository-dark"),
        ("content", "Bookmark repository"), ("sleep", 1),
        # Electron's sidebar filter: only the repository just bookmarked stays listed.
        ("content", "Repositories"), ("content", "Bookmarked only"),
        ("wait_content", "1 of 3 loaded repositories"), ("capture", "bookmarked-only-dark"),
        ("content", "People"), ("content", "fixture-author"), ("capture", "profile-dark"),
        ("content", "Favorite user"), ("tab", "Authored PRs"), ("tab", "Reviewed PRs"),
        ("tab", "Activity"), ("tab", "Team memberships"), ("content", "Native Team"),
        # RateLimitGauge.tsx: the overview header shows the remaining quota.
        ("content", "Organization"), ("wait_content", "resets"), ("capture", "organization-dark"),
    ])
    check(navigation / "repository-dark.png", "native-demo", "Languages", "Rust")
    check(navigation / "organization-dark.png", "4,321", "resets")
    check(navigation / "profile-dark.png", "Demo Contributor", "Contribution calendar")
    check(navigation / "bookmarked-only-dark.png", "1 of 3 loaded repositories", "native-demo",
        absent=("fixture-org/limited", "fixture-org/denied"))
    if json.loads(config.read_text(encoding="utf-8-sig"))["ui"].get("showBookmarkedOnly") is not True:
        raise RuntimeError("The bookmarked-only repository filter was not persisted")
    # The launch's Dashboard, then Electron's openTab for the repository, its
    # six tab choices, a commit, an issue, a user and the organization. People, a user's own tabs and a
    # team are Electron sidebar groups or page sections. Both repository-list
    # opens are organization expansions, which count reposBrowsed only.
    require_activity(backend, navigation_before, dict(tabsOpened=12, reposBrowsed=2,
        prsViewed=0, prsReviewed=0, prsMergedWatched=0), launches=1)
    bookmarks = backend.query("repoBookmarks:list")
    if not bookmarks:
        raise RuntimeError("The installed bookmark action did not reach Convex")
    if not any(b.get("owner") == "fixture-org" and b.get("repo") == "native-demo" and b.get("folder") == "fixture-org" for b in bookmarks):
        raise RuntimeError(f"Unexpected bookmark payload in Convex: {bookmarks!r}")
    if "fixture-org/fixture-author" not in json.loads(config.read_text(encoding="utf-8-sig"))["ui"]["favoriteUsers"]:
        raise RuntimeError("The installed favorite action was not persisted in Electron org/login format")
    qualify_workbench(driver, config, backend)
    qualify_list_actions(driver, config, api)
    qualify_address_comments(driver, config, api)
    qualify_issue_row_menu(driver, config, api)
    qualify_ai_reviews(driver, config, backend, api)

    # StatusBar.tsx: the assistant indicator and brand in the centre, and the
    # background sync item for the configured accounts' PR lists.
    value = json.loads(config.read_text(encoding="utf-8-sig"))
    value["ui"]["assistantOpen"] = True
    value["native"]["activeSection"] = "github"
    config.write_text(json.dumps(value), encoding="utf-8")
    status = driver.drive("status-bar-dark", [("sleep", 3), ("capture", "status-bar-dark")])
    check_status_bar(status / "status-bar-dark.png")
    value = json.loads(config.read_text(encoding="utf-8-sig"))
    value["ui"]["assistantOpen"] = False
    config.write_text(json.dumps(value), encoding="utf-8")

    # The sidebar split from ui.paneSizes, a divider drag saved to it, and
    # the root zoom from ui.zoomLevel, measured from the captures' pixels.
    layout = sidebar_layout.qualify(driver, config, check, settings.run)
    (output / "sidebar-layout.json").write_text(json.dumps(layout, indent=2), encoding="utf-8")

    light_template = output / "light-template"
    light_config = fixture(light_template, "light")
    value = json.loads(config.read_text(encoding="utf-8-sig"))
    value["ui"].update(json.loads(light_config.read_text())["ui"])
    # Later scenes open repositories that are not bookmarked.
    value["ui"]["showBookmarkedOnly"] = False
    value["native"]["activeSection"] = "github"
    config.write_text(json.dumps(value))
    light_start = len(api.requests)
    light = driver.drive("accounts-light", [
        ("resize", 900, 650), ("content", "Filters & navigation"),
        ("input", "Filter loaded items", "First private"),
        ("key", "Tab"), ("key", "Return"), ("sleep", 1), ("capture", "compact-keyboard-light"),
        # Keep fixture-one selected while clearing the filter so opening #9 proves
        # the rendered title button routes via row.account (fixture-two), not self.account.
        ("resize", 1200, 820), ("content", "fixture-org / fixture-one"), ("sleep", 1), ("capture", "second-account-light"),
        ("content", "#9 Second private navigation review"), ("wait_content", "Open on GitHub"), ("capture", "second-pr-detail-light"),
        ("content", "fixture-org / fixture-two"),
        ("content", "Repositories"), ("content", "fixture-org/limited"), ("capture", "rate-limit-light"),
        ("content", "Repositories"), ("content", "fixture-org/denied"), ("capture", "denied-light"),
    ])
    check(light / "second-account-light.png", "First private", "Second private", absent=("Installed native fixture comment",))
    check(light / "second-pr-detail-light.png", "Second private", absent=("First private", "Installed native fixture comment"))
    require_second_account_detail_reads(api.requests[light_start:])
    check(light / "rate-limit-light.png", "GitHub is limiting requests")
    check(light / "denied-light.png", "cannot access")
    check(light / "compact-keyboard-light.png", "My PRs", "First private")
    if json.loads(config.read_text(encoding="utf-8-sig"))["native"]["github"]["viewModes"]["pr-list-my-prs"] != "card":
        raise RuntimeError("Tab and Enter did not activate the native Cards view control")
    qualify_list_actions(driver, config, api, theme="light")
    qualify_issue_row_menu(driver, config, api, theme="light")
    qualify_ai_reviews(driver, config, backend, api, theme="light")

    # Partial auth failure (fixture-two rejected, fixture-one healthy): merged
    # My PRs keeps fixture-one's rows, drops fixture-two's rows, and warns.
    api.scenario = "auth"
    reset_section(config)
    partial_auth = driver.drive("partial-auth", [("sleep", 1), ("capture", "partial-auth-light")])
    check(partial_auth / "partial-auth-light.png", "First private", "Sign in to GitHub CLI", absent=("Second private",))
    # Total auth failure (all configured accounts rejected): full-page auth error.
    api.scenario = "auth-all"
    reset_section(config)
    missing = driver.drive("missing-auth", [("sleep", 1), ("capture", "missing-auth-light")])
    check(missing / "missing-auth-light.png", "Sign in to GitHub CLI", absent=("First private", "Second private"))
    api.scenario = "empty"
    reset_section(config)
    empty = driver.drive("empty", [("capture", "empty-light")])
    check(empty / "empty-light.png", "No pull requests found")
    (output / "requests.json").write_text(json.dumps(api.requests, indent=2))
    (output / "qualification.json").write_text(json.dumps(dict(result="passed", version=version, session=session,
        **binary, largeWindow=driver.large_size,
        dataSource="Synthetic loopback GitHub API with fake credentials and an isolated anonymous Convex deployment",
        checks=["four PR modes", "PR-list activity and restart persistence", "filter and card/list persistence", "all PR detail tabs", "confirmed scoped fixture comment", "monitored synthetic review completion with sound enabled; no speaker-output claim",
            "PR list row menu (dark and light)", "confirmed approval from a PR list row",
            "Address Unresolved Comments sent to the assistant",
            "issue list row menu (dark and light)", "Start Ralph Loop from an issue row opens the pre-filled form",
            "PR AI Reviews tab lists a saved run (dark and light)", "Last AI review banner says Refresh needed",
            "repository/commit/issue navigation", "profile/calendar/teams", "organization rate-limit gauge", "personal-namespace current workbench", "status bar assistant, brand and PR sync items",
            "sidebar width from ui.paneSizes", "divider drag saved to ui.paneSizes", "ui.zoomLevel 125 root zoom", "Convex bookmark and favorite",
            "GitHub view and repository-list activity", "bookmarked-only repository filter",
            "two-account data separation", "missing auth", "rate limit", "denial", "empty", "light/dark", "keyboard Tab", "compact window"]), indent=2))


def main():
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("BUDDY_SETTINGS_FIXTURE") != "1":
        raise RuntimeError("Installed GitHub qualification requires a disposable GitHub Actions runner")
    parser = argparse.ArgumentParser()
    parser.add_argument("--executable", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--session", choices=("windows", "macos", "x11"), required=True)
    parser.add_argument("--version", required=True)
    args = parser.parse_args()
    output = args.output.resolve()
    if output.exists() or not output.is_relative_to(Path(os.environ["RUNNER_TEMP"]).resolve()):
        raise RuntimeError("A fresh owned runner output directory is required")
    with settings.SettingsBackend(HERE.parent.parent) as backend, GitHubBackend() as api, fixture_environment(api.url):
        try:
            qualify(args.executable.resolve(strict=True), output, args.session, args.version, backend, api)
        except Exception as failure:
            preserve_failed_requests(output, api.requests, failure)
            raise


if __name__ == "__main__":
    main()

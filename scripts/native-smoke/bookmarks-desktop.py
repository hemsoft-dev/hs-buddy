"""Installed Bookmarks on disposable CI desktops: categorized list, editor, delete, failure.

The scene also opens the Insights pages, which share this area's parity page:
Electron's Insights sidebar lists Productivity and Activity, and each opens its
own tab on the router's coming-soon page.

Bookmarks live in the same disposable anonymous Convex deployment the Settings and
GitHub qualifications use, seeded through the incumbent `bookmarks:create` function.
Nothing is opened in a browser and no page title is fetched: the editor is driven by
typing, and Open is covered by the headless view tests. The failure state comes from
a loopback port with nothing listening.
"""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import socket
import types

from desktop import fixture

HERE = Path(__file__).resolve().parent
CHECKOUT = HERE.parent.parent

# url, title, category, tags, description
SEED = (
    ("https://doc.rust-lang.org/book/", "Rust Book", "Development/Rust", ["rust", "docs"], "The Rust programming language book"),
    ("https://www.gpui.rs/", "GPUI guide", "Development/Rust", ["gpui"], None),
    ("https://developer.mozilla.org/", "MDN reference", "Development/Web", ["web"], None),
    ("https://news.ycombinator.com/", "Morning news", "News", [], None),
    ("https://example.com/dark", "Old dark link", "Archive", [], None),
    ("https://example.com/light", "Old light link", "Archive", [], None),
)
THEMES = ("dark", "light")


def created(theme):
    """The bookmark each theme's pass adds; Convex refuses a URL twice in one category.

    Titles differ too: the light pass lists Reading after the dark pass added its
    own bookmark there, and one shared title is two matches for OCR."""
    return dict(url=f"https://example.org/native-guide-{theme}", title=f"{theme.capitalize()} native guide",
        category="Reading/Guides", tags=["native", "guide"])


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), HERE / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


terminal = load("terminal-desktop")
github = terminal.github
settings = terminal.settings


def require_runner():
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("BUDDY_SETTINGS_FIXTURE") != "1":
        raise RuntimeError("Bookmarks desktop qualification requires a disposable GitHub Actions runner")


def unreachable_url():
    """A loopback address with nothing listening: the native client fails at once."""
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return f"http://127.0.0.1:{probe.getsockname()[1]}"


def seed_arguments():
    for url, title, category, tags, description in SEED:
        arguments = dict(url=url, title=title, category=category)
        if tags:
            arguments["tags"] = tags
        if description:
            arguments["description"] = description
        yield arguments


def seed(backend):
    if backend.query("bookmarks:list") != []:
        raise RuntimeError("The disposable bookmark list is not empty")
    for arguments in seed_arguments():
        github.mutate(backend, "bookmarks:create", arguments)


def verify_backend(bookmarks, deleted):
    """The seeded bookmarks minus the deleted ones, plus the one added in each theme."""
    seeded = sorted((url, title) for url, title, *_ in SEED if title not in deleted)
    added = sorted((value["url"], value["title"]) for value in map(created, THEMES))
    found = sorted((item["url"], item["title"]) for item in bookmarks)
    if found != sorted(seeded + added):
        raise RuntimeError(f"Unexpected bookmarks after the exercise: {found}")
    for theme in THEMES:
        expected = created(theme)
        item = next(item for item in bookmarks if item["url"] == expected["url"])
        saved = {key: item.get(key) for key in expected}
        if saved != expected:
            raise RuntimeError(f"The {theme} pass's bookmark was saved as {saved}")


def add_and_delete(driver, theme, victim):
    """List, category, editor and delete confirm at the large size; list and editor compact."""
    new = created(theme)
    flow = driver.drive(f"bookmarks-{theme}", [
        ("wait_text", "Rust Book"), ("capture", f"list-{theme}"),
        ("content", "Development"), ("wait_text", "GPUI guide"), ("capture", f"category-{theme}"),
        ("content", "All bookmarks"), ("wait_text", "Morning news"),
        ("content", "Add"), ("wait_text", "New bookmark"),
        ("input", "URL", new["url"]), ("input", "Title", new["title"]),
        ("input", "Category", new["category"]), ("input", "Tags", ", ".join(new["tags"])),
        ("capture", f"editor-{theme}"),
        # The new bookmark lands at the end of the list, which may be below the
        # window's fold; its own category shows it whatever the window height.
        ("content", "Add bookmark"), ("wait_text", "Bookmark added."),
        ("content", "Reading"), ("wait_text", new["title"]), ("capture", f"added-{theme}"),
        ("content", "All bookmarks"), ("wait_text", "Morning news"),
        # `box` types at the middle of the input: `input` clicks beside the label,
        # which here is the search icon, and the text never reaches the editor.
        # Unlike `field`, it needs no Save button in the row (Mac anchors on one).
        ("box", "Search", victim), ("wait_text", victim),
        ("content", "Delete"), ("wait_text", "Confirm delete"), ("capture", f"delete-confirm-{theme}"),
        ("content", "Confirm delete"), ("wait_text", "Deleted"), ("capture", f"deleted-{theme}"),
        ("content", "Clear filters"), ("wait_text", "Rust Book"),
        ("resize", 900, 650), ("sleep", 1), ("capture", f"compact-list-{theme}"),
        ("content", "Add"), ("wait_text", "New bookmark"), ("capture", f"compact-editor-{theme}"),
        ("content", "Cancel"), ("wait_text", "Rust Book"),
    ], record=True)
    # The tree's root is checked where it isn't the selected row: Tesseract skipped
    # "All bookmarks" inside its light-theme focus ring on macOS (run 40643311321).
    github.check(flow / f"list-{theme}.png", "Bookmarks", "Development", "News",
        "Rust Book", "Morning news", "Open externally")
    # "GPUI guide" is waited for before this capture. Beside the card's icon,
    # Tesseract read its "GPUI" as "GPUL" or "GPU" in every layout of the
    # Windows light capture (run 45669020415), so Rust Book, the other Rust
    # bookmark under Development, stands for the category's cards here.
    # On Ubuntu, the category dropdown ellipsizes "In Development" to "In Develop...".
    github.check(flow / f"category-{theme}.png", "All bookmarks", "In Develop", "Rust", "Web", "Rust Book",
        "MDN reference", absent=("Morning news",))
    github.check(flow / f"editor-{theme}.png", "New bookmark", "URL", "Title", "Category", "Tags", "Add bookmark")
    # "Bookmark added." is waited for before Reading is chosen, which clears it;
    # the category heading, not the selected tree row, shows the filter.
    github.check(flow / f"added-{theme}.png", new["title"], "In Reading")
    github.check(flow / f"delete-confirm-{theme}.png", "Confirm delete", "permanently removed")
    github.check(flow / f"deleted-{theme}.png", "Deleted", absent=("Confirm delete",))
    github.check(flow / f"compact-list-{theme}.png", "Bookmarks", "Rust Book", "Search")
    github.check(flow / f"compact-editor-{theme}.png", "New bookmark", "URL", "Category")


def failure(driver, theme, compact):
    actions = [("wait_text", "Unable to load bookmarks")]
    if compact:
        actions.append(("resize", 900, 650))
    name = f"failure-{theme}" + ("-compact" if compact else "")
    actions += [("capture", name), ("content", "Retry"), ("sleep", 1), ("wait_text", "Unable to load bookmarks")]
    flow = driver.drive(name, actions, record=True)
    github.check(flow / f"{name}.png", "Unable to load bookmarks", "Convex", "Retry")


COMING_SOON = "This feature is coming soon"
PAGES = ("Productivity", "Activity")


def insights_actions(theme):
    """Launch on Insights, then open each page from its sidebar entry.

    Scenes start a section from the saved `native.activeSection`; the activity
    bar is icons only, with nothing for OCR to find. The launch opens the
    Productivity tab. Each click is content-scoped (below the tab row, above
    the footer) and names the page that is not shown: the shown page's name
    is also its heading, so only the other one is a single visible control.
    Activity opens a second tab; Productivity then selects its open tab. The
    dark pass also steps between both tabs by their labels in the tab row."""
    actions = [("wait_text", COMING_SOON),
        ("content", "Activity"), ("sleep", 1), ("wait_text", COMING_SOON), ("capture", f"insights-activity-{theme}"),
        ("content", "Productivity"), ("sleep", 1), ("wait_text", COMING_SOON),
        ("capture", f"insights-productivity-{theme}")]
    if theme == "dark":
        actions += [("workspace", "Activity"), ("sleep", 1), ("workspace", "Productivity"), ("sleep", 1),
            ("wait_text", COMING_SOON)]
    return actions


def content_heading(words):
    """The content pane's heading: the words above the coming-soon text, in its column.

    The sidebar lists both page names left of that column, and the tab row and
    footer are outside the content scope, so neither can stand in for it."""
    scoped = settings.ocr.content_words(words)
    body = settings.ocr.find_label(scoped, COMING_SOON)
    left = body["left"] - max(4, body["height"])
    above = [word for word in scoped if word["left"] >= left and word["top"] + word["height"] <= body["top"]
        and settings.ocr.normalize(word["text"])]
    return " ".join(word["text"] for word in sorted(above, key=lambda word: (word["top"], word["left"])))


def heading_is(words, page):
    heading = settings.ocr.normalize(content_heading(words))
    return heading == settings.ocr.normalize(page)


def check_heading(path, page):
    """One OCR layout shows `page`, and only `page`, as the content heading."""
    failure = None
    for image in github.analysis_images(path):
        for mode in (11, 3, 6):
            words = settings.ocr.recognize(image, mode)
            image.with_suffix(f".heading-words-{mode}.json").write_text(json.dumps(words), encoding="utf-8")
            try:
                if heading_is(words, page):
                    return
                failure = RuntimeError(f"The content heading reads {content_heading(words)!r}")
            except settings.ocr.AmbiguousLabel:
                raise
            except RuntimeError as error:
                failure = error
    raise RuntimeError(f"{path.name} does not show {page!r} as the content heading") from failure


def insights(driver, config, theme):
    terminal.write_config(config, lambda value: value["native"].update(activeSection="insights"))
    try:
        flow = driver.drive(f"insights-{theme}", insights_actions(theme), record=theme == "dark")
    finally:
        terminal.write_config(config, lambda value: value["native"].update(activeSection="bookmarks"))
    for page in PAGES:
        capture = flow / f"insights-{page.casefold()}-{theme}.png"
        # Both names are sidebar entries; the heading check names the page shown.
        github.check(capture, *PAGES, COMING_SOON)
        check_heading(capture, page)


def qualify(executable, output, session, version, backend):
    binary = github.installed_binary(executable, version)
    config = fixture(output, "dark")
    terminal.write_config(config, lambda value: value["native"].update(activeSection="bookmarks"))
    seed(backend)
    driver = settings.Driver(executable, output, session, backend, CHECKOUT)
    offline = settings.Driver(executable, output, session, types.SimpleNamespace(url=unreachable_url()), CHECKOUT)
    add_and_delete(driver, "dark", "Old dark link")
    failure(offline, "dark", compact=False)
    insights(driver, config, "dark")
    light = json.loads(fixture(config.parent / "light-template", "light").read_text())
    terminal.write_config(config, lambda value: value["ui"].update(light["ui"]))
    add_and_delete(driver, "light", "Old light link")
    failure(offline, "light", compact=True)
    insights(driver, config, "light")
    verify_backend(backend.query("bookmarks:list"), deleted={"Old dark link", "Old light link"})
    (output / "qualification.json").write_text(json.dumps(dict(result="passed", version=version, session=session,
        **binary, largeWindow=driver.large_size, desktopUi=True,
        dataSource="Installed app with an isolated anonymous Convex deployment seeded through bookmarks:create",
        checks=["categorized list and tree", "category filter", "add through the editor", "search",
            "delete confirm", "unreachable backend failure and retry", "compact window",
            "Insights Productivity and Activity tabs on the coming-soon page", "light/dark"]),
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
    with settings.SettingsBackend(CHECKOUT) as backend:
        qualify(executable, output, args.session, args.version, backend)


if __name__ == "__main__":
    main()

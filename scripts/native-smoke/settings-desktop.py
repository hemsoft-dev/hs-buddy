"""Qualify real installed settings against a disposable anonymous backend."""
import argparse
import base64
from contextlib import contextmanager, nullcontext
import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import struct
import sys
import time
import uuid
from receipt_clock import stamp

import colour_blocks
from desktop import ALT_KEYS, UnixWindow, encode_recording, finish_cleanup, fixture, isolated_cache, recording, run, mac_input_guard


HERE = Path(__file__).resolve().parent


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), HERE / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


ocr = load("settings-ocr")
SettingsBackend = load("settings-backend").SettingsBackend
OwnedMacInput = load("macos-input").OwnedMacInput
process_receive = load("macos-process-receive")
placement_compare = load("settings-placement")


@contextmanager
def unicode_clipboard(text):
    """Serve an exact UTF-8 selection only on an owned disposable X11 desktop."""
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("BUDDY_SETTINGS_FIXTURE") != "1" or sys.platform != "linux":
        raise RuntimeError("Unicode clipboard input requires a disposable Linux runner")
    if shutil.which("xclip") is None:
        raise RuntimeError("The Linux desktop fixture requires xclip; install its shared desktop test tools first")
    payload = text.encode("utf-8")
    if len(payload) > 32768:
        raise RuntimeError("Fixture clipboard text exceeds its bounded input size")
    # -quiet keeps the selection owner in the foreground, so it can be reaped.
    # https://github.com/astrand/xclip
    owner = subprocess.Popen(["xclip", "-selection", "clipboard", "-in", "-quiet"],
        stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    try:
        owner.stdin.write(payload)
        owner.stdin.close()
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if owner.poll() is not None:
                raise RuntimeError("The owned clipboard process exited before paste")
            try:
                current = subprocess.run(["xclip", "-selection", "clipboard", "-out"],
                    capture_output=True, timeout=1)
            except subprocess.TimeoutExpired:
                continue
            if current.returncode == 0 and current.stdout == payload:
                break
            time.sleep(0.05)
        else:
            raise RuntimeError("The owned clipboard did not offer the exact Unicode text")
        yield
    finally:
        primary = sys.exc_info()[1]
        def stop():
            try:
                if owner.poll() is None:
                    owner.terminate()
                try:
                    owner.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    owner.kill()
                    owner.wait(timeout=3)
            finally:
                owner.stdin.close()
                owner.stderr.close()
        finish_cleanup(stop, primary, "Unicode clipboard owner")


# Vision's boxes for an unchanged Mac window can differ by a pixel or two between captures;
# four captures that never matched exactly failed qualification on unrelated stages (#868).
STABLE_SLACK = 3


def stable(current, previous, slack=STABLE_SLACK):
    """Whether two OCR measurements name the same on-screen target.

    Numbers may differ by `slack` pixels; everything else (keys, nesting, text) must match.
    """
    if previous is None or current is None:
        return False
    if isinstance(current, dict) and isinstance(previous, dict):
        return current.keys() == previous.keys() and all(
            stable(current[key], previous[key], slack) for key in current)
    if isinstance(current, (int, float)) and isinstance(previous, (int, float)) \
            and not isinstance(current, bool) and not isinstance(previous, bool):
        return abs(current - previous) <= slack
    return current == previous


def record_measurement(directory, name, value, *, capture=None, raw=None, scope=None):
    """Bind each Mac measurement to its exact OCR input and raw window capture."""
    if not isinstance(directory, Path) or not directory.is_dir():
        return
    entry = dict(target=name, measurement=value)
    if scope is not None:
        entry["scope"] = scope
    if capture is not None and capture.is_file():
        token = "stability-" + uuid.uuid4().hex
        try:
            saved = directory / (token + "-ocr.png")
            shutil.copyfile(capture, saved)
            entry["ocrCapture"] = saved.name
            if raw is None or raw == capture:
                entry["rawCapture"] = saved.name
            elif raw.is_file():
                saved = directory / (token + "-raw.png")
                shutil.copyfile(raw, saved)
                entry["rawCapture"] = saved.name
            else:
                entry["captureError"] = "RawCaptureMissing"
            receipt = (raw or capture).with_suffix(".window.json")
            if receipt.is_file():
                saved = directory / (token + ".window.json")
                shutil.copyfile(receipt, saved)
                entry["windowReceipt"] = saved.name
        except OSError as error:
            # Diagnostics must not replace a stable target or its real failure.
            entry["captureError"] = type(error).__name__
    with (directory / "stability.jsonl").open("a", encoding="utf-8") as log:
        log.write(json.dumps(entry) + "\n")


def b64(value):
    return base64.b64encode(str(value).encode()).decode()


# Cold fixture discovery can use 95s preparation + 45s startup + 30s catalog
# request + 15s shutdown. Keep a bounded margin for filesystem cleanup/OCR.
MODEL_CATALOG_TIMEOUT = 200
# Text that appears only after a freshly launched child process starts (#913:
# a Ralph stub's pwsh took 36 s to start on the hosted Intel Mac). It shares
# the bounded cold-start wait with model discovery on every platform.
COLD_START_WAITS = ("wait_models", "wait_cold_start")
# Right-click one global workspace tab by its visible title, opening its menu.
SECONDARY_WORKSPACE = "workspace_menu"
# A Tempo grid cell located like "cell" and pressed with the secondary button.
SECONDARY_CELL = "cell_menu"
# Right-click one content label (a PR list row's title), located like "content".
SECONDARY_CONTENT = "content_menu"


# Pointer moves between a drag's press and release, as a hand would make.
DRAG_STEPS = 8


def drag_values(values):
    """A drag's whole capture-pixel start, row and end."""
    if len(values) != 3 or any(type(value) is not int or value < 0 for value in values):
        raise RuntimeError("A drag needs whole capture-pixel start, row and end points")
    return tuple(values)


REVEAL_MIN_SCROLL_STEPS = 5


def wait_visible(window, directory, text, timeout=15, scroll=None, content=False, min_scroll_steps=0):
    """Read an owned window until one OCR layout has the exact visible status.

    By default this never posts input. A caller may explicitly scroll its
    owned content to reveal an offscreen status, while still requiring OCR.
    When `min_scroll_steps` is set with `scroll`, a slow OCR pass cannot end
    the wait before that many scroll steps have been tried and observed.
    """
    if min_scroll_steps < 0:
        raise ValueError("min_scroll_steps must be non-negative")
    image = directory / "wait-status.png"
    deadline = time.monotonic() + timeout
    scroll_steps = 0
    while True:
        # A slow OCR pass can outlast the timeout. Give up only after a frame
        # captured at or after the deadline, and after any required scroll
        # steps have been observed, so slow OCR cannot end a reveal after one
        # step.
        started = time.monotonic()
        window.screenshot(image)
        try:
            ocr.locate_image(image, text, **({"content": True} if content else {}))
            return
        except RuntimeError as failure:
            if started >= deadline and (scroll is None or scroll_steps >= min_scroll_steps):
                raise RuntimeError(f"The owned window did not show the expected status {text!r}") from failure
            if scroll is not None:
                scroll()
                scroll_steps += 1
        time.sleep(0.1)


def colour_name(colour):
    """A colour the block analysis knows; the name is passed to the Windows helper as is."""
    if colour not in colour_blocks.COLOURS:
        raise RuntimeError(f"Unknown block colour {colour!r}")
    return colour


def colour_blocks_wanted(values):
    """A colour wait's separate-block count: one unless a scene names two."""
    blocks = int(values[2]) if len(values) > 2 else 1
    if blocks not in (1, 2):
        raise RuntimeError(f"A colour wait counts one or two blocks, not {blocks}")
    return blocks


def planned_large_size(width, height):
    size = (min(1200, int(width)), min(820, int(height)))
    if size[0] < 900 or size[1] < 650:
        raise RuntimeError("The desktop cannot fit the supported minimum window")
    return size


def prepare_companion(profile):
    if (profile / ".buddy-settings-fixture").read_text() != "buddy settings fixture v1":
        raise RuntimeError("Owned settings fixture marker required")
    for name in ("request", "ready", "stop", "complete", "failed"):
        (profile / f"companion-{name}.json").unlink(missing_ok=True)
    request = dict(runId=str(uuid.uuid4()))
    (profile / "companion-request.json").write_text(json.dumps(request), encoding="utf-8")
    return request


def current_companion(profile, name):
    request = json.loads((profile / "companion-request.json").read_text())
    receipt = json.loads((profile / f"companion-{name}.json").read_text())
    if receipt.get("runId") != request.get("runId"):
        raise RuntimeError("Companion receipt belongs to another run")
    return receipt


def stop_companion(profile):
    ready = current_companion(profile, "ready")
    target = profile / "companion-stop.json"
    temporary = target.with_suffix(f".{ready['runId']}.tmp")
    temporary.write_text(json.dumps(dict(runId=ready["runId"])), encoding="utf-8")
    temporary.replace(target)


def verify_companion_overlap(ready, receipt, captured):
    observed = receipt.get("observedNativeSaveAt")
    if (ready.get("runId") != receipt.get("runId") or observed is None
            or not ready["startedAt"] <= observed <= receipt["completedAt"]
            or not ready["startedAt"] <= captured <= receipt["completedAt"]
            or receipt.get("writesBeforeNativeSave", 0) < 1
            or receipt.get("writesAfterNativeSave", 0) < 1):
        raise RuntimeError("Native save was not observed during actual Electron writes")


def windows_large_size():
    import ctypes as c
    user = c.windll.user32
    user.SetThreadDpiAwarenessContext.argtypes = [c.c_void_p]
    user.SetThreadDpiAwarenessContext.restype = c.c_void_p
    previous = user.SetThreadDpiAwarenessContext(c.c_void_p(-4))
    if not previous:
        raise RuntimeError("Could not measure the Windows tracking limits at physical DPI")
    try:
        return planned_large_size(user.GetSystemMetrics(59), user.GetSystemMetrics(60))
    finally:
        user.SetThreadDpiAwarenessContext(previous)


class Driver:
    # Windows only: run on the interactive desktop instead of a fresh hidden
    # one. WebView2 refuses to create pages on a CreateDesktopW desktop
    # (0x80070578, invalid window handle), so the browser qualification sets it.
    input_desktop = False
    placement = None

    def __init__(self, executable, profile, session, backend, checkout):
        self.executable, self.profile, self.session = executable, profile, session
        self.backend, self.checkout = backend, checkout
        self.config = profile / "config.json"
        self.large_size = (1200, 820)
        if session == "windows":
            self.large_size = windows_large_size()
        if session == "macos":
            display = json.loads(Path(os.environ["BUDDY_SETTINGS_DISPLAY_RECEIPT"]).read_text())
            self.large_size = planned_large_size(display["largeWindow"]["width"], display["largeWindow"]["height"])
        self.electron = run("bun", "-e", "console.log(require('electron'))", cwd=checkout).splitlines()[-1]

    def drive(self, name, actions, concurrent=False, record=False):
        directory = self.profile / name
        directory.mkdir()
        if concurrent:
            prepare_companion(self.profile)
        if self.session == "windows":
            commands = [f"resize:80:40:{self.large_size[0]}:{self.large_size[1]}"]
            if record:
                commands += ["record-start:" + str(directory / "frames")]
            for action in actions:
                kind, *values = action
                if kind in ("nav", "tab", "click", "content", SECONDARY_CONTENT, "workspace", SECONDARY_WORKSPACE, "sidebar", "between", "input", "field", "box", "leftfield", "rightfield", "save", "cell", SECONDARY_CELL):
                    # An adjacent Unix row control is not part of the Windows
                    # command. Explicit input spacing is shared by both drivers.
                    encoded = values[:2] if kind == "input" else values
                    # Windows aims every field at the window middle; a box is one.
                    command = ("field" if kind == "box" else kind) + "64:" + ":".join(map(b64, encoded))
                    if kind == "input" and len(values) > 2 and isinstance(values[2], dict):
                        hint = values[2]
                        if set(hint) != {"labelBottomOffset"} or type(hint["labelBottomOffset"]) is not int or not 20 <= hint["labelBottomOffset"] <= 40:
                            raise RuntimeError("The input needs a bounded label-to-editor offset")
                        command += ":" + str(hint["labelBottomOffset"])
                    commands.append(command)
                elif kind == "capture":
                    commands.append("capture:" + str(directory / (values[0] + ".png")))
                elif kind == "resize":
                    size = self.large_size if values == [1200, 820] else values
                    commands.append(f"resize:80:40:{size[0]}:{size[1]}")
                elif kind == "key":
                    commands.append("key:" + str(dict(Tab=9, Return=13, Escape=27)[values[0]]))
                elif kind == "altkey":
                    commands.append("altkey:" + str(ALT_KEYS[values[0]]["windows"]))
                elif kind == "wait_colour":
                    blocks = colour_blocks_wanted(values)
                    commands.append(f"waitcolour:{colour_name(values[0])}:{int(values[1])}"
                        + (f":{blocks}" if blocks > 1 else ""))
                elif kind in ("wait_text", "wait_content", "wait_scroll_text", "wait_scroll_above", "wait_scroll_up"):
                    encoded = values[:2] if kind in ("wait_scroll_text", "wait_scroll_up") else values[:1]
                    # Windows aims above-anchor waits at the window middle,
                    # stepping twice per miss on Windows (Unix steps three times).
                    command = ("waitcontent64:" if kind == "wait_content" else "waittext64:" if kind == "wait_text"
                        else "waituptext64:" if kind == "wait_scroll_up" else "waitscrollend64:" if kind == "wait_scroll_above"
                        else "waitscrolltext64:")
                    commands.append(command + ":".join(map(b64, encoded)))
                elif kind in COLD_START_WAITS:
                    commands.append("waitmodeltext64:" + b64(values[0]))
                elif kind == "reveal_text":
                    commands.append("revealtext64:" + ":".join(map(b64, values)))
                elif kind == "sleep":
                    commands.append("sleep:" + str(int(values[0] * 1000)))
                elif kind == "wheel":
                    commands.append("wheel:" + str(values[0]))
                elif kind == "drag":
                    commands.append("drag:" + ":".join(map(str, drag_values(values))))
                else:
                    raise RuntimeError("Unknown settings action")
            if record:
                commands.append("record-stop")
            commands.append("ctrlkey:81")
            arguments = ["pwsh", "-NoProfile", "-File", HERE / "windows-window.ps1", "-Exe", self.executable,
                "-OutDir", directory, "-ConfigPath", self.config, "-ConvexUrl", self.backend.url, "-Actions", ",".join(commands)]
            if concurrent:
                arguments += ["-CompanionExe", self.electron, "-CompanionScript", self.profile]
            if self.input_desktop:
                arguments.append("-InputDesktop")
            # Preserve the ordinary action budget around the separate cold-model
            # wait and around explicit sleeps for paced service work.
            extra = sum(MODEL_CATALOG_TIMEOUT - 15 for action in actions if action[0] in COLD_START_WAITS)
            extra += math.ceil(sum(action[1] for action in actions if action[0] == "sleep"))
            extra += colour_blocks.WAIT_SECONDS * sum(action[0] == "wait_colour" for action in actions)
            # Match windows-window.ps1's per-revealtext64 helper timeout extension
            # (300 s per reveal covers five full OCR ladders plus scrolls).
            extra += 300 * sum(action[0] == "reveal_text" for action in actions)
            run(*arguments, cwd=self.checkout, timeout=180 + extra)
        else:
            self.unix(directory, actions, concurrent, record)
        if record:
            encode_recording(directory)
        return directory

    def unix(self, directory, actions, concurrent, record):
        if os.environ.get("GITHUB_ACTIONS") != "true":
            raise RuntimeError("Unix settings input requires a disposable CI desktop")
        environment = dict(os.environ, RUST_LOG=(os.environ.get("RUST_LOG") or "warn") + ",buddy::settings_view=debug", BUDDY_CONFIG_PATH=str(self.config), BUDDY_CONVEX_URL=self.backend.url,
            GH_CONFIG_DIR=str(self.profile / "empty-gh"))
        for key in ("GH_TOKEN", "GITHUB_TOKEN", "ELECTRON_RUN_AS_NODE"):
            environment.pop(key, None)
        if self.session == "x11":
            environment.pop("WAYLAND_DISPLAY", None)
        companion = None
        observer = None
        with (directory / "app.log").open("w", encoding="utf-8") as log:
            process = subprocess.Popen([str(self.executable)], cwd=directory, env=environment, stdout=log, stderr=log)
            try:
                window = UnixWindow(process, self.session)
                deadline = time.monotonic() + 45
                while time.monotonic() < deadline:
                    if process.poll() is not None:
                        raise RuntimeError("Installed app exited before settings rendered")
                    try:
                        if window.ready():
                            break
                    except (RuntimeError, IndexError, ValueError, subprocess.SubprocessError):
                        pass
                    time.sleep(0.25)
                else:
                    raise RuntimeError("Installed settings window did not appear")
                time.sleep(4)
                if self.placement is not None and directory.name == "preferences":
                    self.placement.attach(window, self.config, scene=directory.name)
                    window.resize(*self.large_size, initial_origin=self.placement.origin)
                else:
                    window.resize(*self.large_size)
                if self.session == "macos":
                    try:
                        observer = process_receive.Observer(process, self.executable, window=window, fixture_config=self.config)
                        observer.start(deadline)
                    except Exception:
                        (directory / "process-receive-unavailable.json").write_text(
                            json.dumps(dict(status="unqualified", reason="admission-unavailable")), encoding="utf-8")
                if concurrent:
                    companion = subprocess.Popen([self.electron, str(self.profile)], cwd=self.profile,
                        env=environment, stdout=log, stderr=log)
                    deadline = time.monotonic() + 20
                    while not (self.profile / "companion-ready.json").exists():
                        if companion.poll() is not None or time.monotonic() > deadline:
                            raise RuntimeError("Electron config companion did not become ready")
                        time.sleep(0.1)
                    current_companion(self.profile, "ready")
                with recording(window, directory / "frames") if record else nullcontext():
                    for index, (kind, *values) in enumerate(actions):
                        with (directory / "actions.jsonl").open("a", encoding="utf-8") as receipt:
                            action = dict(index=index, kind=kind,
                                label=values[0] if kind in ("nav", "tab", "click", "content", SECONDARY_CONTENT, "workspace", SECONDARY_WORKSPACE, "sidebar", "between", "input", "field", "box", "leftfield", "rightfield", "save") else None)
                            if self.session == "macos":
                                action["started"] = stamp()
                            receipt.write(json.dumps(action) + "\n")
                        if kind == "capture":
                            window.screenshot(directory / (values[0] + ".png"))
                        elif kind == "resize":
                            window.resize(*(self.large_size if values == [1200, 820] else values))
                        elif kind == "key":
                            window.key(values[0], control=False)
                        elif kind == "shortcut":
                            window.key(values[0])
                        elif kind == "altkey":
                            window.alt_key(values[0])
                        elif kind == "wait_colour":
                            colour_blocks.wait_for(window.screenshot, directory / "colour-locator.png",
                                colour_name(values[0]), int(values[1]), blocks=colour_blocks_wanted(values))
                        elif kind == "hover":
                            if self.session == "macos":
                                self.hover_macos(window, *values)
                            else:
                                window.hover(*values)
                        elif kind in ("wait_text", "wait_content", "wait_scroll_text", "wait_scroll_above", "wait_scroll_up", *COLD_START_WAITS):
                            if kind in ("wait_scroll_text", "wait_scroll_above", "wait_scroll_up"):
                                self.wait_scrolled(window, directory, values[0], values[1] if len(values) > 1 else None,
                                    above_anchor=kind == "wait_scroll_above", up=kind == "wait_scroll_up")
                            else:
                                timeout = MODEL_CATALOG_TIMEOUT if kind in COLD_START_WAITS else 15
                                wait_visible(window, directory, values[0], timeout=timeout,
                                    **({"content": True} if kind == "wait_content" else {}))
                        elif kind == "reveal_text":
                            point = self.scroll_anchor(window, directory, values[1])
                            wait_visible(
                                window,
                                directory,
                                values[0],
                                scroll=lambda: self.reveal_scroll(window, point),
                                min_scroll_steps=REVEAL_MIN_SCROLL_STEPS,
                            )
                        elif kind == "sleep":
                            time.sleep(values[0])
                        elif kind == "wheel":
                            self.scroll(window, values[0])
                        elif kind == "drag":
                            self.drag(window, directory, values)
                        else:
                            self.interact(window, directory, kind, values)
                if companion is not None:
                    stop_companion(self.profile)
                if observer is not None:
                    observer.request_stop()
                if self.session == "macos":
                    state = OwnedMacInput(process).release_modifiers()
                    (directory / "exit-input-state.json").write_text(json.dumps(state), encoding="utf-8")
                window.key("q")
                try:
                    exit_code = process.wait(timeout=20)
                except subprocess.TimeoutExpired as failure:
                    if self.session == "macos":
                        # Keep the owned window and native stacks when input or
                        # application shutdown stalls on a disposable runner.
                        for diagnose in (
                            lambda: window.screenshot(directory / "exit-timeout.png"),
                            lambda: run("sample", process.pid, 2, 1, "-file", directory / "exit-timeout.sample.txt", timeout=10),
                        ):
                            try:
                                diagnose()
                            except Exception as diagnostic_error:
                                failure.add_note(f"Exit diagnostic failed: {type(diagnostic_error).__name__}")
                    raise
                if exit_code != 0:
                    raise RuntimeError("Installed settings app failed on exit")
                if companion is not None and companion.wait(timeout=30) != 0:
                    raise RuntimeError("Electron config companion failed")
            finally:
                # Share the existing ten-second owned cleanup allowance.
                cleanup_deadline = time.monotonic() + 10
                primary = sys.exc_info()[1]
                errors = process_receive.cleanup_owned([companion, process], observer, cleanup_deadline)
                try:
                    if observer is not None and observer.finished.is_set():
                        received = observer.receipt()
                        (directory / "process-receive.json").write_text(json.dumps(received), encoding="utf-8")
                        try:
                            correlation = process_receive.correlate(directory, received)
                        except Exception:
                            correlation = dict(status="unqualified", reason="correlation-unavailable")
                        (directory / "process-correlation.json").write_text(json.dumps(correlation), encoding="utf-8")
                except Exception:
                    errors.append("evidence-write-failed")
                if self.placement is not None:
                    self.placement.cleaned([companion, process], observer, errors)
                if errors:
                    if primary is not None:
                        primary.add_note("Owned cleanup failed: " + ",".join(errors))
                    else:
                        raise RuntimeError("Owned cleanup failed")

    def scroll_anchor(self, window, directory, text, *, above=False):
        image = directory / "settings-scroll-anchor.png"
        label = self.locate(window, image, "click", text)
        scale = 1
        if self.session == "macos":
            scale = json.loads(image.with_suffix(".window.json").read_text())["capturePixelsPerWindowPoint"]
        x = (label["left"] + label["width"] / 2) / scale
        # The session pager stays outside the scrolling pane. Two measured
        # glyph heights above it are inside that pane, even after its content
        # has moved. Never wheel over the button or rely on request-header OCR.
        y = (label["top"] - 2 * label["height"] if above else label["top"] + label["height"] / 2) / scale
        if not (math.isfinite(x) and math.isfinite(y) and x >= 0 and y >= 0 and label["height"] > 0):
            raise RuntimeError("The measured scroll anchor is outside the owned capture")
        return x, y

    def reveal_scroll(self, window, point):
        # One Mac line left the compact cancellation status clipped, and slow
        # OCR exhausted the wait before a second correction. Keep each event
        # small, but complete both lines before inspecting the next frame.
        for _ in range(2 if self.session == "macos" else 1):
            self.scroll(window, -120, point)

    def settled_in_view(self, window, directory, text):
        """Read one fresh frame with a single sparse pass, never the full ladder."""
        image = directory / "wait-settle.png"
        window.screenshot(image)
        try:
            ocr.locate_image(image, text, sparse_only=True)
        except RuntimeError:
            return False
        return True

    def wait_scrolled(self, window, directory, text, anchor=None, *, above_anchor=False, up=False):
        if above_anchor and anchor is None:
            raise RuntimeError("Scrolling above a control requires its measured label")
        point, settled = None, False

        def move():
            nonlocal point, settled
            if not settled:
                settled = True
                # The first frame can precede the page's own load. On Ubuntu
                # (run 44786129019) Tempo's range row rendered during that
                # first OCR pass; the coarse step then passed it, and a
                # one-way scroll never returns. Read one fresh frame before
                # the first step. A hit only skips this step: the caller
                # still requires its own complete observation.
                if self.settled_in_view(window, directory, text):
                    return
            if anchor is not None and point is None:
                point = (self.scroll_anchor(window, directory, anchor, above=True) if above_anchor
                    else self.scroll_anchor(window, directory, anchor))
            if point is None:
                self.scroll(window, 1200 if up else -1200)
            else:
                # Measure the owning content, retaining the ordinary coarse
                # step. Fine reveal gestures are for nearby chat feedback.
                # An OCR miss can consume most of the wait. Reach the
                # bounded request page's end before inspecting another frame.
                for _ in range(3 if above_anchor else 1):
                    self.scroll(window, 1200 if up else -1200, point, precise=False)

        wait_visible(window, directory, text, scroll=move)

    def drag(self, window, directory, values):
        """Press at a capture-pixel point, move along its row and release.

        The points come from an earlier capture of the same window size, as
        OCR targets do; Windows maps them to client points the same way.
        """
        start, row, end = drag_values(values)
        if self.session == "macos":
            image = directory / "drag-locator.png"
            window.screenshot(image)
            metadata = json.loads(image.with_suffix(".window.json").read_text())
            bounds, scale = metadata["kCGWindowBounds"], metadata["capturePixelsPerWindowPoint"]
            run("osascript", "-e", window.apple("set frontmost to true"))
            helper = OwnedMacInput(window.process)
            with mac_input_guard(window):
                helper.drag(bounds["X"] + start / scale, bounds["Y"] + row / scale, bounds["X"] + end / scale)
        elif self.session == "x11":
            run("xdotool", "windowactivate", "--sync", window.window)
            run("xdotool", "mousemove", "--window", window.window, start, row)
            time.sleep(0.2)
            run("xdotool", "mousedown", 1)
            try:
                for step in range(1, DRAG_STEPS + 1):
                    x = round(start + (end - start) * step / DRAG_STEPS)
                    run("xdotool", "mousemove", "--window", window.window, x, row)
                    time.sleep(0.05)
            finally:
                run("xdotool", "mouseup", 1)
        else:
            raise RuntimeError("This session has no owned drag input")
        time.sleep(0.7)

    def hover_macos(self, window, where="page"):
        """Move the macOS pointer onto the owned title bar or page middle."""
        metadata = json.loads(run(Path(os.environ["RUNNER_TEMP"]) / "buddy-window-info", window.process.pid))
        bounds = metadata["kCGWindowBounds"]
        x = bounds["Width"] / 2
        if where == "title":
            y = 15
        elif where == "page":
            y = bounds["Height"] / 2
        else:
            raise RuntimeError(f"Unknown pointer rest: {where}")
        run("osascript", "-e", window.apple("set frontmost to true"))
        with mac_input_guard(window):
            OwnedMacInput(window.process).move(bounds["X"] + x, bounds["Y"] + y)
        time.sleep(0.3)

    def scroll(self, window, delta, point=None, *, precise=None):
        if self.session == "x11":
            x, y = point if point is not None else (600, 400)
            run("xdotool", "mousemove", "--window", window.window, int(x), int(y))
            run("xdotool", "click", "--repeat", max(1, abs(delta) // 120), "--delay", 50, 5 if delta < 0 else 4)
        else:
            metadata = json.loads(run(Path(os.environ["RUNNER_TEMP"]) / "buddy-window-info", window.process.pid))
            bounds = metadata["kCGWindowBounds"]
            x, y = point if point is not None else (bounds["Width"] / 2, bounds["Height"] / 2)
            OwnedMacInput(window.process).scroll(bounds["X"] + x, bounds["Y"] + y, delta,
                precise=(point is not None) if precise is None else precise)
        time.sleep(0.7)

    TWO_COLUMN_FIELDS = {
        "Accent": "Font",
        "Interface font": "Monospace font",
        "Monospace font": None,
    }

    def locate(self, window, image, kind, text, row_control=None, between=None):
        previous = None
        content_bounds = None
        content_height = None
        sparse_only = False
        for _ in range(4 if self.session == "macos" else 1):
            window.screenshot(image)
            two_column = kind in ("field", "save") and text in self.TWO_COLUMN_FIELDS
            options = dict(navigation=kind == "nav",
                field=kind in ("input", "field", "box", "leftfield", "rightfield", "save"),
                save_row=(self.session == "macos" and kind in ("field", "save")) or two_column,
                tab=kind == "tab")
            if two_column and self.TWO_COLUMN_FIELDS[text] is not None:
                options["column_sibling"] = self.TWO_COLUMN_FIELDS[text]
            if self.session == "macos" and kind in ("content", "nav", "click", "tab", "between"):
                options["sparse_only" if sparse_only else "native_macos"] = True
            if kind == "workspace":
                options["workspace"] = True
            if kind == "sidebar":
                options["sidebar"] = True
            if kind in ("content", "nav"):
                options["content"] = True
            if between is not None:
                options["between"] = between
            # Only this label needs block segmentation (#886). On the Tempo
            # hours row, block mode absorbs a sidebar glyph into the label and
            # moves the input click into the navigation rail (#888 artifacts).
            if self.session == "macos" and kind == "input" and text == "Jira API token":
                options["block_first"] = True
            if row_control is not None:
                options["row_control"] = row_control
            scoped = image
            if self.session == "macos" and kind in ("content", "nav"):
                bounds = struct.unpack(">II", image.read_bytes()[16:24])
                if bounds != content_bounds:
                    # A resize needs a new footer boundary and two fresh
                    # control measurements. Clock/caret changes must not
                    # change the analysis dimensions between measurements.
                    previous = None
                    content_bounds = bounds
                    zoom = 1.0
                    config = getattr(self, "config", None)
                    zoom_path = config.with_name("zoom-level.json") if isinstance(config, Path) else None
                    if zoom_path is not None and zoom_path.is_file():
                        zoom = json.loads(zoom_path.read_text(encoding="utf-8-sig")).get("zoomFactor", 1.0)
                    scoped = ocr.status_content_image(image, run, border=True, zoom=zoom)
                    content_height = struct.unpack(">II", scoped.read_bytes()[16:24])[1]
                else:
                    scoped = ocr.crop_content_image(image, content_height, run)
            try:
                label = ocr.locate_image(scoped, text, **options)
            except ocr.AmbiguousLabel:
                raise
            except RuntimeError:
                if not options.get("native_macos"):
                    raise
                # A missing Vision label may be legible in sparse OCR, but
                # never compare boxes across engines. Pin this lookup to one
                # Tesseract mode and require two fresh matching measurements
                # within the original four-capture budget.
                sparse_only = True
                previous = None
                options.pop("native_macos")
                options["sparse_only"] = True
                label = ocr.locate_image(scoped, text, **options)
            if self.session != "macos":
                return label
            record_measurement(image.parent, text, label, capture=scoped, raw=image, scope=options)
            # A pending save can insert feedback while OCR runs, moving every
            # content control. Measure twice before emitting any Mac input.
            if stable(label, previous):
                return label
            previous = label
        raise RuntimeError("The visible Mac input target did not become stable")

    def input_receipt(self, helper, directory, stage, kind, label, target):
        with (directory / "input-state.jsonl").open("a", encoding="utf-8") as receipt:
            started = stamp()
            state = helper.focus_state()
            value = dict(stage=stage, kind=kind, label=label, target=target, state=state,
                focusObservation=dict(start=started, end=stamp()))
            trace = getattr(helper, "last_click_trace", None)
            if isinstance(trace, list):
                value["clickTrace"] = trace
            receipt.write(json.dumps(value) + "\n")

    def capture_click_boundary(self, window, directory, kind, label, target):
        """Retain the owned frame before typing can conceal a missed focus click.

        Only the already-guarded Mac fixture calls this. A posted mouse event
        is not a GPUI delivery acknowledgment; do not retry it or infer focus.
        """
        if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("BUDDY_SETTINGS_FIXTURE") != "1":
            return
        if not ((kind == "rightfield" and "Organization" in label.split("|"))
                or (kind == "content" and label.casefold() == "review completion sound: off")):
            return
        path = directory / "click-boundaries.jsonl"
        with path.open("a", encoding="utf-8") as receipt:
            with path.open(encoding="utf-8") as previous:
                index = sum(1 for _ in previous)
            capture = directory / f"after-click-{index:03d}.png"
            window.screenshot(capture)
            value = dict(kind=kind, label=label, target=target, capture=capture.name,
                callbackDelivered=None, beforeTyping=True)
            # This is explicitly the isolated fixture's config, not AX values
            # or another application's field contents. The final config alone
            # cannot distinguish no callback from a later reset.
            config = getattr(self, "config", None)
            if isinstance(config, Path) and config.is_file():
                current = json.loads(config.read_text(encoding="utf-8-sig"))
                value["soundEnabled"] = current.get("notifications", {}).get("playSoundOnReviewComplete")
            receipt.write(json.dumps(value) + "\n")

    def interact_cell(self, window, directory, values, secondary=False):
        if len(values) != 2 or not all(isinstance(value, str) and value for value in values):
            raise RuntimeError("A cell needs its visible row and date labels")
        grid = load("tempo-grid")
        image = directory / "cell-locator.png"
        previous = None
        for _ in range(4 if self.session == "macos" else 1):
            window.screenshot(image)
            point = grid.locate_image(image, *values)
            if self.session != "macos":
                break
            record_measurement(image.parent, " / ".join(values), point)
            if stable(point, previous):
                break
            previous = point
        else:
            raise RuntimeError("The visible grid cell did not become stable")
        x, y = point["x"], point["y"]
        if self.session == "macos":
            import struct
            width, height = struct.unpack(">II", image.read_bytes()[16:24])
            metadata = json.loads(image.with_suffix(".window.json").read_text())
            bounds, scale = metadata["kCGWindowBounds"], metadata["capturePixelsPerWindowPoint"]
            if (type(scale) not in (int, float) or not math.isfinite(scale) or scale <= 0
                    or not all(type(bounds.get(key)) in (int, float) and math.isfinite(bounds[key]) for key in ("X", "Y", "Width", "Height"))
                    or bounds["Width"] <= 0 or bounds["Height"] <= 0
                    or abs(width - bounds["Width"] * scale) > 1
                    or abs(height - bounds["Height"] * scale) > 1):
                raise RuntimeError("The grid capture does not match its owned window bounds")
            target = [bounds["X"] + x / scale, bounds["Y"] + y / scale]
            run("osascript", "-e", window.apple("set frontmost to true"))
            helper = OwnedMacInput(window.process)
            try:
                with mac_input_guard(window):
                    if secondary:
                        helper.secondary_click(*target)
                    else:
                        helper.click(*target)
            except Exception as failure:
                try:
                    self.input_receipt(helper, directory, "failed-click", "cell", values, target)
                    window.screenshot(directory / "failed-click.png")
                except Exception as diagnostic_error:
                    failure.add_note(f"Input diagnostic failed: {type(diagnostic_error).__name__}")
                raise
            self.input_receipt(helper, directory, "after-click", "cell", values, target)
        else:
            run("xdotool", "windowactivate", "--sync", window.window)
            run("xdotool", "mousemove", "--window", window.window, int(x), int(y), "click", 3 if secondary else 1)
        time.sleep(0.7)

    def interact(self, window, directory, kind, values):
        if kind in ("cell", SECONDARY_CELL):
            return self.interact_cell(window, directory, values, secondary=kind == SECONDARY_CELL)
        image = directory / "locator.png"
        # A tab's or content label's menu is addressed exactly like a click on
        # it: the same OCR scope and target point. Only the button differs.
        secondary = kind in (SECONDARY_WORKSPACE, SECONDARY_CONTENT)
        if secondary and len(values) != 1:
            raise RuntimeError("A tab menu needs one visible tab title" if kind == SECONDARY_WORKSPACE
                else "A content menu needs one visible label")
        locator = {SECONDARY_WORKSPACE: "workspace", SECONDARY_CONTENT: "content"}.get(kind, kind)
        hint = values[2] if kind == "input" and len(values) == 3 else None
        offset = 20
        if isinstance(hint, dict):
            if set(hint) != {"labelBottomOffset"} or type(hint["labelBottomOffset"]) is not int or not 20 <= hint["labelBottomOffset"] <= 40:
                raise RuntimeError("The input needs a bounded label-to-editor offset")
            offset = hint["labelBottomOffset"]
            row_control = None
        else:
            row_control = hint
        if kind == "between":
            label = self.locate(window, image, kind, values[0], between=values[1:])
        elif row_control is None:
            label = self.locate(window, image, locator, values[0])
        else:
            label = self.locate(window, image, kind, values[0], row_control=row_control)
        if kind == "box":
            # A text box with no Save button in its row (Bookmarks' search):
            # located without the Mac Save-row anchor, then aimed and typed
            # like a field, at the middle of the window width under its label.
            kind = "field"
        import struct
        width, height = struct.unpack(">II", image.read_bytes()[16:24])
        scale, origin = 1, (0, 0)
        if self.session == "macos":
            metadata = json.loads(image.with_suffix(".window.json").read_text())
            bounds = metadata["kCGWindowBounds"]
            scale = metadata["capturePixelsPerWindowPoint"]
            origin = (bounds["X"], bounds["Y"])
        x = (label["left"] + label["width"] / 2) / scale
        y = (label["top"] + label["height"] / 2) / scale
        if kind in ("input", "field", "leftfield", "rightfield", "save"):
            y = (label["top"] + label["height"]) / scale + 20
            x = width / scale - 49 if kind == "save" else width / scale / 2
            if kind in ("leftfield", "rightfield"):
                # Derive both two-column centers from the measured OCR label so the
                # left shell sidebar never pushes `leftfield` outside the workspace.
                window_w = width / scale
                label_left = label["left"] / scale
                if label_left < window_w / 2:
                    span = window_w - label_left
                    x = label_left + span / 4 if kind == "leftfield" else label_left + span * 3 / 4
                else:
                    col_w = window_w - label_left
                    x = max(20.0, label_left - col_w / 2) if kind == "leftfield" else label_left + col_w / 2
            elif kind == "input":
                # Compact fields and spaced forms have different label gaps.
                # Only an explicit form hint may change the default target.
                x = label["left"] / scale + 20
                y = (label["top"] + label["height"]) / scale + offset
        if "row_control" in label:
            control = label["row_control"]
            y = (control["top"] + control["height"] / 2) / scale
        if "save" in label:
            # Label glyph bottoms do not locate the editor: on Mac the old
            # offset hit the frame's padding, which shows a focus ring while
            # leaving its text editor unfocused. Use the rendered row instead.
            control = label["save"]
            y = (control["top"] + control["height"] / 2) / scale
            if kind == "save":
                x = (control["left"] + control["width"] / 2) / scale
            elif kind == "field" and values[0] in self.TWO_COLUMN_FIELDS:
                x = (label["left"] + control["left"]) / 2 / scale
        if self.session == "macos":
            if secondary:
                # GPUI opens the menu at the press and rounds its origin to a
                # whole point. From a half-point press the menu starts half a
                # point past the pointer and does not occlude it, so the tab
                # stays hovered and its tooltip, which only a left press
                # cancels, opens over the menu's first rows. Press on a whole
                # point, as X11 does, so the pointer lands inside the menu.
                x, y = math.floor(x), math.floor(y)
            placement = getattr(window, "_placement", None)
            if placement is not None:
                placement.target(kind, values[0], [x, y], label)
            with (directory / "targets.jsonl").open("a", encoding="utf-8") as targets:
                targets.write(json.dumps(dict(kind=kind, label=values[0], bounds=label,
                    windowPoint=[x, y])) + "\n")
            run("osascript", "-e", window.apple("set frontmost to true"))
            helper = OwnedMacInput(window.process)
            target = [origin[0] + x, origin[1] + y]
            try:
                with mac_input_guard(window):
                    if secondary:
                        helper.secondary_click(*target)
                    else:
                        helper.click(*target)
            except Exception as failure:
                try:
                    self.input_receipt(helper, directory, "failed-click", kind, values[0], target)
                    window.screenshot(directory / "failed-click.png")
                except Exception as diagnostic_error:
                    failure.add_note(f"Input diagnostic failed: {type(diagnostic_error).__name__}")
                raise
            self.input_receipt(helper, directory, "after-click", kind, values[0], target)
            self.capture_click_boundary(window, directory, kind, values[0], target)
        else:
            run("xdotool", "windowactivate", "--sync", window.window)
            # X11 button 3 is the secondary (right) button.
            run("xdotool", "mousemove", "--window", window.window, int(x), int(y), "click", 3 if secondary else 1)
        time.sleep(0.4)
        if kind in ("input", "field", "leftfield", "rightfield"):
            if self.session == "macos":
                helper = OwnedMacInput(window.process)
                if kind == "field" and values[0] == "Accent":
                    (directory / "accent-focus-before.json").write_text(json.dumps(helper.focus_state()), encoding="utf-8")
                helper.replace_text(values[1])
                self.input_receipt(helper, directory, "after-typing", kind, values[0], target)
            else:
                window.key("a")
                if values[1].isascii():
                    run("xdotool", "type", "--clearmodifiers", "--delay", 10, "--", values[1])
                else:
                    with unicode_clipboard(values[1]):
                        window.key("v")
                        time.sleep(0.7)
        time.sleep(0.7)
        if self.session == "macos" and kind == "field" and values[0] == "Accent":
            name = "valid" if values[1].startswith("#") else "invalid"
            window.screenshot(directory / f"typed-{name}-accent-draft.png")
            (directory / f"accent-focus-after-{name}.json").write_text(
                json.dumps(OwnedMacInput(window.process).focus_state()), encoding="utf-8")
        if self.session == "macos" and kind == "field" and values[0] == "Notification audio file":
            # Leave the editor and its adjacent Save button unfocused. Save's
            # focus outline hides its OCR glyphs, which locate the input row.
            window.key("Tab", control=False)
            window.key("Tab", control=False)
            image = directory / "typed-audio-draft.png"
            window.screenshot(image)
            (directory / "audio-input-state.json").write_text(
                json.dumps(OwnedMacInput(window.process).focus_state()), encoding="utf-8")
            verify_draft(image, values[0], values[1])


class MissingVisibleText(RuntimeError):
    """An OCR result lacks required text; engine and I/O errors remain distinct."""


def verify_text(path, *markers, mode=11):
    text = run("tesseract", path, "stdout", "--psm", mode, encoding="utf-8").casefold()
    path.with_suffix(".ocr.txt").write_text(text, encoding="utf-8")
    path.with_suffix(f".ocr-{mode}.txt").write_text(text, encoding="utf-8")
    # OCR wraps one paragraph onto several lines; compare words, not breaks.
    words = " ".join(text.split())
    # It also drops the gap between tightly set words beside an icon (a Windows
    # tab titled "Buddy Probe" read as "@buddyprobe"), so a marker may match
    # with its spaces removed. Its letters and their order must still agree.
    compact = "".join(text.split())
    for marker in markers:
        wanted = " ".join(marker.casefold().split())
        if wanted not in words and wanted.replace(" ", "") not in compact:
            raise MissingVisibleText(f"Settings screenshot is missing {marker!r}")


def verify_color(path, expected, session):
    if session != "macos":
        try:
            verify_text(path, expected)
            return
        except MissingVisibleText:
            pass
        if session == "windows":
            words = ocr.recognize_windows(path)
            path.with_suffix(".color-ocr-win32.json").write_text(json.dumps(words), encoding="utf-8")
            if any(word["text"].strip().casefold() == expected.casefold() for word in words):
                return
    import struct
    label = ocr.locate_image(path, "Accent", field=True, save_row=True, column_sibling="Font")
    if session == "macos":
        metadata = json.loads(path.with_suffix(".window.json").read_text())
        scale = metadata["capturePixelsPerWindowPoint"]
    else:
        scale = 1.0
    region = ocr.color_region(label, scale,
        struct.unpack(">II", path.read_bytes()[16:24]))
    # OCR analysis only. The original screenshot remains the review evidence.
    cropped = path.with_suffix(".color-ocr.png")
    run("ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-i", path,
        "-vf", f'crop={region["width"]}:{region["height"]}:{region["left"]}:{region["top"]}:exact=1,scale=iw*3:ih*3:flags=neighbor',
        "-frames:v", "1", cropped)
    for mode in (7, 13):  # Single text line and raw line; no glyph substitutions.
        actual = run("tesseract", cropped, "stdout", "--psm", mode,
            "-c", "tessedit_char_whitelist=#0123456789abcdef").strip().casefold()
        path.with_suffix(f".color-ocr-{mode}.txt").write_text(actual, encoding="utf-8")
        if actual == expected.casefold():
            return
    raise RuntimeError("The restarted color input does not show the exact saved hex value")


def verify_draft(path, label, expected):
    """Verify controlled fixture drafts without altering review screenshots."""
    import struct
    options = dict(field=True, save_row=True)
    sibling = Driver.TWO_COLUMN_FIELDS.get(label)
    if sibling is not None:
        options["column_sibling"] = sibling
    bounds = ocr.locate_image(path, label, **options)
    region = ocr.input_region(bounds, struct.unpack(">II", path.read_bytes()[16:24]))
    analysis = path.with_suffix(".input-ocr.png")
    run("ffmpeg", "-nostdin", "-y", "-loglevel", "error", "-i", path,
        "-vf", f'crop={region["width"]}:{region["height"]}:{region["left"]}:{region["top"]}:exact=1,scale=iw*3:ih*3:flags=neighbor',
        "-frames:v", "1", analysis)
    for mode in (7, 13):
        actual = run("tesseract", analysis, "stdout", "--psm", mode).strip().casefold()
        path.with_suffix(f".input-ocr-{mode}.txt").write_text(actual, encoding="utf-8")
        if actual == expected.casefold():
            return
    raise RuntimeError("The input does not show the exact retained draft")


def verify_feedback_scope(path):
    text = " ".join(run("tesseract", path, "stdout", "--psm", 11).casefold().split())
    if "choose an absolute" in text:
        raise RuntimeError("Notifications validation feedback leaked into another panel")


def verify_cache_cleared(path):
    """Verify Settings > Advanced cleared its seeded cache readout.

    Tesseract reliably reads '2 entries · 2.0 KiB' on the seeded state, while
    it reads '0 entries · 0 B' as either '0 entries' or 'Oentries' across OS
    fonts. Require the cleared banner, a zero-entries readout, and the absence
    of the prior seeded markers.
    """
    verify_text(path, "Cached Data", "Native cached data cleared")
    text = path.with_suffix(".ocr.txt").read_text(encoding="utf-8")
    compact = "".join(text.split())
    if "2entries" in compact or "kib" in compact:
        raise MissingVisibleText("Cleared Settings screenshot still shows seeded cache stats")
    has_zero_entries = bool(re.search(r"(?<![a-z0-9])[0o]\s*entries\b", text))
    has_zero_bytes = bool(re.search(r"\bentries\b[^\n]*[0o]\s*b\b", text))
    if not (has_zero_entries or has_zero_bytes):
        raise MissingVisibleText("Cleared Settings screenshot is missing the zero-entries readout")


def seed_native_data_cache(cache_dir):
    """Write two valid native-data-cache.json entries (~2 KiB) for Settings > Advanced qualification."""
    cache_dir.mkdir(parents=True, exist_ok=True)
    now_ms = int(time.time() * 1000)
    payload = {"padding": "x" * 1024}
    serialized_bytes = len(json.dumps(payload, separators=(",", ":")).encode("utf-8"))
    # Use startup-priority entries not owned by the fixture GitHub accounts so
    # background PR auth failures in the unauthenticated smoke profile cannot
    # evict the seed, and seed 2 entries (~2.0 KiB) so Tesseract never confuses
    # '1 entries · 11 B' with 'lentries-118'.
    entry = {
        "data": payload,
        "fetchedAt": now_ms,
        "schemaVersion": 1,
        "lastAccessedAt": now_ms,
        "serializedBytes": serialized_bytes,
    }
    doc = {
        "version": 1,
        "entries": {
            "dashboard:command-center:settings-fixture-1": entry,
            "dashboard:command-center:settings-fixture-2": dict(entry),
        },
    }
    target = cache_dir / "native-data-cache.json"
    target.write_text(json.dumps(doc), encoding="utf-8")
    return target


def qualify(executable, output, session, checkout, backend, *, placement=None):
    cache_dir = output / "cache"
    config = fixture(output, "dark")
    initial = json.loads(config.read_text())
    initial["native"]["activeSection"] = "settings"
    initial["ui"]["dashboardCards"] = {key: False for key in initial["ui"]["dashboardCards"]}
    config.write_text(json.dumps(initial))
    (output / ".buddy-settings-fixture").write_text("buddy settings fixture v1")
    run("bun", checkout / "scripts/build-config-companion.ts", output, cwd=checkout)
    driver = Driver(executable, output, session, backend, checkout)
    driver.placement = placement
    load("settings-activity").qualify(driver, backend, config, output, verify_text)
    # SettingsCopilot.tsx warns in the account section until an account exists.
    account_actions = [("nav", "Copilot"), ("wait_text", "No GitHub accounts configured"),
        ("capture", "copilot-no-accounts-dark"), ("nav", "Accounts"), ("capture", "first-run-dark")]
    for index, name in enumerate(("fixture-native-one", "fixture-native-two")):
        account_actions += [("leftfield", "Organization|GitHub username", name),
            ("rightfield", "Organization|GitHub username", "fixture-native-team"), ("content", "Add account"), ("sleep", 1)]
        if index == 0:
            account_actions += [("content", "ChatGPT / Codex"), ("sleep", 1)]
    # SettingsAccounts.tsx: the first Codex account owns the local login, so the
    # second account's Codex choice is disabled and names the owner. The
    # authentication steps follow the enterprise slug at the panel's end.
    account_actions += [("capture", "two-accounts-dark"),
        ("wait_scroll_text", "already assigned to fixture-native-one"), ("capture", "codex-owned-dark"),
        ("wheel", -2400), ("wait_text", "gh auth status"), ("capture", "accounts-auth-help-dark")]
    accounts = driver.drive("accounts", account_actions, record=True)
    actual = backend.query("githubAccounts:list")
    if sorted(account["username"] for account in actual) != ["fixture-native-one", "fixture-native-two"]:
        raise RuntimeError("Native inputs did not create exactly two fixture accounts")
    if next(account for account in actual if account["username"] == "fixture-native-one").get("usageProvider") != "codex":
        raise RuntimeError("Provider selection did not reach the isolated backend")
    verify_text(accounts / "two-accounts-dark.png", "fixture-native-one", "fixture-native-two")
    verify_text(accounts / "copilot-no-accounts-dark.png",
        "No GitHub accounts configured. Add accounts in the Accounts settings page.")
    verify_text(accounts / "codex-owned-dark.png", "The local Codex login is already assigned to fixture-native-one")
    # Tesseract reads the monospace "gh" in "gh auth login" as "fh" on Ubuntu and
    # clips the leading "w" in "winget install GitHub.cli" on macOS; "install
    # GitHub.cli" and "auth login" occur only on those steps.
    verify_text(accounts / "accounts-auth-help-dark.png", "To authenticate:", "install GitHub.cli",
        "auth login", "gh auth status")
    appearance = driver.drive("appearance", [("nav", "Appearance"), ("content", "Light"),
        ("field", "Accent", "#8246af"), ("save", "Accent"), ("capture", "appearance-light"),
        ("field", "Accent", "not-a-color"), ("save", "Accent"), ("capture", "invalid-color-light"),
        ("resize", 900, 650), ("key", "Tab"), ("capture", "keyboard-compact-light")], concurrent=True, record=True)
    saved = json.loads(config.read_text(encoding="utf-8-sig"))
    receipt = current_companion(output, "complete")
    ready = current_companion(output, "ready")
    captured = (appearance / "appearance-light.png").stat().st_mtime * 1000
    verify_companion_overlap(ready, receipt, captured)
    if saved["ui"]["accentColor"] != "#8246af" or saved["ui"]["enterpriseSlug"] != "fixture-concurrent-complete" or receipt["writes"] < 2:
        if session == "macos":
            # Preserve the failed concurrent result. These bounded comparisons
            # collect a cause; they cannot turn the original failure into a pass.
            (output / "failed-concurrent-config.json").write_text(json.dumps(saved), encoding="utf-8")
            comparison = {}
            for name, theme_actions, expected in (
                ("with-theme-change", [("content", "Dark"), ("content", "Light")], "#51a26b"),
                ("without-theme-change", [], "#a1624b")):
                try:
                    driver.drive("input-diagnostic-" + name, [("nav", "Appearance"), *theme_actions,
                        ("field", "Accent", expected), ("save", "Accent"),
                        ("capture", "standalone-accent")])
                    comparison[name] = dict(saved=json.loads(config.read_text(encoding="utf-8-sig"))["ui"]["accentColor"] == expected)
                except Exception as diagnostic_error:
                    comparison[name] = dict(errorType=type(diagnostic_error).__name__)
            (output / "mac-input-comparison.json").write_text(json.dumps(comparison), encoding="utf-8")
        raise RuntimeError("Concurrent real Electron/native saves lost an edit")
    if saved["packageQualificationSentinel"] != {"preserve": True}:
        raise RuntimeError("Unknown shared config fields were lost")
    verify_text(appearance / "keyboard-compact-light.png", "six-digit hex color")
    cache_file = seed_native_data_cache(cache_dir)
    with isolated_cache(cache_dir):
        preferences = driver.drive("preferences", [("nav", "Pull requests"), ("content", "10"), ("wait_text", "Saved"),
            ("content", "Automatic refresh: on"), ("wait_text", "Saved"), ("capture", "pr-light"), ("nav", "Copilot"),
            ("content", "fixture-native-one"), ("wait_text", "Saved"),
            ("field", "Model ID|Model 1D|Model lD", "fixture-model"),
            ("save", "Model ID|Model 1D|Model lD"), ("wait_text", "Saved"), ("capture", "copilot-light"),
            # The summary is the panel's last block: scroll to the end so a small
            # window (Windows) shows the whole box, not just its heading.
            ("wait_scroll_text", "Current Configuration"), ("wheel", -2400), ("wait_text", "Current Configuration"),
            ("capture", "copilot-summary-light"), ("wheel", 2400),
            ("nav", "Notifications"), ("content", "Review completion sound: off"), ("wait_text", "Review completion sound: on"),
            ("field", "Notification audio file", "relative.wav"), ("save", "Notification audio file"),
            ("capture", "invalid-audio-light"), ("nav", "Weather"), ("capture", "weather-status-light"),
            ("nav", "Advanced"), ("wait_text", "Cached Data"), ("capture", "advanced-light"),
            ("content", "Clear cached data"), ("wait_text", "Native cached data cleared"),
            ("capture", "advanced-cleared-light")])
    verify_text(preferences / "invalid-audio-light.png", "absolute")
    verify_text(preferences / "advanced-light.png", "Cached Data", "2 entries", "KiB")
    verify_cache_cleared(preferences / "advanced-cleared-light.png")
    if cache_file.exists():
        raise RuntimeError("Clear cached data did not remove native-data-cache.json (light)")
    # Tesseract split "Account: fixture-native-one" into "account" and
    # "ixture-native-one" on Ubuntu (run 45021593449). The picker above also
    # names the account, so require it after the summary heading instead.
    summary = preferences / "copilot-summary-light.png"
    verify_text(summary, "Current Configuration", "Account", "Model: fixture-model")
    if "native-one" not in summary.with_suffix(".ocr.txt").read_text(encoding="utf-8").split("current configuration", 1)[-1]:
        raise MissingVisibleText("Settings screenshot is missing the summary's account")
    for name in ("weather-status-light", "advanced-light"):
        verify_feedback_scope(preferences / (name + ".png"))
    snapshot = backend.query("settings:get")
    if snapshot["pr"]["refreshInterval"] != 10 or snapshot["pr"]["autoRefresh"] is not False or snapshot["copilot"]["model"] != "fixture-model" or snapshot["copilot"].get("ghAccount") != "fixture-native-one":
        raise RuntimeError("Synced settings did not reach Convex")
    cache_file = seed_native_data_cache(cache_dir)
    with isolated_cache(cache_dir):
        restarted = driver.drive("restart", [("nav", "Appearance"), ("capture", "persisted-light"),
            ("resize", 900, 650), ("capture", "persisted-compact-light"), ("content", "Dark"),
            ("capture", "persisted-compact-dark"), ("resize", 1200, 820), ("nav", "Accounts"),
            ("capture", "accounts-after-restart-dark"),
            ("nav", "Advanced"), ("wait_text", "Cached Data"), ("capture", "advanced-dark"),
            ("content", "Clear cached data"), ("wait_text", "Native cached data cleared"),
            ("capture", "advanced-cleared-dark")])
    verify_color(restarted / "persisted-light.png", "#8246af", session)
    verify_text(restarted / "accounts-after-restart-dark.png", "fixture-native-one", "fixture-native-two")
    verify_text(restarted / "advanced-dark.png", "Cached Data", "2 entries", "KiB")
    verify_cache_cleared(restarted / "advanced-cleared-dark.png")
    if cache_file.exists():
        raise RuntimeError("Clear cached data did not remove native-data-cache.json (dark)")
    font = "DejaVu Sans" if session == "x11" else "Arial"
    mono = "DejaVu Sans Mono" if session == "x11" else "Courier New"
    driver.drive("appearance-controls", [("nav", "Appearance"), ("wheel", -2400),
        ("capture", "fonts-and-dashboard-dark"), ("field", "Interface font", font), ("save", "Interface font"),
        ("field", "Monospace font", mono), ("save", "Monospace font"), ("wheel", -2400),
        ("content", "Command Center: hidden"), ("capture", "applied-fonts-dashboard-dark")])
    saved = json.loads(config.read_text(encoding="utf-8-sig"))
    if saved["ui"]["fontFamily"] != font or saved["ui"]["monoFontFamily"] != mono or not saved["ui"]["dashboardCards"]["command-center"]:
        raise RuntimeError("Font and dashboard visibility edits did not persist")
    drafts = driver.drive("retained-drafts", [("nav", "Appearance"), ("wheel", -2400),
        ("field", "Interface font", "Draft font"), ("nav", "Accounts"), ("wheel", -2400),
        ("field", "GitHub enterprise slug", "draft-enterprise"), ("nav", "Notifications"), ("wheel", 2400),
        ("field", "Notification audio file", "draft audio"), ("key", "Tab"),
        ("nav", "Appearance"), ("wheel", 2400),
        ("content", "Light"), ("content", "Dark"), ("wheel", -2400),
        ("capture", "theme-retained-font-dark"), ("nav", "Accounts"), ("wheel", -2400),
        ("capture", "theme-retained-enterprise-dark"), ("nav", "Notifications"), ("wheel", 2400),
        ("capture", "theme-retained-audio-dark")], record=True)
    for name, label, expected in (("font", "Interface font", "Draft font"),
            ("enterprise", "GitHub enterprise slug", "draft-enterprise"),
            ("audio", "Notification audio file", "draft audio")):
        verify_draft(drafts / f"theme-retained-{name}-dark.png", label, expected)
    saved = json.loads(config.read_text(encoding="utf-8-sig"))
    if saved["ui"]["fontFamily"] != font or saved["ui"]["enterpriseSlug"] != "fixture-concurrent-complete" or saved["notifications"]["reviewCompleteSoundPath"]:
        raise RuntimeError("Theme changes committed an unrelated unsaved draft")
    # Help > About Buddy (AboutModal.tsx).
    about = driver.drive("about", [("click", "Help"), ("click", "About Buddy"), ("sleep", 1),
        ("capture", "about-dark"), ("key", "Escape")])
    verify_text(about / "about-dark.png", "HemSoft Developments", "Your Universal Productivity Companion",
        "View on GitHub", "Native (Rust)")
    (output / "qualification.json").write_text(json.dumps(dict(result="passed", session=session, largeWindow=driver.large_size,
        binarySha256=hashlib.sha256(executable.read_bytes()).hexdigest(), checks=["two native accounts", "provider selection", "Codex owner disables other accounts", "authentication help",
        "Copilot account picker", "Copilot no-accounts warning", "Copilot current configuration", "all seven panels",
        "real Electron/native concurrent writes", "unknown fields", "invalid color/audio", "Convex preferences", "restart", "retained unrelated drafts", "Settings category activity and restart non-replay", "About dialog", "light/dark", "keyboard Tab", f"{driver.large_size[0]}x{driver.large_size[1]}/900x650"]), indent=2))


def main():
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("BUDDY_SETTINGS_FIXTURE") != "1":
        raise RuntimeError("Settings qualification requires disposable GitHub Actions fixtures")
    parser = argparse.ArgumentParser()
    parser.add_argument("--executable", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--session", choices=("windows", "macos", "x11"), required=True)
    parser.add_argument("--compare-placement", action="store_true")
    parser.add_argument("--package-directory", type=Path)
    args = parser.parse_args()
    if args.compare_placement:
        if args.session != "macos" or args.package_directory is None:
            parser.error("Placement comparison requires installed Mac package provenance")
        placement_compare.run_pair(args.executable.resolve(strict=True), args.output, HERE.parent.parent,
                                   args.package_directory, qualify, SettingsBackend)
        return
    if args.package_directory is not None:
        parser.error("Package provenance is only for explicit placement comparison")
    if args.output.exists():
        raise RuntimeError("Settings evidence requires a fresh output directory")
    checkout = HERE.parent.parent
    with SettingsBackend(checkout) as backend:
        qualify(args.executable.resolve(strict=True), args.output.resolve(), args.session, checkout, backend)


if __name__ == "__main__":
    main()

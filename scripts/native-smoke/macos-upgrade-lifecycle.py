"""Installed macOS native DMG upgrade persistence qualification on disposable CI hosts."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
VALID_TARGETS = {
    "arm64": "aarch64-apple-darwin",
    "x86_64": "x86_64-apple-darwin",
}


def load(path):
    spec = importlib.util.spec_from_file_location(path.stem.replace("-", "_"), path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def read_json(path):
    return json.loads(Path(path).read_text(encoding="utf-8-sig"))


def write_json(path, value):
    Path(path).parent.mkdir(parents=True, exist_ok=True)
    Path(path).write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


def require_runner(output):
    if sys.platform != "darwin" or os.environ.get("GITHUB_ACTIONS") != "true":
        raise RuntimeError("macOS upgrade lifecycle qualification requires a disposable GitHub Actions macOS runner")
    raw_root = os.environ.get("RUNNER_TEMP", "")
    root = Path(raw_root)
    if not raw_root or not root.is_absolute() or not root.is_dir() or root.is_symlink():
        raise RuntimeError("An absolute owned RUNNER_TEMP directory is required")
    target = Path(output).resolve()
    if target.exists() or not target.is_relative_to(root.resolve()) or target == root.resolve():
        raise RuntimeError("A fresh macOS lifecycle evidence directory within RUNNER_TEMP is required")
    return target


def validate_manifest(package_directory, head, machine):
    manifest = read_json(package_directory / "build.json")
    expected_target = VALID_TARGETS.get(machine)
    if expected_target is None:
        raise RuntimeError(f"Unsupported macOS architecture: {machine!r}")
    if (
        manifest.get("sourceDirty")
        or manifest.get("sourceSha") != head
        or manifest.get("profile") != "release"
        or manifest.get("target") != expected_target
    ):
        raise RuntimeError("Expected the committed current-head macOS release package")
    dmg = package_directory / manifest["package"]["file"]
    if dmg.parent != package_directory or not dmg.is_file() or digest(dmg) != manifest["package"]["sha256"]:
        raise RuntimeError("macOS DMG checksum or path mismatch")
    return manifest, dmg


def install_bundle_from_dmg(dmg, applications_dir, version, expected_signed_sha=None):
    mount_point = Path(tempfile.mkdtemp(prefix="buddy-macos-dmg-", dir=os.environ["RUNNER_TEMP"]))
    mounted = False
    try:
        subprocess.run(
            ["hdiutil", "attach", str(dmg), "-nobrowse", "-readonly", "-mountpoint", str(mount_point)],
            check=True,
            capture_output=True,
            text=True,
            timeout=120,
        )
        mounted = True
        app = applications_dir / "Buddy Native.app"
        if app.exists():
            shutil.rmtree(app)
        subprocess.run(
            ["ditto", str(mount_point / "Buddy Native.app"), str(app)],
            check=True,
            capture_output=True,
            text=True,
            timeout=120,
        )
    finally:
        if mounted:
            subprocess.run(["hdiutil", "detach", str(mount_point)], check=True, capture_output=True, text=True, timeout=60)
        shutil.rmtree(mount_point, ignore_errors=True)

    plist = app / "Contents/Info.plist"
    checks = {
        "CFBundleIdentifier": "com.hemsoft.buddy.native",
        "CFBundleShortVersionString": version,
        "LSMinimumSystemVersion": "15.0",
    }
    for key, expected in checks.items():
        actual = subprocess.check_output(
            ["/usr/libexec/PlistBuddy", "-c", f"Print {key}", str(plist)],
            text=True,
            timeout=30,
        ).strip()
        if actual != expected:
            raise RuntimeError(f"Unexpected {key}: {actual!r} != {expected!r}")

    bundled_license = app / "Contents/Resources/LICENSE"
    if not bundled_license.is_file() or bundled_license.read_bytes() != (ROOT / "LICENSE").read_bytes():
        raise RuntimeError("Bundled macOS LICENSE file is missing or differs from repository LICENSE")

    subprocess.run(
        ["/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister", "-f", str(app)],
        check=True,
        capture_output=True,
        text=True,
        timeout=60,
    )
    subprocess.run(["codesign", "--verify", "--deep", "--strict", str(app)], check=True, capture_output=True, text=True, timeout=60)
    executable = app / "Contents/MacOS/buddy-native"
    # cargo-packager ad-hoc signs Buddy Native.app after build.json hashes the
    # unsigned target/release/buddy binary, so the DMG SHA-256 and codesign
    # authenticate the bundle while the signed binary SHA-256 must match across reinstall.
    signed_sha = digest(executable)
    if expected_signed_sha is not None and signed_sha != expected_signed_sha:
        raise RuntimeError("Reinstalled macOS signed binary SHA-256 does not match initial DMG install")
    return app, executable, signed_sha


def app_environment(profile, backend_url):
    home = profile / "home"
    gh_config = profile / "empty-gh"
    home.mkdir(parents=True, exist_ok=True)
    gh_config.mkdir(parents=True, exist_ok=True)
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
        "HOME": str(home),
        "TMPDIR": os.environ.get("TMPDIR", os.environ.get("RUNNER_TEMP", "/tmp")),
        "BUDDY_CONFIG_PATH": str(profile / "config.json"),
        "BUDDY_CONVEX_URL": backend_url,
        "GH_CONFIG_DIR": str(gh_config),
    }
    for key in ("USER", "LOGNAME", "LANG", "LC_ALL"):
        if key in os.environ:
            env[key] = os.environ[key]
    return env


def window_bounds(pid):
    script = (
        f'tell application "System Events" to tell first application process whose unix id is {pid}\n'
        'return {position of window 1, size of window 1}\n'
        'end tell'
    )
    raw = subprocess.check_output(["osascript", "-e", script], text=True, timeout=30).strip()
    values = [int(v) for v in re.findall(r"-?\d+", raw)]
    if len(values) != 4:
        raise RuntimeError(f"Unreadable macOS window bounds: {raw!r}")
    return dict(x=values[0], y=values[1], width=values[2], height=values[3])


def launch_and_verify(executable, profile, backend_url, *, resize_to=None, expect_size=None):
    desktop = load(HERE / "desktop.py")
    env = app_environment(profile, backend_url)
    process = subprocess.Popen(
        [str(executable)],
        cwd=str(profile),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    window = desktop.UnixWindow(process, "macos")
    try:
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            if process.poll() is not None:
                stdout, stderr = process.communicate(timeout=5)
                raise RuntimeError(
                    f"Buddy Native exited early ({process.returncode}): {stderr.decode('utf-8', 'replace')[-2000:]}"
                )
            try:
                if window.ready():
                    break
            except RuntimeError:
                pass
            time.sleep(0.25)
        else:
            raise RuntimeError("Owned macOS Buddy Native window did not appear within 60 s")

        time.sleep(2.5)
        if resize_to is not None:
            window.resize(resize_to[0], resize_to[1])
            time.sleep(2.0)
        bounds = window_bounds(process.pid)
        if expect_size is not None:
            if abs(bounds["width"] - expect_size[0]) > 6 or abs(bounds["height"] - expect_size[1]) > 6:
                raise RuntimeError(
                    f"Post-upgrade macOS window size {bounds['width']}x{bounds['height']} did not restore {expect_size[0]}x{expect_size[1]}"
                )
        window.key("q", control=True)
        exit_code = process.wait(timeout=30)
        if exit_code != 0:
            raise RuntimeError(f"Buddy Native exited with code {exit_code} after Cmd+Q")
        return bounds
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)


def seed_profile(profile):
    config = {
        "github": {"accounts": [{"username": "macos-upgrade-fixture", "org": "fixture-org", "usageProvider": "copilot"}]},
        "ui": {
            "theme": "dark",
            "accentColor": "#0e639c",
            "fontColor": "#cccccc",
            "bgPrimary": "#1e1e1e",
            "bgSecondary": "#252526",
            "statusBarBg": "#181818",
            "statusBarFg": "#9d9d9d",
            "dashboardCards": {"weather": False, "workspace-pulse": False, "command-center": True, "finance": False},
        },
        "native": {"activeSection": None},
        "macosUpgradeSentinel": {"keep": True},
    }
    window_state = {"x": 60, "y": 40, "width": 920, "height": 640, "isMaximized": False, "isFullScreen": False}
    zoom_state = {"zoomFactor": 1.0}
    write_json(profile / "config.json", config)
    write_json(profile / "window-state.json", window_state)
    write_json(profile / "zoom-level.json", zoom_state)


def assert_profile_preserved(profile, expected_size):
    config = read_json(profile / "config.json")
    accounts = config.get("github", {}).get("accounts", [])
    if not any(a.get("username") == "macos-upgrade-fixture" for a in accounts):
        raise RuntimeError("Seeded GitHub account was lost from config.json during macOS upgrade")
    if config.get("macosUpgradeSentinel", {}).get("keep") is not True:
        raise RuntimeError("Unknown config.json sentinel was lost during macOS upgrade")
    window_state = read_json(profile / "window-state.json")
    if (
        abs(window_state.get("width", 0) - expected_size[0]) > 6
        or abs(window_state.get("height", 0) - expected_size[1]) > 6
    ):
        raise RuntimeError(f"Saved window-state.json did not keep {expected_size}: {window_state!r}")
    zoom_state = read_json(profile / "zoom-level.json")
    if zoom_state.get("zoomFactor") != 1.0:
        raise RuntimeError(f"zoom-level.json changed unexpectedly: {zoom_state!r}")


def expected_version_output(version):
    return f"Buddy Native {version}"


def qualify(package_directory, output):
    output = require_runner(output)
    output.mkdir(parents=True)
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    machine = os.uname().machine
    manifest, dmg = validate_manifest(package_directory, head, machine)
    version = manifest["version"]
    expected_sha = manifest["binarySha256"]

    applications = Path(tempfile.mkdtemp(prefix="buddy-macos-apps-", dir=os.environ["RUNNER_TEMP"]))
    profile = output / "profile"
    profile.mkdir()
    seed_profile(profile)

    backend_module = load(HERE / "settings-backend.py")
    github = load(HERE / "github-desktop.py")
    try:
        with backend_module.SettingsBackend(ROOT) as backend:
            github.mutate(backend, "githubAccounts:create", dict(username="macos-upgrade-fixture", org="fixture-org", usageProvider="copilot"))
            github.mutate(backend, "bookmarks:create", dict(url="https://example.invalid/macos-upgrade", title="macOS upgrade bookmark", category="Lifecycle"))
            job = github.mutate(
                backend,
                "jobs:create",
                dict(name="macOS upgrade inert job", workerType="exec", config=dict(command="exit 0", shell="bash", cwd=str(profile), timeout=1000)),
            )
            github.mutate(
                backend,
                "schedules:create",
                dict(jobId=job, name="macOS upgrade paused schedule", cron="0 12 * * *", timezone="UTC", enabled=False, missedPolicy="skip"),
            )

            app, executable, signed_sha = install_bundle_from_dmg(dmg, applications, version)
            expected_version = expected_version_output(version)
            observed_version = subprocess.check_output([str(executable), "--version"], text=True, timeout=30).strip()
            if observed_version != expected_version:
                raise RuntimeError(f"Unexpected pre-upgrade --version: {observed_version!r} != {expected_version!r}")

            # Fit comfortably within the default 1024x768 macos-15 work area (~684 pt height)
            # while remaining above Buddy's 800x600 minimum window size and distinct from 920x640.
            target_size = (880, 620)
            pre_upgrade_bounds = launch_and_verify(executable, profile, backend.url, resize_to=target_size)
            assert_profile_preserved(profile, target_size)
            pre_upgrade_window_state = read_json(profile / "window-state.json")

            # Stamp a marker inside the installed bundle so in-place replacement is provable.
            marker = app / "Contents/Resources/.pre-upgrade-bundle-marker"
            marker.write_text("pre-upgrade", encoding="utf-8")

            app, executable, post_signed_sha = install_bundle_from_dmg(
                dmg, applications, version, expected_signed_sha=signed_sha
            )
            if marker.exists():
                raise RuntimeError("In-place macOS bundle replacement left pre-upgrade bundle marker behind")

            post_version = subprocess.check_output([str(executable), "--version"], text=True, timeout=30).strip()
            if post_version != expected_version:
                raise RuntimeError(f"Unexpected post-upgrade --version: {post_version!r} != {expected_version!r}")

            post_upgrade_bounds = launch_and_verify(executable, profile, backend.url, expect_size=target_size)
            assert_profile_preserved(profile, target_size)
            post_upgrade_window_state = read_json(profile / "window-state.json")
            for key in ("x", "y", "width", "height"):
                if abs(pre_upgrade_window_state[key] - post_upgrade_window_state[key]) > 4:
                    raise RuntimeError(f"Saved macOS window-state.json {key} drifted across upgrade")

            accounts = backend.query("githubAccounts:list")
            bookmarks = backend.query("bookmarks:list")
            schedules = backend.query("schedules:list")
            jobs = backend.query("jobs:list")
            if not any(a.get("username") == "macos-upgrade-fixture" for a in accounts):
                raise RuntimeError("Convex githubAccounts data missing after macOS upgrade")
            if not any(b.get("title") == "macOS upgrade bookmark" for b in bookmarks):
                raise RuntimeError("Convex bookmarks data missing after macOS upgrade")
            if not any(s.get("name") == "macOS upgrade paused schedule" for s in schedules):
                raise RuntimeError("Convex schedules data missing after macOS upgrade")
            if not any(j.get("name") == "macOS upgrade inert job" for j in jobs):
                raise RuntimeError("Convex jobs data missing after macOS upgrade")

            receipt = {
                "result": "passed",
                "architecture": machine,
                "target": manifest["target"],
                "version": version,
                "sourceSha": head,
                "binarySha256": expected_sha,
                "signedBundleBinarySha256": post_signed_sha,
                "bundleReplacedCleanly": True,
                "preUpgradeWindow": pre_upgrade_bounds,
                "postUpgradeWindow": post_upgrade_bounds,
                "configPreserved": True,
                "windowStatePreserved": True,
                "zoomLevelPreserved": True,
                "convexDataPreserved": True,
            }
            write_json(output / "macos-upgrade-lifecycle.json", receipt)
    finally:
        shutil.rmtree(applications, ignore_errors=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--package-directory", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    qualify(args.package_directory.resolve(strict=True), args.output)


if __name__ == "__main__":
    main()

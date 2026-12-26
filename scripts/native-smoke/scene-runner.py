"""Time, bound, and aggregate installed-package scenes across Windows, Linux, and macOS."""
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform as py_platform
import signal
import subprocess
import sys
import time

SUPPORTED_PLATFORMS = ("windows", "linux", "macos")
SESSION_BY_PLATFORM = {"windows": "windows", "linux": "x11", "macos": "macos"}
TERMINAL_STATES = {"passed", "failed", "timed-out", "interrupted"}


def _terminate_process_tree(process):
    """Stop the scene process and all owned descendants on POSIX or Windows."""
    if os.name == "posix":
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass
        finally:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait()
        return

    if os.name == "nt":
        subprocess.run(
            ["taskkill", "/PID", str(process.pid), "/T", "/F"],
            check=False,
            capture_output=True,
            timeout=30,
        )
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        return

    process.kill()
    process.wait()


def run_scene(name, command, timeout, receipts, env=None):
    if timeout <= 0:
        raise ValueError("A positive scene budget is required")
    receipts.parent.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()

    def record(state, **details):
        value = dict(
            scene=name,
            state=state,
            at=datetime.now(timezone.utc).isoformat(),
            elapsedSeconds=round(time.monotonic() - started, 3),
            **details,
        )
        with receipts.open("a", encoding="utf-8") as stream:
            stream.write(json.dumps(value) + "\n")
        print("native-scene " + json.dumps(value), flush=True)

    record("started", timeoutSeconds=timeout)
    popen_kwargs = {"env": env}
    if os.name == "posix":
        popen_kwargs["start_new_session"] = True
    elif os.name == "nt":
        # Do not isolate Windows into a new process group: that disables Ctrl+C
        # for inherited descendants and breaks the terminal interrupt scene.
        # taskkill /PID <pid> /T /F terminates owned descendants by PID tree.
        pass
    else:
        raise ValueError(f"Unsupported operating system: {os.name}")

    process = subprocess.Popen(command, **popen_kwargs)
    try:
        code = process.wait(timeout=timeout)
    except (subprocess.TimeoutExpired, KeyboardInterrupt) as failure:
        # Kill the owned process tree, not just the Python driver. OCR, the app
        # and fixture backends must not survive a timed-out scene.
        _terminate_process_tree(process)
        record("timed-out" if isinstance(failure, subprocess.TimeoutExpired) else "interrupted")
        return 124 if isinstance(failure, subprocess.TimeoutExpired) else 130
    record("passed" if code == 0 else "failed", exitCode=code)
    return code if code >= 0 else 1


def load_manifest(path):
    manifest = json.loads(Path(path).read_text(encoding="utf-8"))
    if manifest.get("version") != 1 or not isinstance(manifest.get("scenes"), list):
        raise ValueError(f"Invalid scene manifest format: {path}")
    seen = set()
    for entry in manifest["scenes"]:
        name = entry.get("name")
        if not name or not isinstance(name, str) or name in seen:
            raise ValueError(f"Invalid or duplicate scene name in manifest: {name!r}")
        seen.add(name)
        if not entry.get("script") or entry.get("timeoutSeconds", 0) <= 0:
            raise ValueError(f"Invalid script or timeout for scene {name!r}")
        subdir = entry.get("outputSubdir", name)
        if isinstance(subdir, dict):
            for plat in entry.get("platforms", []):
                if not subdir.get(plat):
                    raise ValueError(f"Scene {name!r} requires a non-empty outputSubdir for {plat!r}")
        elif not subdir:
            raise ValueError(f"Scene {name!r} requires a non-empty outputSubdir")
    _validate_shards(manifest)
    return manifest


def _validate_shards(manifest):
    shards = manifest.get("shards")
    if shards is None:
        return
    if not isinstance(shards, dict):
        raise ValueError("Manifest 'shards' must be a mapping keyed by platform")
    for target_platform in SUPPORTED_PLATFORMS:
        entries = shards.get(target_platform)
        if not isinstance(entries, list) or not entries:
            raise ValueError(f"Manifest shards for {target_platform!r} must be a non-empty list")
        expected = {
            s["name"]
            for s in manifest["scenes"]
            if _supports_platform(s, target_platform, include_container=True)
        }
        seen_shards = set()
        assigned = []
        for item in entries:
            shard_name = item.get("shard") if isinstance(item, dict) else None
            shard_scenes = item.get("scenes") if isinstance(item, dict) else None
            if not shard_name or not isinstance(shard_name, str) or shard_name in seen_shards:
                raise ValueError(f"Invalid or duplicate shard name for {target_platform!r}: {shard_name!r}")
            if not isinstance(shard_scenes, list) or not shard_scenes:
                raise ValueError(f"Shard {shard_name!r} for {target_platform!r} must list at least one scene")
            seen_shards.add(shard_name)
            assigned.extend(shard_scenes)
        if len(assigned) != len(set(assigned)):
            raise ValueError(f"Duplicate scene across shards for {target_platform!r}")
        if set(assigned) != expected:
            missing = sorted(expected - set(assigned))
            extra = sorted(set(assigned) - expected)
            raise ValueError(
                f"Shard assignment mismatch for {target_platform!r}: missing={missing}, extra={extra}"
            )


def parse_requested_scenes(raw):
    if not raw or not raw.strip():
        return None
    parts = [part.strip() for part in raw.split(",")]
    if any(not part for part in parts):
        raise ValueError(f"Empty scene name in filter: {raw!r}")
    ordered = []
    for part in parts:
        if part not in ordered:
            ordered.append(part)
    return ordered


def _supports_platform(entry, target_platform, include_container=False):
    if target_platform in entry.get("platforms", []):
        return True
    return include_container and target_platform in entry.get("containerPlatforms", [])


def select_scenes(manifest, target_platform, requested_raw=None, include_container=False):
    if target_platform not in SUPPORTED_PLATFORMS:
        raise ValueError(f"Unsupported platform {target_platform!r}; expected one of {SUPPORTED_PLATFORMS}")
    available = [
        entry
        for entry in manifest["scenes"]
        if _supports_platform(entry, target_platform, include_container=include_container)
    ]
    by_name = {entry["name"]: entry for entry in available}
    requested = parse_requested_scenes(requested_raw)
    if requested is None:
        return available
    invalid = [name for name in requested if name not in by_name]
    if invalid:
        valid_names = ", ".join(by_name.keys())
        raise ValueError(
            f"Unknown or unsupported scene(s) for {target_platform}: {', '.join(invalid)}. "
            f"Valid scenes: {valid_names}"
        )
    return [by_name[name] for name in requested]


def plan_linux_scenes(manifest, requested_raw=None):
    selected = select_scenes(manifest, "linux", requested_raw, include_container=True)
    run_container_desktop = any(entry["name"] == "desktop" for entry in selected)
    host_scenes = [entry["name"] for entry in selected if "linux" in entry.get("platforms", [])]
    return {
        "runContainerDesktop": run_container_desktop,
        "hostScenes": host_scenes,
    }


def _expand_expected_receipt_names(target_platform, scene_names):
    expanded = []
    for name in scene_names:
        if target_platform == "linux" and name == "desktop":
            expanded.extend(["desktop-x11", "desktop-wayland"])
        else:
            expanded.append(name)
    return expanded


def plan_shards(manifest, target_platform, requested_raw=None):
    selected = select_scenes(manifest, target_platform, requested_raw, include_container=True)
    selected_names = [entry["name"] for entry in selected]
    if requested_raw and requested_raw.strip():
        shards = [{"shard": "diagnostic", "scenes": ",".join(selected_names)}]
    else:
        raw_shards = manifest.get("shards", {}).get(target_platform)
        if not raw_shards:
            raise ValueError(f"No shards defined in manifest for platform {target_platform!r}")
        shards = [
            {"shard": item["shard"], "scenes": ",".join(item["scenes"])}
            for item in raw_shards
        ]
    return {
        "shards": shards,
        "expectedScenes": _expand_expected_receipt_names(target_platform, selected_names),
        "needsTerminalProbe": "terminal" in selected_names,
    }


def merge_receipt_files(search_root, merged_path):
    merged_path = Path(merged_path)
    merged_path.parent.mkdir(parents=True, exist_ok=True)
    lines = []
    root = Path(search_root)
    if root.exists():
        for receipt_file in sorted(root.rglob("scene-timings.jsonl")):
            if receipt_file.resolve() == merged_path.resolve():
                continue
            for raw_line in receipt_file.read_text(encoding="utf-8").splitlines():
                line = raw_line.strip()
                if line:
                    lines.append(line)
    merged_path.write_text(("\n".join(lines) + "\n") if lines else "", encoding="utf-8")
    return merged_path


def resolve_output_dir(entry, target_platform, output_root):
    subdir = entry.get("outputSubdir", entry["name"])
    if isinstance(subdir, dict):
        subdir = subdir[target_platform]
    return output_root / subdir if subdir else output_root


def build_scene_invocation(
    entry,
    script_dir,
    target_platform,
    executable,
    output_root,
    version,
    source_sha,
    package_directory=None,
    arch=None,
    intel_multiplier=2,
    skip_placement_comparison=False,
    python_executable=None,
    base_env=None,
):
    py = python_executable or sys.executable
    scene_output = resolve_output_dir(entry, target_platform, Path(output_root))
    command = [
        py,
        str(Path(script_dir) / entry["script"]),
        "--executable",
        str(executable),
        "--output",
        str(scene_output),
    ]
    if entry.get("needsVersion"):
        command.extend(["--version", str(version)])
    if entry.get("needsSourceSha"):
        command.extend(["--source-sha", str(source_sha)])
    if entry.get("needsSession"):
        command.extend(["--session", SESSION_BY_PLATFORM[target_platform]])
    if (
        entry.get("comparePlacementOnMacArm64")
        and target_platform == "macos"
        and arch == "arm64"
        and not skip_placement_comparison
    ):
        if not package_directory:
            raise ValueError("settings on macOS arm64 requires --package-directory")
        command.extend(["--compare-placement", "--package-directory", str(package_directory)])
    if target_platform == "linux" and entry.get("needsSecretSessionOnLinux"):
        command = ["bash", str(Path(script_dir) / "todoist-secret-session.sh"), *command]

    env = dict(os.environ if base_env is None else base_env)
    if entry.get("needsSettingsFixture"):
        env["BUDDY_SETTINGS_FIXTURE"] = "1"
    else:
        env.pop("BUDDY_SETTINGS_FIXTURE", None)

    timeout = float(entry["timeoutSeconds"])
    if target_platform == "macos" and arch == "x86_64":
        timeout *= float(intel_multiplier)
    return command, env, timeout


def evaluate_receipts(expected_names, receipts_path):
    terminal = {}
    if receipts_path.exists():
        for raw_line in receipts_path.read_text(encoding="utf-8").splitlines():
            line = raw_line.strip()
            if not line:
                continue
            record = json.loads(line)
            if record.get("state") in TERMINAL_STATES:
                terminal[record["scene"]] = record

    results = []
    for name in expected_names:
        record = terminal.get(name)
        if record is None:
            results.append({"scene": name, "state": "missing", "exitCode": None, "elapsedSeconds": 0.0})
        else:
            results.append(
                {
                    "scene": name,
                    "state": record["state"],
                    "exitCode": record.get("exitCode"),
                    "elapsedSeconds": record.get("elapsedSeconds", 0.0),
                }
            )
    passed = [r for r in results if r["state"] == "passed"]
    failed = [r for r in results if r["state"] not in {"passed", "missing"}]
    missing = [r for r in results if r["state"] == "missing"]
    return {
        "expectedScenes": list(expected_names),
        "results": results,
        "passedCount": len(passed),
        "failedCount": len(failed),
        "missingCount": len(missing),
        "totalElapsedSeconds": round(sum(float(r["elapsedSeconds"]) for r in results), 3),
        "allPassed": len(passed) == len(expected_names) and len(expected_names) > 0,
    }


def format_markdown_summary(summary, target_platform, arch):
    header = f"## Native scenes ({target_platform}, {arch})"
    lines = [
        header,
        "",
        "| Scene | Status | Exit | Duration (s) |",
        "| --- | --- | ---: | ---: |",
    ]
    for row in summary["results"]:
        exit_text = "-" if row["exitCode"] is None else str(row["exitCode"])
        lines.append(
            f"| `{row['scene']}` | {row['state']} | {exit_text} | {row['elapsedSeconds']:.1f} |"
        )
    lines.extend(
        [
            "",
            (
                f"Passed: {summary['passedCount']}/{len(summary['expectedScenes'])}; "
                f"Failed: {summary['failedCount']}; Missing: {summary['missingCount']}; "
                f"Total: {summary['totalElapsedSeconds']:.1f}s"
            ),
            "",
        ]
    )
    return "\n".join(lines)


def write_suite_summary(expected_names, receipts_path, summary_file, target_platform, arch, step_summary_path=None):
    summary = evaluate_receipts(expected_names, Path(receipts_path))
    summary["platform"] = target_platform
    summary["arch"] = arch
    summary_file = Path(summary_file)
    summary_file.parent.mkdir(parents=True, exist_ok=True)
    summary_file.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")

    markdown = format_markdown_summary(summary, target_platform, arch)
    print(markdown, flush=True)
    target_step_summary = step_summary_path or os.environ.get("GITHUB_STEP_SUMMARY")
    if target_step_summary:
        with Path(target_step_summary).open("a", encoding="utf-8") as stream:
            stream.write(markdown + "\n")
    return summary


def run_suite(
    manifest_path,
    target_platform,
    executable,
    output_root,
    version,
    source_sha,
    package_directory=None,
    arch=None,
    requested_raw=None,
    extra_expected_raw=None,
    skip_placement_comparison=False,
    receipts_path=None,
    summary_path=None,
    runner=run_scene,
    step_summary_path=None,
):
    manifest = load_manifest(manifest_path)
    selected = select_scenes(manifest, target_platform, requested_raw, include_container=False)
    if not selected:
        raise ValueError(f"No scenes selected for platform {target_platform!r}")
    resolved_arch = arch or py_platform.machine()
    output_dir = Path(output_root)
    output_dir.mkdir(parents=True, exist_ok=True)
    receipts = Path(receipts_path) if receipts_path else output_dir / "scene-timings.jsonl"
    summary_file = Path(summary_path) if summary_path else output_dir / "scene-summary.json"
    script_dir = Path(manifest_path).resolve().parent
    intel_multiplier = manifest.get("intelTimeoutMultiplier", 2)

    for entry in selected:
        command, env, timeout = build_scene_invocation(
            entry=entry,
            script_dir=script_dir,
            target_platform=target_platform,
            executable=executable,
            output_root=output_dir,
            version=version,
            source_sha=source_sha,
            package_directory=package_directory,
            arch=resolved_arch,
            intel_multiplier=intel_multiplier,
            skip_placement_comparison=skip_placement_comparison,
        )
        # Continue across scene failures so one run surfaces every broken scene,
        # but stop launching additional scenes if interrupted (exit code 130).
        if runner(entry["name"], command, timeout, receipts, env=env) == 130:
            break

    extra_expected = parse_requested_scenes(extra_expected_raw) or []
    expected_names = [*extra_expected, *[entry["name"] for entry in selected]]
    summary = write_suite_summary(
        expected_names,
        receipts,
        summary_file,
        target_platform,
        resolved_arch,
        step_summary_path=step_summary_path,
    )
    return 0 if summary["allPassed"] else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path)
    parser.add_argument("--platform", choices=SUPPORTED_PLATFORMS)
    parser.add_argument("--validate-scenes", action="store_true")
    parser.add_argument("--plan-linux", action="store_true")
    parser.add_argument("--plan-shards", action="store_true")
    parser.add_argument("--summarize", action="store_true")
    parser.add_argument("--merge-receipts", type=Path)
    parser.add_argument("--include-container-desktop", action="store_true")
    parser.add_argument("--scenes", default="")
    parser.add_argument("--extra-expected", default="")
    parser.add_argument("--expected", default="")
    parser.add_argument("--executable")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--version")
    parser.add_argument("--source-sha")
    parser.add_argument("--package-directory", type=Path)
    parser.add_argument("--arch")
    parser.add_argument("--skip-placement-comparison", action="store_true")
    parser.add_argument("--summary-json", type=Path)
    parser.add_argument("--name")
    parser.add_argument("--timeout", type=float)
    parser.add_argument("--receipts", type=Path)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()

    if args.summarize:
        if not args.platform or not args.output:
            parser.error("--summarize requires --platform and --output")
        expected = parse_requested_scenes(args.expected)
        if not expected:
            parser.error("--summarize requires non-empty --expected")
        receipts = args.receipts or (args.output / "scene-timings.jsonl")
        if args.merge_receipts:
            merge_receipt_files(args.merge_receipts, receipts)
        summary_file = args.summary_json or (args.output / "scene-summary.json")
        summary = write_suite_summary(
            expected,
            receipts,
            summary_file,
            args.platform,
            args.arch or py_platform.machine(),
        )
        raise SystemExit(0 if summary["allPassed"] else 1)

    if args.manifest:
        manifest = load_manifest(args.manifest)
        if args.plan_linux:
            print(json.dumps(plan_linux_scenes(manifest, args.scenes)))
            raise SystemExit(0)
        if not args.platform:
            parser.error("--platform is required with --manifest")
        if args.plan_shards:
            print(json.dumps(plan_shards(manifest, args.platform, args.scenes)))
            raise SystemExit(0)
        if args.validate_scenes:
            selected = select_scenes(
                manifest,
                args.platform,
                args.scenes,
                include_container=args.include_container_desktop,
            )
            print(json.dumps([entry["name"] for entry in selected]))
            raise SystemExit(0)
        for flag, value in (
            ("--executable", args.executable),
            ("--output", args.output),
            ("--version", args.version),
            ("--source-sha", args.source_sha),
        ):
            if not value:
                parser.error(f"{flag} is required in suite mode")
        code = run_suite(
            manifest_path=args.manifest,
            target_platform=args.platform,
            executable=args.executable,
            output_root=args.output,
            version=args.version,
            source_sha=args.source_sha,
            package_directory=args.package_directory,
            arch=args.arch,
            requested_raw=args.scenes,
            extra_expected_raw=args.extra_expected,
            skip_placement_comparison=args.skip_placement_comparison,
            receipts_path=args.receipts,
            summary_path=args.summary_json,
        )
        raise SystemExit(code)

    if not args.name or args.timeout is None or not args.receipts:
        parser.error("Single-scene mode requires --name, --timeout, and --receipts")
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("A scene command is required")
    raise SystemExit(run_scene(args.name, command, args.timeout, args.receipts))


if __name__ == "__main__":
    main()

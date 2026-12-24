"""Installed PTYs and prompt tools on disposable CI desktops and a local Convex backend."""
import argparse
import ctypes
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import time
import uuid

from desktop import fixture
import importlib.util

HERE = Path(__file__).resolve().parent


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), HERE / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


github = load("github-desktop")
settings = github.settings


def owned_output(raw):
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("BUDDY_SETTINGS_FIXTURE") != "1":
        raise RuntimeError("Terminal desktop qualification requires a disposable GitHub Actions runner")
    root = Path(os.environ.get("RUNNER_TEMP", ""))
    if not root.is_absolute() or not root.is_dir() or root.is_symlink():
        raise RuntimeError("An absolute owned runner directory is required")
    output = Path(raw).resolve()
    if output.exists() or not output.is_relative_to(root.resolve()) or output == root.resolve():
        raise RuntimeError("A fresh terminal evidence directory within RUNNER_TEMP is required")
    return output


def platform_key():
    return "windows" if os.name == "nt" else "macos" if sys.platform == "darwin" else "linux"


def write_config(path, change):
    value = json.loads(path.read_text(encoding="utf-8-sig"))
    change(value)
    path.write_text(json.dumps(value), encoding="utf-8")


def command_proof(output, nonce):
    proof, children = output / "command-proof.json", output / "owned-children.jsonl"
    # The markers are assembled by Python after Enter. The visible command line
    # cannot itself satisfy the screenshot's output assertions.
    # Clear the long echoed Python command and inset the real output. OCR must
    # read these complete markers, without terminal-border/command-line noise.
    code = ("import os,sys,json,subprocess,time,signal;from pathlib import Path;"
        "signal.signal(signal.SIGINT,lambda *_:(print('  NATIVE'+'INTERRUPTED',flush=True),sys.exit(0)));"
        "print(chr(27)+'[2J'+chr(27)+'[H'+chr(27)+'[31m'+'  NATIVE'+'COLOR'+chr(27)+'[0m');"
        "print('  NATIVE'+'READY');print('  資料界é');"
        "child=subprocess.Popen([sys.executable,'-c','import time;time.sleep(120)']);"
        f"Path({str(proof)!r}).write_text(json.dumps(dict(run={nonce!r},cwd=os.getcwd(),unicode='資料界é')),encoding='utf-8');"
        f"open({str(children)!r},'a',encoding='utf-8').write(json.dumps(dict(run={nonce!r},pids=[os.getpid(),child.pid]))+'\\n');"
        "time.sleep(120)")
    if os.name == "nt":
        return "python -c '" + code.replace("'", "''") + "'"
    return "python3 -c " + shlex.quote(code)


def verify_proof(output, nonce, workspace):
    value = json.loads((output / "command-proof.json").read_text(encoding="utf-8"))
    if value != dict(run=nonce, cwd=str(workspace), unicode="資料界é"):
        raise RuntimeError("The current terminal command did not run in its exact Unicode working directory")


def pid_running(pid):
    if os.name == "nt":
        from ctypes import wintypes
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel.OpenProcess.restype = wintypes.HANDLE
        kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
        kernel.WaitForSingleObject.restype = wintypes.DWORD
        kernel.CloseHandle.argtypes = [wintypes.HANDLE]
        handle = kernel.OpenProcess(0x00100000, False, pid)
        if not handle:
            if ctypes.get_last_error() == 87:
                return False
            raise RuntimeError("Could not verify the fixture child's process identity")
        try:
            result = kernel.WaitForSingleObject(handle, 0)
            if result not in (0, 258):
                raise RuntimeError("Could not observe fixture child completion")
            return result == 258
        finally:
            kernel.CloseHandle(handle)
    result = subprocess.run(["ps", "-p", str(pid), "-o", "stat="], capture_output=True, text=True, timeout=5)
    return bool(result.stdout.strip()) and not result.stdout.strip().startswith("Z")


def verify_children(output, sentinel, nonce):
    records = [json.loads(value) for value in (output / "owned-children.jsonl").read_text().splitlines()]
    current = [record for record in records if record.get("run") == nonce]
    if len(current) != 1:
        raise RuntimeError("Child completion requires exactly this command invocation's receipt")
    pids = current[0]["pids"]
    if any(type(pid) is not int or pid <= 0 for pid in pids):
        raise RuntimeError("Invalid owned child identity receipt")
    if not pids or len(set(pids)) != len(pids):
        raise RuntimeError("Expected distinct actual child identities from this fixture")
    deadline = time.monotonic() + 5
    while any(pid_running(pid) for pid in pids):
        if time.monotonic() >= deadline:
            raise RuntimeError("An owned terminal child survived app shutdown")
        time.sleep(0.1)
    verify_sentinel(sentinel, "app child cleanup")


def start_sentinel():
    flags = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0
    # Stay alive for the parent's full exercise, regardless of OCR/host speed.
    # EOF also retires the process if the fixture itself exits unexpectedly.
    return subprocess.Popen([sys.executable, "-c", "import sys;sys.stdin.buffer.read()"],
        stdin=subprocess.PIPE, creationflags=flags, start_new_session=os.name != "nt")


def verify_sentinel(sentinel, stage):
    status = sentinel.poll()
    if status is not None:
        raise RuntimeError(f"The unrelated sentinel exited before {stage}; exit status {status}")


def stop_sentinel(sentinel, primary):
    try:
        try:
            if sentinel.poll() is None:
                sentinel.terminate()
            try:
                sentinel.wait(timeout=10)
            except subprocess.TimeoutExpired:
                sentinel.kill()
                sentinel.wait(timeout=10)
        finally:
            if sentinel.stdin is not None:
                sentinel.stdin.close()
    except BaseException as failure:
        if primary is None:
            raise
        primary.add_note(f"Owned sentinel cleanup also failed: {type(failure).__name__}")


def qualify(executable, output, session, version, backend):
    binary = github.installed_binary(executable, version)
    config = fixture(output, "dark")
    workspace = output / "workspace with spaces 資料"
    workspace.mkdir()
    write_config(config, lambda value: value["native"].update(activeSection="terminal"))
    github.mutate(backend, "terminalWorkspaces:saveWorkspace", dict(nodes=[dict(id="native-work", name="Native terminal",
        sortOrder=0, layout=dict(type="pane", id="native-pane", cwd=str(workspace)))], activeNodeId="native-work"))
    nonce = str(uuid.uuid4())
    prompt = github.mutate(backend, "terminalPrompts:create", dict(title="Qualification command", content=command_proof(output, nonce)))
    driver = settings.Driver(executable, output, session, backend, HERE.parent.parent)
    sentinel = start_sentinel()
    primary = None
    try:
        dark = driver.drive("interactive-dark", [
            ("content", "Prompt library"), ("sleep", 1), ("content", "Insert + copy"),
            ("wait_text", "Paste written. No Enter key was added."),
            ("capture", "prompt-before-enter-dark"), ("key", "Return"), ("wait_text", "NATIVEREADY"),
            ("capture", "unicode-color-dark"), ("content", "Hide prompts"), ("content", "Interrupt"),
            ("wait_text", "NATIVEINTERRUPTED"), ("capture", "interrupted-dark"), ("content", "Split right"),
            ("sleep", 2), ("content", "More space"), ("capture", "split-dark"), ("resize", 900, 650), ("capture", "compact-dark"),
        ], record=True)
        github.check(dark / "prompt-before-enter-dark.png", "Prompt library", absent=("NATIVEREADY",))
        github.check(dark / "unicode-color-dark.png", "NATIVEREADY", "NATIVECOLOR")
        github.check(dark / "interrupted-dark.png", "NATIVEINTERRUPTED")
        github.check(dark / "split-dark.png", "Shell 1", "Shell 2")
        github.check(dark / "compact-dark.png", "Split right", "Shell 1", "Shell 2")
        verify_proof(output, nonce, workspace)
        verify_children(output, sentinel, nonce)
        saved = backend.query("terminalWorkspaces:getWorkspace")
        layout = saved["nodes"][0]["layout"]
        if layout.get("type") != "split" or len(layout.get("children", [])) != 2 or any(child.get("cwd") != str(workspace) for child in layout["children"]):
            raise RuntimeError("Native split layout or Unicode directories were not persisted")
        if len(layout.get("sizes", [])) != 2 or abs(layout["sizes"][1] / sum(layout["sizes"]) - 0.6) > 0.01:
            raise RuntimeError("The native resize control did not persist the selected shell's share")
        nonce = str(uuid.uuid4())
        github.mutate(backend, "terminalPrompts:update", dict(id=prompt, content=command_proof(output, nonce)))
        management = driver.drive("workspace-management-dark", [
            ("content", "Prompt library"), ("sleep", 1), ("content", "Insert + copy"),
            ("wait_text", "Paste written. No Enter key was added."), ("key", "Return"),
            ("wait_text", "NATIVEREADY"), ("content", "Hide prompts"),
            ("content", "New Project"), ("sleep", 1), ("content", "Workspace details"),
            ("input", "Workspace name", "Scratch workspace"), ("between", "Rename", "Workspace name", "Selected shell name"),
            ("content", "Hide workspace details"), ("capture", "new-workspace-dark"),
            ("content", "Native terminal"), ("capture", "switched-split-dark"),
            ("content", "Scratch workspace"), ("content", "Workspace details"), ("content", "Close workspace"),
            ("content", "Close workspace and children"), ("sleep", 1),
        ])
        github.check(management / "new-workspace-dark.png", "Scratch workspace", "Shell 1")
        github.check(management / "switched-split-dark.png", "Native terminal", "Shell 1", "Shell 2", "NATIVEREADY")
        verify_proof(output, nonce, workspace)
        verify_children(output, sentinel, nonce)
        retained = backend.query("terminalWorkspaces:getWorkspace")
        if len(retained["nodes"]) != 1 or retained["nodes"][0]["id"] != "native-work" or retained.get("activeNodeId") != "native-work":
            raise RuntimeError("Workspace creation, switching, or confirmed closure changed the wrong layout")

        light_template = output / "light-template"
        light = json.loads(fixture(light_template, "light").read_text())
        missing = str(output / "missing shell executable 界")
        def invalid(value):
            value["ui"].update(light["ui"])
            value["native"]["terminalShells"] = {platform_key(): dict(program=missing, arguments=[])}
        write_config(config, invalid)
        errors = driver.drive("shell-errors-light", [
            ("resize", 900, 650), ("sleep", 1), ("capture", "invalid-shell-light"),
            ("content", "Close shell"), ("content", "Show launch details"),
            ("content", "Copy launch details"), ("wait_text", "Launch details copied."), ("capture", "launch-details-light"),
            ("content", "Hide launch details"), ("content", "Close shell"), ("capture", "closed-shell-light"),
        ])
        github.check(errors / "invalid-shell-light.png", "Shell unavailable", "Restart this shell", "Show launch details",
                     absent=("CreateProcessW", "ENOENT", "missing shell executable"))
        github.check(errors / "launch-details-light.png", "Shell unavailable", "Hide launch details", "missing shell executable", "Launch details copied.")
        github.check(errors / "closed-shell-light.png", "Shell closed", "Restart shell")
        write_config(config, lambda value: value["native"]["terminalShells"].pop(platform_key()))
        nonce = str(uuid.uuid4())
        github.mutate(backend, "terminalPrompts:update", dict(id=prompt, content=command_proof(output, nonce)))
        restored = driver.drive("restart-light", [
            ("content", "Workspace details"), ("input", "Workspace name", "Native restored"), ("between", "Rename", "Workspace name", "Selected shell name"),
            ("input", "Selected shell name", "Build shell"), ("content", "Rename shell"),
            ("input", "Working directory", str(workspace)), ("content", "Save directory"),
            ("content", "Hide workspace details"), ("content", "Restart shell"), ("sleep", 3),
            ("content", "Prompt library"), ("sleep", 1), ("content", "Insert + copy"),
            ("wait_text", "Paste written. No Enter key was added."), ("key", "Return"),
            ("wait_text", "NATIVEREADY"), ("capture", "restarted-unicode-light"),
        ])
        github.check(restored / "restarted-unicode-light.png", "Native restored", "Build shell", "NATIVEREADY", "NATIVECOLOR")
        verify_proof(output, nonce, workspace)
        verify_children(output, sentinel, nonce)
        saved = backend.query("terminalWorkspaces:getWorkspace")
        if saved["nodes"][0]["name"] != "Native restored" or saved["nodes"][0]["layout"].get("name") != "Build shell":
            raise RuntimeError("Workspace and shell names did not reach the shared layout")
        qualify_multiline_cancel(driver, backend, prompt, config)
        github.mutate(backend, "terminalPrompts:remove", dict(id=prompt))
        qualify_prompt_crud(driver, backend)
        qualify_vanished_folder(driver, backend, output)
        verify_sentinel(sentinel, "the full terminal exercise")
    except BaseException as failure:
        primary = failure
        raise
    finally:
        stop_sentinel(sentinel, primary)
    (output / "qualification.json").write_text(json.dumps(dict(result="passed", version=version, session=session,
        **binary, largeWindow=driver.large_size, desktopUi=True,
        dataSource="Real installed PTYs and an isolated anonymous Convex deployment",
        checks=["prompt insertion waits for Enter", "Unicode and ANSI output", "Unicode working directory",
            "split resize and persisted layout", "compact window", "invalid shell", "closed shell", "explicit restart",
            "workspace and shell rename", "prompt create/update/delete", "app child cleanup", "unrelated process preserved",
            "workspace create/switch/close", "multiline confirmation/cancel without input or metadata replay",
            "light/dark", "native Return key and interrupt", "vanished saved folder starts in home with a notice"]), indent=2), encoding="utf-8")


def qualify_vanished_folder(driver, backend, output):
    """A pane whose saved folder no longer exists starts in home, says so, and
    saves the folder it actually started in (Electron's parseValidCwd and
    TerminalPane's spawn write-back)."""
    vanished = str(output / "removed folder 消えた")
    github.mutate(backend, "terminalWorkspaces:saveWorkspace", dict(nodes=[dict(id="vanished-work", name="Vanished folder",
        sortOrder=0, layout=dict(type="pane", id="vanished-pane", cwd=vanished))], activeNodeId="vanished-work"))
    result = driver.drive("vanished-folder-light", [
        ("wait_text", "because the saved folder"), ("capture", "vanished-folder-light"),
    ])
    github.check(result / "vanished-folder-light.png", "Started in", "because the saved folder", "is unavailable")
    layout = backend.query("terminalWorkspaces:getWorkspace")["nodes"][0]["layout"]
    started = layout.get("cwd", "")
    if started == vanished or not Path(started).is_dir():
        raise RuntimeError(f"The pane did not save the folder its shell started in: {started!r}")


def qualify_multiline_cancel(driver, backend, prompt, config):
    program = str(Path(os.environ["SystemRoot"]) / "System32/cmd.exe") if os.name == "nt" else "/bin/sh"
    arguments = ["/D", "/Q", "/K"] if os.name == "nt" else ["-i"]
    def select_shell(value):
        value["native"].setdefault("terminalShells", {})[platform_key()] = dict(program=program, arguments=arguments)
    write_config(config, select_shell)
    github.mutate(backend, "terminalPrompts:update", dict(id=prompt, content="echo NATIVE_UNCONFIRMED_ONE\necho NATIVE_UNCONFIRMED_TWO"))
    before = backend.query("terminalPrompts:list")[0].get("lastUsedAt")
    result = driver.drive("multiline-cancel-light", [
        ("content", "Prompt library"), ("sleep", 1), ("content", "Insert + copy"),
        ("wait_text", "Paste 2 lines"),
        ("capture", "multiline-confirm-light"), ("key", "Escape"), ("sleep", 1),
        ("capture", "multiline-cancel-light"),
    ])
    github.check(result / "multiline-confirm-light.png", "Paste 2 lines", "Paste these lines", absent=("UNCONFIRMED",))
    github.check(result / "multiline-cancel-light.png", "Prompt was not sent", absent=("UNCONFIRMED",))
    if backend.query("terminalPrompts:list")[0].get("lastUsedAt") != before:
        raise RuntimeError("Cancelling an unsent prompt changed its last-used time")
    write_config(config, lambda value: value["native"]["terminalShells"].pop(platform_key()))


def qualify_prompt_crud(driver, backend):
    created = driver.drive("prompt-create-light", [
        ("content", "Prompt library"), ("sleep", 1), ("content", "New prompt"),
        ("input", "Prompt name", "Native saved prompt"), ("input", "Prompt text", "echo native_saved_prompt"),
        ("content", "Save prompt"), ("sleep", 1), ("capture", "prompt-created-light"),
    ])
    github.check(created / "prompt-created-light.png", "Native saved prompt", "Insert + copy")
    prompts = backend.query("terminalPrompts:list")
    if len(prompts) != 1 or prompts[0]["content"] != "echo native_saved_prompt":
        raise RuntimeError("The native prompt create did not reach the backend")
    driver.drive("prompt-update-light", [
        ("content", "Prompt library"), ("sleep", 1), ("content", "Edit prompt"),
        ("input", "Prompt text", "echo native_updated_prompt"), ("content", "Save prompt"), ("sleep", 1),
    ])
    prompts = backend.query("terminalPrompts:list")
    if len(prompts) != 1 or prompts[0]["content"] != "echo native_updated_prompt" or prompts[0].get("revision") != 2:
        raise RuntimeError("The captured native prompt edit did not update exactly one revision")
    driver.drive("prompt-delete-light", [
        ("content", "Prompt library"), ("sleep", 1), ("content", "Edit prompt"), ("content", "Delete prompt"),
        ("content", "Delete saved prompt"), ("sleep", 1),
    ])
    if backend.query("terminalPrompts:list") != []:
        raise RuntimeError("The confirmed native prompt delete did not reach the backend")


def main():
    # Check the host before argparse, filesystem access, deployment, or any input.
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("BUDDY_SETTINGS_FIXTURE") != "1":
        raise RuntimeError("Terminal desktop qualification requires a disposable GitHub Actions runner")
    parser = argparse.ArgumentParser()
    parser.add_argument("--executable", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--session", choices=("windows", "macos", "x11"), required=True)
    parser.add_argument("--version", required=True)
    args = parser.parse_args()
    output = owned_output(args.output)
    executable = args.executable.resolve(strict=True)
    binary = github.installed_binary(executable, args.version)
    head = settings.run("git", "rev-parse", "HEAD", cwd=HERE.parent.parent)
    settings.run(sys.executable, HERE / "terminal-transport.py", "--expected-source", head,
        "--host", executable, "--host-sha256", binary["binarySha256"], cwd=HERE.parent.parent, timeout=180)
    with settings.SettingsBackend(HERE.parent.parent) as backend:
        qualify(executable, output, args.session, args.version, backend)


if __name__ == "__main__":
    main()

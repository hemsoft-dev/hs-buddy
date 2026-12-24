#!/usr/bin/env bash
# Actual package installation and desktop qualification on disposable CI hosts.
set -euo pipefail
if [[ "${GITHUB_ACTIONS:-}" != true || -z "${RUNNER_TEMP:-}" ]]; then
  echo 'Installer qualification requires an ephemeral GitHub Actions runner' >&2
  exit 1
fi
package_directory="$1"
output="$2"
script_directory="$(cd "$(dirname "$0")" && pwd)"
version="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$package_directory/build.json")"
source_sha="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["sourceSha"])' "$package_directory/build.json")"
binary_sha="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["binarySha256"])' "$package_directory/build.json")"
scenes_filter="${BUDDY_NATIVE_SCENES:-}"
python3 - "$package_directory" <<'PY'
import hashlib, json, pathlib, sys
root = pathlib.Path(sys.argv[1])
manifest = json.loads((root / 'build.json').read_text())
assert not manifest['sourceDirty'] and manifest['profile'] == 'release', 'Expected committed release package'
artifact = root / manifest['package']['file']
assert artifact.parent == root, 'Invalid package filename'
assert hashlib.sha256(artifact.read_bytes()).hexdigest() == manifest['package']['sha256'], 'Package checksum mismatch'
PY
if [[ "$(uname -s)" == Linux && "${BUDDY_NATIVE_RUNTIME_CONTAINER:-}" != 1 ]]; then
  linux_plan="$(python3 "$script_directory/scene-runner.py" --manifest "$script_directory/scenes.json" --plan-linux --scenes "$scenes_filter")"
  run_container_desktop="$(python3 -c 'import json,sys; print("1" if json.loads(sys.argv[1])["runContainerDesktop"] else "0")' "$linux_plan")"
  host_scenes="$(python3 -c 'import json,sys; print(",".join(json.loads(sys.argv[1])["hostScenes"]))' "$linux_plan")"
  source_directory="$(cd "$script_directory/../.." && pwd)"
  mkdir -p "$output"
  container_rc=0
  extra_expected=''
  if [[ "$run_container_desktop" == 1 ]]; then
    extra_expected='desktop-x11,desktop-wayland'
    # Build libraries must not hide missing runtime dependencies. Only this
    # evidence directory is writable from the fresh Ubuntu runtime container.
    docker pull ubuntu:24.04
    docker image inspect ubuntu:24.04 --format '{{json .RepoDigests}}' >"$output/runtime-image.json"
    docker run --rm \
      --mount "type=bind,source=$source_directory,target=/source,readonly" \
      --mount "type=bind,source=$package_directory,target=/package,readonly" \
      --mount "type=bind,source=$output,target=/evidence" \
      --env GITHUB_ACTIONS=true \
      --env "BUDDY_EVIDENCE_OWNER=$(stat -c '%u:%g' "$output")" \
      ubuntu:24.04 bash /source/scripts/native-smoke/linux-runtime.sh || container_rc=$?
  fi
  host_rc=0
  if [[ -n "$host_scenes" ]]; then
    # The clean runtime container above proves dependency closure independently.
    # This additional installed host copy exercises the same binary with the
    # anonymous backend and the existing Electron file-store implementation.
    source "$script_directory/linux-desktop-tools.sh"
    buddy_apt sudo update
    buddy_apt sudo install -y --no-install-recommends "$package_directory/"*.deb
    buddy_install_linux_desktop_tools sudo
    # Ensure Secret Service tools are present even on package_run_id reuse runs
    # that skip Linux build-dependency installation.
    buddy_apt sudo install -y --no-install-recommends gnome-keyring libglib2.0-bin
    installed_bin="$(command -v buddy-native)"
    installed_sha="$(sha256sum "$installed_bin" | awk '{print $1}')"
    test "$installed_sha" = "$binary_sha"
    if [[ -f "$source_directory/rust/target/release/buddy" ]]; then
      cmp "$installed_bin" "$source_directory/rust/target/release/buddy"
    fi
    # Configure Electron's supplied sandbox rather than disabling it for the
    # real config companion. Only this disposable checkout's binary is changed.
    electron_executable="$(bun -e "console.log(require('electron'))" | tail -n 1)"
    sandbox="$(realpath "$(dirname "$electron_executable")/chrome-sandbox")"
    case "$sandbox" in
      "$source_directory"/node_modules/*/chrome-sandbox) ;;
      *) echo 'Sandbox helper escaped the owned checkout' >&2; exit 1 ;;
    esac
    sudo chown root:root "$sandbox"
    sudo chmod 4755 "$sandbox"
    test "$(stat -c '%u:%a' "$sandbox")" = 0:4755
    xvfb-run -a -s '-screen 0 1600x1000x24' bash -c '
      set -euo pipefail
      openbox >"$RUNNER_TEMP/buddy-settings-openbox.log" 2>&1 &
      wm=$!
      trap "kill $wm" EXIT
      python3 "$1/scene-runner.py" \
        --manifest "$1/scenes.json" \
        --platform linux \
        --arch "$(uname -m)" \
        --executable "$(command -v buddy-native)" \
        --output "$2" \
        --version "$3" \
        --source-sha "$4" \
        --scenes "$5" \
        --extra-expected "$6"
    ' bash "$script_directory" "$output" "$version" "$source_sha" "$host_scenes" "$extra_expected" || host_rc=$?
  elif [[ "$run_container_desktop" == 1 ]]; then
    python3 "$script_directory/scene-runner.py" \
      --summarize \
      --platform linux \
      --arch "$(uname -m)" \
      --output "$output" \
      --expected "$extra_expected" || host_rc=$?
  fi
  if [[ "$container_rc" != 0 ]]; then exit "$container_rc"; fi
  exit "$host_rc"
fi

if [[ "$(uname -s)" == Darwin ]]; then
  python3 "$script_directory/scene-runner.py" --manifest "$script_directory/scenes.json" --platform macos --validate-scenes --scenes "$scenes_filter" >/dev/null
  mount_point="$(mktemp -d "$RUNNER_TEMP/buddy-dmg-XXXXXX")"
  applications="$(mktemp -d "$RUNNER_TEMP/buddy-apps-XXXXXX")"
  mounted=false
  display_pid=''
  cleanup() {
    local failed=0
    if $mounted; then hdiutil detach "$mount_point" || failed=$?; fi
    if [[ -n "$display_pid" ]]; then kill "$display_pid" 2>/dev/null || true; wait "$display_pid" || true; fi
    return "$failed"
  }
  trap cleanup EXIT
  hdiutil attach "$package_directory/"*.dmg -nobrowse -readonly -mountpoint "$mount_point"
  mounted=true
  ditto "$mount_point/Buddy Native.app" "$applications/Buddy Native.app"
  hdiutil detach "$mount_point"
  mounted=false
  app="$applications/Buddy Native.app"
  test "$(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "$app/Contents/Info.plist")" = com.hemsoft.buddy.native
  test "$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' "$app/Contents/Info.plist")" = "$version"
  test "$(/usr/libexec/PlistBuddy -c 'Print LSMinimumSystemVersion' "$app/Contents/Info.plist")" = 15.0
  icon="$(/usr/libexec/PlistBuddy -c 'Print CFBundleIconFile' "$app/Contents/Info.plist")"
  test -s "$app/Contents/Resources/$icon" || test -s "$app/Contents/Resources/$icon.icns"
  cmp "$script_directory/../../LICENSE" "$app/Contents/Resources/LICENSE"
  /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$app"
  codesign --verify --deep --strict "$app"
  mkdir -p "$output"
  export BUDDY_SETTINGS_DISPLAY_RECEIPT="$output/macos-display-fixture.json"
  placement_args=()
  if [[ "$(uname -m)" == arm64 && "${BUDDY_REUSED_PACKAGE:-}" != 1 ]]; then
    BUDDY_SETTINGS_FIXTURE=1 BUDDY_SETTINGS_COMPARISON=initial-x-v1 "$RUNNER_TEMP/buddy-window-info" --settings-display "$BUDDY_SETTINGS_DISPLAY_RECEIPT" &
  else
    if [[ "${BUDDY_REUSED_PACKAGE:-}" == 1 ]]; then
      placement_args=(--skip-placement-comparison)
    fi
    BUDDY_SETTINGS_FIXTURE=1 "$RUNNER_TEMP/buddy-window-info" --settings-display "$BUDDY_SETTINGS_DISPLAY_RECEIPT" &
  fi
  display_pid=$!
  for attempt in {1..100}; do
    if [[ -s "$BUDDY_SETTINGS_DISPLAY_RECEIPT" ]]; then break; fi
    kill -0 "$display_pid"
    sleep 0.1
  done
  test -s "$BUDDY_SETTINGS_DISPLAY_RECEIPT"
  # Baseline #901 / #1026: Tempo 2100s, Copilot 1800s, other scenes 1200s
  # (Intel x2 via scenes.json). scene-runner.py executes every requested scene
  # and reports all failures in one summary table instead of stopping at the first.
  python3 "$script_directory/scene-runner.py" \
    --manifest "$script_directory/scenes.json" \
    --platform macos \
    --arch "$(uname -m)" \
    --executable "$app/Contents/MacOS/buddy-native" \
    --output "$output" \
    --version "$version" \
    --source-sha "$source_sha" \
    --package-directory "$package_directory" \
    ${placement_args[@]+"${placement_args[@]}"} \
    --scenes "$scenes_filter"
else
  # linux-runtime.sh installed this package before installing test tools.
  [[ "${BUDDY_NATIVE_RUNTIME_CONTAINER:-}" == 1 ]]
  test "$(dpkg-query -W -f='${Version}' buddy-native)" = "$version"
  test -s /usr/share/applications/buddy-native.desktop
  desktop-file-validate /usr/share/applications/buddy-native.desktop
  grep -q '^StartupWMClass=buddy-native$' /usr/share/applications/buddy-native.desktop
  test -s /usr/share/icons/hicolor/512x512/apps/buddy-native.png
  executable="$(command -v buddy-native)"
  desktop_timeout="$(python3 -c 'import json,sys; m=json.load(open(sys.argv[1])); print(next(s["timeoutSeconds"] for s in m["scenes"] if s["name"]=="desktop"))' "$script_directory/scenes.json")"
  # Independent X11 and Wayland desktops bounded by scene-runner.py.
  # DISPLAY is removed from Wayland's app. Continue from X11 to Wayland on failure.
  x11_rc=0
  xvfb-run -a -s '-screen 0 1600x1000x24' bash -c '
    set -euo pipefail
    openbox >"$RUNNER_TEMP/buddy-openbox.log" 2>&1 &
    wm=$!
    trap "kill $wm" EXIT
    python3 "$1/scene-runner.py" --name desktop-x11 --timeout "$5" --receipts "$3/scene-timings.jsonl" -- \
      python3 "$1/desktop.py" --executable "$2" --output "$3/x11" --version "$4" --session x11
  ' bash "$script_directory" "$executable" "$output" "$version" "$desktop_timeout" || x11_rc=$?
  export XDG_RUNTIME_DIR
  XDG_RUNTIME_DIR="$(mktemp -d "$RUNNER_TEMP/buddy-wayland-XXXXXX")"
  chmod 700 "$XDG_RUNTIME_DIR"
  export WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman
  cat >"$XDG_RUNTIME_DIR/sway.conf" <<'CONF'
output HEADLESS-1 mode 1600x1000
default_border none
for_window [app_id="buddy-native"] floating enable
CONF
  sway -c "$XDG_RUNTIME_DIR/sway.conf" >"$XDG_RUNTIME_DIR/sway.log" 2>&1 &
  compositor=$!
  trap 'kill "$compositor"' EXIT
  for attempt in {1..100}; do
    if compgen -G "$XDG_RUNTIME_DIR/sway-ipc.*.sock" >/dev/null && compgen -G "$XDG_RUNTIME_DIR/wayland-*" >/dev/null; then break; fi
    sleep 0.1
  done
  SWAYSOCK="$(find "$XDG_RUNTIME_DIR" -maxdepth 1 -name 'sway-ipc.*.sock' -type s -print -quit)"
  WAYLAND_DISPLAY="$(find "$XDG_RUNTIME_DIR" -maxdepth 1 -name 'wayland-*' -type s -printf '%f\n' -quit)"
  export SWAYSOCK WAYLAND_DISPLAY
  test -n "$SWAYSOCK" && test -n "$WAYLAND_DISPLAY"
  wayland_rc=0
  python3 "$script_directory/scene-runner.py" --name desktop-wayland --timeout "$desktop_timeout" --receipts "$output/scene-timings.jsonl" -- \
    python3 "$script_directory/desktop.py" --executable "$executable" --output "$output/wayland" --version "$version" --session wayland || wayland_rc=$?
  if [[ "$x11_rc" != 0 ]]; then exit "$x11_rc"; fi
  exit "$wayland_rc"
fi

# Native GPUI desktop packages

Buddy's Rust/GPUI desktop app provides the dashboard,
application shell, [account and application settings](NATIVE-SETTINGS.md),
[GitHub workflows](NATIVE-GITHUB.md),
[terminal workspaces and prompts](NATIVE-TERMINAL.md),
[Copilot workspace](NATIVE-COPILOT.md),
[Todoist task planner](NATIVE-TODOIST.md),
[Tempo timesheets and worklogs](NATIVE-TEMPO.md),
[automation jobs, schedules and run history](NATIVE-AUTOMATION.md),
[Ralph loops](NATIVE-RALPH.md), [the Crew](NATIVE-CREW.md), and
[bookmarks](NATIVE-BOOKMARKS.md) with an [embedded browser](NATIVE-BROWSER.md).

On **Windows**, the native GPUI build is a drop-in replacement for Electron
Buddy (`productName: "Buddy"`, AppUserModelID `com.hemsoft.buddy`, shared NSIS
GUID `8d4d6fe5-2f57-5f1d-9122-867c38dc84ea`, installed to
`%LOCALAPPDATA%\Programs\Buddy\Buddy.exe`). On **macOS** and **Ubuntu**, it
still ships as a separate side-by-side `"Buddy Native"` (`com.hemsoft.buddy.native`)
until those platforms cut over. Both apps retain the existing `%APPDATA%\Buddy\config.json`,
window placement, and zoom formats using the shared file lock. Use
`BUDDY_CONFIG_PATH` for an independent test profile.

## Targets and prerequisites

| System            | CPU                 | Package                 | Runtime                                                                                                                 |
| ----------------- | ------------------- | ----------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| Windows 11        | x64                 | Per-user NSIS installer | Windows graphics drivers with Direct3D 11 support. The MSVC runtime is linked statically.                               |
| macOS 15 or newer | Intel x64           | Application in a DMG    | Metal-capable Mac                                                                                                       |
| macOS 15 or newer | Apple silicon arm64 | Application in a DMG    | Metal-capable Mac                                                                                                       |
| Ubuntu 24.04      | x64                 | DEB                     | X11 or Wayland session, Vulkan-capable GPU/driver or Mesa software Vulkan. APT installs the declared runtime libraries. |

These are the declared package targets. Consult the exact commit's native
qualification workflow results for automated evidence across all four targets.
Windows hosted CI runs on Server 2025 as the declared automated qualification
environment for Windows x64; physical multi-monitor hardware remains outside CI
scope. Other CPU architectures and older OS versions are outside this matrix.

The installed app does not require Node, Bun, Rust, Electron, or a source
checkout. GitHub features require an installed and authenticated GitHub CLI.
Backend features require an existing reachable Convex deployment. Packaging
does not create a deployment, authenticate accounts, or copy credentials.

## Install and run outside the checkout

Packages and `build.json` checksums are in the corresponding Rust workflow's
`buddy-native-<runner>` artifact. Select the matching architecture. An artifact
is a build output; it is qualified only when that runner's install and desktop
steps both pass.

On Windows, download `Buddy-<version>-Setup.exe` (and verify against
`Buddy-<version>-Setup.exe.sha256`) from GitHub Releases or the corresponding
Rust workflow's `buddy-native-windows-2025` artifact, run the installer, and
launch **Buddy** from the Start menu or pinned taskbar icon. The default
per-user location is `%LOCALAPPDATA%\Programs\Buddy`, matching Electron so
install files never mix with `%LOCALAPPDATA%\Buddy` caches. Upgrading over an
existing Electron Buddy installation cleanly removes the old Electron runtime
while preserving `%APPDATA%\Buddy\config.json`, window geometry, zoom, and
Convex-synced data. For an explicit backend, open PowerShell from any directory:

```powershell
$env:BUDDY_CONVEX_URL = 'https://YOUR-DEPLOYMENT.convex.cloud'
& "$env:LOCALAPPDATA/Programs/Buddy/Buddy.exe"
```

### Rolling back to Electron on Windows

If you need to revert to Electron Buddy on Windows:

1. Download `Buddy-<version>-Electron-Setup.exe` (and verify against
   `Buddy-<version>-Electron-Setup.exe.sha256`) from GitHub Releases or the
   `buddy-native-windows-2025` workflow artifact (or build it locally with
   `bun run build` on the corresponding tag).
2. Run the Electron installer. Because native GPUI shares Electron's exact
   Windows uninstall GUID (`8d4d6fe5-2f57-5f1d-9122-867c38dc84ea`), the Electron
   installer automatically runs native's `uninstall.exe` silently, restores
   Electron's `Buddy.exe` and Start menu shortcut, and leaves `%APPDATA%\Buddy\config.json`
   and Convex-synced data untouched.
3. For local source checkouts, run `./scripts/runApp.ps1 -Electron` (or
   `bun dev`) instead of the default `./scripts/runApp.ps1`.

Electron-only local stores (browser storage, Electron data cache, Crew files,
and Electron-held Todoist/Tempo credentials) are not migrated into native
automatically; use `Buddy.exe --import-electron-todoist` or
`Buddy.exe --import-electron-tempo` if you want to import those credentials.

On macOS, open the matching DMG and copy `Buddy Native.app` to Applications.
The unchanged repository licence notice is included in the application's
`Contents/Resources/LICENSE` file.
For an explicit backend, run this from any directory:

```bash
BUDDY_CONVEX_URL=https://YOUR-DEPLOYMENT.convex.cloud \
  '/Applications/Buddy Native.app/Contents/MacOS/buddy-native'
```

On Ubuntu, install the downloaded DEB with APT so its runtime dependencies are
installed too, then use the Buddy Native desktop entry or the command:

```bash
sudo apt install ./buddy-native_*.deb
BUDDY_CONVEX_URL=https://YOUR-DEPLOYMENT.convex.cloud buddy-native
```

`BUDDY_CONVEX_URL` takes precedence over `VITE_CONVEX_URL`. Installed binaries
outside a source checkout default to the hosted production Convex deployment;
development builds inside a checkout fall back to `http://127.0.0.1:3210`.
Backend connection failures do not prevent the shell from opening.

Use `Buddy.exe --help` / `Buddy.exe --version` on Windows (or `buddy-native --help`
/ `buddy-native --version` on macOS/Linux) without opening a window.
For isolated settings, set `BUDDY_CONFIG_PATH` to an absolute path to a
`config.json`. Window placement and zoom files use the same directory.

## Signing status

Windows installers are unsigned. macOS applications use an ad-hoc signature
for bundle integrity; they have no Developer ID signature and are not
notarized. macOS Gatekeeper and Windows SmartScreen can therefore warn or
block downloaded builds. Use an OS-provided per-application approval only
after verifying the source and checksum. Do not disable system protection.
Developer ID, notarization, and Windows signing credentials are a release
limitation until configured separately. No trusted-publisher status is claimed.

## Build a package

Build on the target OS and CPU with the stable Rust toolchain, Node 22.12 or
newer, and `cargo-packager` pinned to the version in
[`rust/desktop-package.json`](../rust/desktop-package.json). Windows release
packaging requires the MSVC toolchain and Visual Studio C++ Build Tools, rather
than the GNU Rust target. macOS needs Xcode Command Line Tools. Linux needs the
build dependencies listed in [the native qualification workflow](../.github/workflows/native-os-qualify.yml),
including Clang, mold, Vulkan, font, X11, Wayland, ALSA, and D-Bus development
libraries.

From a clean, committed checkout:

```bash
cargo install cargo-packager --version '=0.11.8' --locked
node scripts/package-native.mjs
```

Outputs use a fresh directory under
`release/native/<rust-target>/<version>/build-*`. The package driver checks
the binary architecture, embedded version, pinned packager version, Windows
runtime DLL imports, and unchanged source bytes throughout the build.
`build.json` records the source commit, binary and package SHA-256 checksums,
target, and profile. `--dev` permits a dirty checkout and builds a debug
package for local development. It cannot qualify as a committed release.

## Desktop qualification

The Mac window-capture helper is a SwiftPM executable defined in
[`Package.swift`](../Package.swift). From the repository root on macOS, build it
with `swift build --configuration release --product buddy-window-info`.
Qualification copies that executable to the runner's temporary directory.

Pull request Rust formatting, warnings-denied Clippy, workspace tests,
`cargo-deny`, and native-smoke unit guards run through the reusable
`rust-check.yml` workflow gated by `ci-complete` (see
[`docs/CI-FEEDBACK.md`](./CI-FEEDBACK.md)). On path-matched pushes to `main`,
Windows (`native-windows.yml`), Linux (`native-linux.yml`), and Apple Silicon
macOS (`native-macos-arm.yml`) qualify independently through the shared
`.github/workflows/native-os-qualify.yml` pipeline: debug validation and release
packaging run in parallel, installed UI scenes fan out across 4 to 5 balanced
shards defined in `scripts/native-smoke/scenes.json`, upgrade/rollback lifecycle
runs in parallel across Windows, Linux, and macOS (Windows verifies Electron
upgrade/rollback, native-to-native upgrade, and hidden-desktop GUI persistence
for `config.json`, `window-state.json`, and `zoom-level.json`; Linux and macOS
also verify isolated Convex-synced accounts, bookmarks, jobs, and schedules
across native-to-native upgrades), and a fail-closed `qualified` aggregator
merges all shard receipts before publishing the canonical `buddy-native-<os>`
bundle. `release-windows-gpui.yml` triggers directly from `Native Windows`
without waiting on Linux, macOS, or performance benchmarks. Diagnostic scene
repairs can dispatch any OS workflow with `-f scenes=<csv>` and optional
`-f package_run_id=<run-id>` (reusing the verified package and bundled
`terminal-smoke` probe without recompiling Rust, while skipping ARM Mac
placement comparison on package reuse). Diagnostic runs upload
`buddy-diagnostic-*` artifacts only and are never release-qualifying. Intel
macOS sharded qualification and independent four-OS paired performance run
nightly and on manual dispatch in `.github/workflows/native-nightly.yml`. All hosted scenes are declared in
`scripts/native-smoke/scenes.json` and executed through
`scripts/native-smoke/scene-runner.py` (including Linux clean-container
`desktop-x11` and `desktop-wayland` sessions), which bounds per-scene timeouts
across Windows, Linux, and macOS, continues after assertion failures to surface
every failing scene in one summary table, and fails closed if any expected scene
fails or lacks a receipt. It builds and
installs an NSIS package, Intel
and ARM DMGs, and a DEB. Linux installs the DEB into a fresh Ubuntu 24.04
container and checks ELF runtime libraries before installing any test tools.
Build dependencies cannot satisfy that check. It then runs independent
Xvfb/Openbox and headless Sway sessions without privileged device mounts or
host display sockets. The Wayland child has no `DISPLAY`, so XWayland cannot
pass for it. The artifact records the runtime image digest and package list.
Wayland placement belongs to the compositor; its restart check requires saved
size. Windows, macOS, and X11 also check the restored position.
Startup waits briefly for asynchronous display discovery. Wayland has no
designated primary output, so recovery uses an available output. Saved Wayland
size excludes client shadow padding; restore adds the measured decoration inset
after the first render. Qualification also checks the compositor's actual
900 x 650 rectangle after restart and disconnected-display recovery.

The desktop driver launches the installed executable from a directory outside
the checkout with isolated settings and empty GitHub authentication. Weather,
finance, and backend activity cards are disabled; Command Center remains visible
with no accounts configured. OCR requires its heading and Configure Accounts
control as well as the header and exact release version. It checks both themes,
actual window dimensions after resize, keyboard zoom and quit,
saved placement after restart, disconnected-display recovery, and preservation
of an unknown settings field. Tab then Enter must open the File menu before a
mouse click. Windows also sends a simulated 96-to-120-to-96 `WM_DPICHANGED`
sequence to the owned window and checks its rendered dashboard at 125% scale.
The DPI sequence starts at 816 x 608 outer pixels, the app's 800 x 600 client
minimum plus the Windows frame at 96 DPI. It scales to 1020 x 760, then returns
to 816 x 608. This also fits the default tracking limits on a 1024 x 768 runner
desktop. The driver records those limits
rather than assuming an unlimited display, then restores the ordinary
900 x 650 fixture before the restart checks.
Each event must apply its requested physical bounds, including the return to
96 DPI. The driver records measured bounds and rejects ignored or clamped events.
The log retains the actual monitor DPI separately. macOS captures record both
the OS window bounds and PNG pixel dimensions to identify backing scale.
Mixed-display coordinate conversions retain their existing Rust tests.
Physical multi-monitor hardware coverage remains distinct from these CI
scenarios. Wayland captures the owned window's compositor rectangle directly.
OCR tries at most three page layouts on each untouched PNG. If all fail, it
tries sparse text once on a 3× nearest-neighbor analysis copy. The original
capture stays unchanged, and the receipt records the chosen layout and scale.
One result must contain every required marker and exact version; partial results
are never combined, and digits or punctuation are never substituted. A title bar
or empty window fails. Windows also rejects missing class
icons and compares their pixels against the bundled Buddy icon.
Unobstructed dashboard captures require the card heading and account control.
The menu overlay has its own File, Exit, and exact-version assertion, so OCR
errors in partly covered dashboard content cannot substitute for menu proof.
Wayland keeps one virtual keyboard attached until its menu capture completes.
It also retains an inert, owned keyboard for each entire app run, because a
headless seat has no physical keyboard to retain focus between input clients.
The helper is reaped on both success and failure.
Screenshots, action logs, recordings frames, and process results are retained
with the workflow artifact. They support the PR's separately uploaded GitHub
attachment evidence.

Windows uses a never-shown desktop and targets only its owned process. Unix
input automation and installer wrappers refuse to run outside GitHub Actions.
They are intended for disposable runners. They do not automate a developer's
desktop or read the developer's real application configuration.

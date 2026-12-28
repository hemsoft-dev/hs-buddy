import { execFileSync } from 'node:child_process'
import { readdirSync, readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

const workflow = readFileSync('.github/workflows/ci.yml', 'utf8').replaceAll('\r\n', '\n')
const builderConfig = readFileSync('electron-builder.json5', 'utf8')
const packageJson = readFileSync('package.json', 'utf8')
const smokeRunner = readFileSync('scripts/package-smoke.ts', 'utf8')
const mainProcess = readFileSync('electron/main.ts', 'utf8')
const runtimeQualification = readFileSync('electron/packageQualification.ts', 'utf8')
const windowsInstaller = readFileSync('scripts/install-windows-package.ps1', 'utf8')
const afterPack = readFileSync('scripts/after-pack.mjs', 'utf8')

function parseNeeds(job: string | undefined): string[] {
  if (!job) throw new Error('Missing ci-complete job')
  const declaration = job.match(/^ {4}needs:\s*(?:\[([^\]]+)\]|((?:\n {6}- [^\n]+)+))/m)
  if (!declaration) throw new Error('ci-complete needs must be an inline or multiline array')
  if (declaration[1]) return declaration[1].split(',').map(value => value.trim())
  return [...(declaration[2] ?? '').matchAll(/^\s*-\s*(\S+)/gm)].map(match => match[1])
}

const qualifiedTargets = [
  {
    name: 'Windows x64',
    runner: 'windows-2025',
    builderPlatform: 'win',
    target: 'nsis',
    platform: 'win32',
    arch: 'x64',
  },
  {
    name: 'Linux x64',
    runner: 'ubuntu-24.04',
    builderPlatform: 'linux',
    target: 'deb',
    platform: 'linux',
    arch: 'x64',
  },
  {
    name: 'macOS Intel',
    runner: 'macos-15-intel',
    builderPlatform: 'mac',
    target: 'dmg',
    platform: 'darwin',
    arch: 'x64',
  },
  {
    name: 'macOS Apple silicon',
    runner: 'macos-15',
    builderPlatform: 'mac',
    target: 'dmg',
    platform: 'darwin',
    arch: 'arm64',
  },
] as const

it('qualifies completion audio tests at the advertised Node floor', () => {
  const testJob = workflow.split('  test:')[1]?.split(/\n {2}[\w-]+:/, 1)[0]
  expect(testJob).toMatch(
    /node-version: 22\.12\.0[\s\S]*run: bun run test:completion-audio[\s\S]*node-version: 24\.12\.0/
  )
  expect(JSON.parse(packageJson).scripts['test:completion-audio']).toBe(
    'node --experimental-strip-types --test .pi/tests/done-sound.test.mjs'
  )
})

it('bounds the optional package-smoke dependency cache restore', () => {
  const packageJob = workflow.split('  package-smoke:')[1]?.split(/\n {2}[\w-]+:/, 1)[0]

  expect(packageJob).toMatch(
    /- name: Cache Bun dependencies\n\s+id: bun-cache\n\s+timeout-minutes: 5\n\s+continue-on-error: true\n\s+uses: actions\/cache\/restore@/
  )
})

it('preserves in-progress main CI runs and shares Bun caches per OS without PR cache writes', () => {
  expect(workflow).toContain("  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n")
  expect(workflow).not.toContain('${{ github.job }}-bun-native-')
  expect(workflow).not.toMatch(/uses: actions\/cache@/)
  const native = readFileSync('.github/workflows/native-os-qualify.yml', 'utf8').replaceAll(
    '\r\n',
    '\n'
  )
  expect(native).toContain(
    "save-if: ${{ github.event_name == 'push' && github.ref == 'refs/heads/main' }}"
  )
})

it('keeps Spotlight off the native DMG while it is detached', () => {
  // Native macOS packaging failed twice (main 201a, #839 c14ca7c7) when
  // create-dmg could not detach its volume: "hdiutil: couldn't eject - Resource busy".
  const native = readFileSync('.github/workflows/native-os-qualify.yml', 'utf8').replaceAll(
    '\r\n',
    '\n'
  )
  const indexing = native.indexOf('sudo mdutil -a -i off')
  const packaging = native.indexOf('- name: Build native release package')
  expect(indexing).toBeGreaterThan(-1)
  expect(indexing).toBeLessThan(packaging)
  const step = native.slice(native.lastIndexOf('- name:', indexing), indexing)
  expect(step).toContain("if: runner.os == 'macOS'")
})

it('runs every installed scene via scenes.json across sharded native workflows', () => {
  // #913: a Local Network prompt from a unit-test HTTP server covered the app
  // and swallowed clicks. With the cause fixed, no Mac scene sits behind an
  // opt-in input, and every full run qualifies all scenes in scenes.json.
  const qualify = readFileSync('.github/workflows/native-os-qualify.yml', 'utf8').replaceAll(
    '\r\n',
    '\n'
  )
  const unix = readFileSync('scripts/native-smoke/install-unix.sh', 'utf8').replaceAll('\r\n', '\n')
  const windows = readFileSync('scripts/native-smoke/install-windows.ps1', 'utf8')
  const manifest = JSON.parse(readFileSync('scripts/native-smoke/scenes.json', 'utf8')) as {
    scenes: Array<{ name: string; platforms: string[] }>
  }
  expect(qualify).not.toContain('mac_interactive_qualification')
  expect(qualify).not.toContain('BUDDY_MAC_INTERACTIVE_QUALIFICATION')
  expect(unix).not.toContain('BUDDY_MAC_INTERACTIVE_QUALIFICATION')
  const macScenes = manifest.scenes.filter(s => s.platforms.includes('macos')).map(s => s.name)
  expect(macScenes).toEqual([
    'desktop',
    'macos-menus',
    'settings',
    'github',
    'terminal',
    'copilot',
    'todoist',
    'tempo',
    'automation',
    'ralph',
    'crew',
    'bookmarks',
    'browser',
    'tab-menu',
  ])
  const linuxScenes = manifest.scenes.filter(s => s.platforms.includes('linux')).map(s => s.name)
  const windowsScenes = manifest.scenes
    .filter(s => s.platforms.includes('windows'))
    .map(s => s.name)
  for (const required of ['settings', 'github', 'tab-menu']) {
    expect(linuxScenes).toContain(required)
    expect(windowsScenes).toContain(required)
  }
  const darwin = unix.indexOf('if [[ "$(uname -s)" == Darwin ]]; then')
  expect(unix.slice(0, darwin)).toContain('scene-runner.py')
  expect(unix.slice(darwin)).toContain('scene-runner.py')
  expect(windows).toContain("'scene-runner.py'")
})

it('moves Intel macOS and paired performance to native-nightly without monolithic rust.yml', () => {
  expect(readdirSync('.github/workflows')).not.toContain('rust.yml')
  const nightly = readFileSync('.github/workflows/native-nightly.yml', 'utf8').replaceAll(
    '\r\n',
    '\n'
  )
  const perfOs = readFileSync('.github/workflows/native-performance-os.yml', 'utf8').replaceAll(
    '\r\n',
    '\n'
  )
  expect(nightly).toContain('  schedule:\n')
  expect(nightly).toContain('  cancel-in-progress: false\n')
  expect(nightly).toContain('runner_os: macos-15-intel')
  for (const [job, os] of [
    ['performance-linux', 'ubuntu-24.04'],
    ['performance-windows', 'windows-2025'],
    ['performance-macos-arm', 'macos-15'],
    ['performance-macos-intel', 'macos-15-intel'],
  ]) {
    const block = nightly.split(`\n  ${job}:\n`)[1]?.split(/\n {2}[\w-]+:\n/, 1)[0] ?? ''
    expect(block, job).toContain('uses: ./.github/workflows/native-performance-os.yml')
    expect(block, job).toContain(`runner_os: ${os}`)
    expect(block, job).toContain(`inputs.target_os == '${os}'`)
    expect(block, job).toContain(
      `inputs.run_performance != false && inputs.scenes == '' && inputs.package_run_id == ''`
    )
  }
  expect(perfOs).toContain('shared-key: rust-release-${{ inputs.runner_os }}')
  const performance = perfOs.split('\n  matching-fixture-performance:\n')[1] ?? ''
  expect(performance).toContain('needs: build-performance-binary')
})

it('parses every handwritten workflow as valid YAML with no unquoted ! conditions', () => {
  const files = readdirSync('.github/workflows')
    .filter(f => f.endsWith('.yml') && !f.endsWith('.lock.yml'))
    .map(f => `.github/workflows/${f}`)
  for (const path of files) {
    const text = readFileSync(path, 'utf8').replaceAll('\r\n', '\n')
    expect(text, `${path} contains unquoted YAML ! tag in if:`).not.toMatch(/^\s+if:\s*!/m)
  }
  const check = `for (const p of process.argv.slice(1)) { const d = Bun.YAML.parse(await Bun.file(p).text()); if (!d?.jobs || typeof d.jobs !== 'object') throw new Error(p); }`
  execFileSync('bun', ['-e', check, ...files], { encoding: 'utf8' })
})

it('gates PR Rust and smoke-guard checks through rust-check in ci-complete', () => {
  const rustCheck = readFileSync('.github/workflows/rust-check.yml', 'utf8').replaceAll(
    '\r\n',
    '\n'
  )
  expect(rustCheck).toContain('workflow_call:')
  expect(rustCheck).toContain('shared-key: rust-workspace-${{ matrix.os }}')
  expect(rustCheck).toContain('cargo fmt --all --check')
  expect(rustCheck).toContain('cargo clippy --workspace --all-targets -- -D warnings')
  expect(rustCheck).toContain('cargo test --workspace')
  expect(rustCheck).toContain('node --test scripts/package-native.test.mjs')
  expect(rustCheck).toContain("python -m unittest discover -s scripts/native-smoke -p 'test_*.py'")
  expect(rustCheck).not.toContain('choco install')
  expect(rustCheck).not.toContain('bun install')
  const ciComplete = workflow.split('  ci-complete:')[1]?.split(/\n {2}[\w-]+:/, 1)[0]
  expect(parseNeeds(ciComplete)).toContain('rust-check')
})

it('gives sharded native scene jobs step headroom before hard job cancellation', () => {
  const qualify = readFileSync('.github/workflows/native-os-qualify.yml', 'utf8').replaceAll(
    '\r\n',
    '\n'
  )
  const scenesJob = qualify.split('\n  scenes:\n')[1].split('\n  lifecycle:\n', 1)[0]
  const parseTriple = (block: string) =>
    block
      .match(
        /timeout-minutes: \$\{\{ inputs\.runner_os == 'macos-15-intel' && (\d+) \|\| inputs\.runner_os == 'macos-15' && (\d+) \|\| (\d+) \}\}/
      )!
      .slice(1)
      .map(Number)
  const [intel, arm, other] = parseTriple(scenesJob)
  expect(intel).toBeGreaterThanOrEqual(110)
  expect(arm).toBeGreaterThanOrEqual(70)
  expect(other).toBeGreaterThanOrEqual(55)
  const unixStep = scenesJob
    .split('- name: Install and qualify Unix scenes')[1]
    .split('\n      - name:', 1)[0]
  const [intelStep, armStep, linuxStep] = parseTriple(unixStep)
  expect(intelStep + 10).toBeLessThanOrEqual(intel)
  expect(armStep + 10).toBeLessThanOrEqual(arm)
  expect(linuxStep + 10).toBeLessThanOrEqual(other)
  const winStep = scenesJob
    .split('- name: Install and qualify Windows scenes')[1]
    .split('\n      - name:', 1)[0]
  expect(Number(winStep.match(/timeout-minutes: (\d+)/)![1]) + 10).toBeLessThanOrEqual(other)
})

it('fails the Windows OCR install when Chocolatey installs nothing', () => {
  // A 503 from the Chocolatey feed printed "installed 0/0 packages", the step
  // passed, and the job failed about 50 minutes later at tesseract (#851).
  const native = readFileSync('.github/workflows/native-os-qualify.yml', 'utf8').replaceAll(
    '\r\n',
    '\n'
  )
  const step = native.split('- name: Install Windows OCR')[1]?.split('\n      - name:', 1)[0]

  expect(step).toContain("if: runner.os == 'Windows'")
  expect(step).toContain('$attempts = 3')
  expect(step).toContain('Start-Sleep -Seconds 30')
  expect(step).toContain("$tools = [ordered]@{ tesseract = '--version'; ffmpeg = '-version' }")
  expect(step).toContain('Get-Command $_ -ErrorAction SilentlyContinue')
  expect(step).toContain('& $tool $tools[$tool]')
  expect(step).toContain('if ($LASTEXITCODE -ne 0) { throw "$tool')
  const pathPrepend = step?.indexOf('$env:PATH = "$tesseractDirectory;$env:PATH"') ?? -1
  expect(pathPrepend).toBeGreaterThan(-1)
  expect(pathPrepend).toBeLessThan(step?.indexOf('choco install') ?? -1)
})

describe('desktop package qualification workflow', () => {
  it.each(qualifiedTargets)('builds and starts $name packages on a native runner', target => {
    const matrixEntry = workflow.split(`- name: ${target.name}`)[1]?.split(/\n\s+- name: /, 1)[0]

    expect(matrixEntry).toBeDefined()
    for (const setting of [
      `runner: ${target.runner}`,
      `builder-platform: ${target.builderPlatform}`,
      `target: ${target.target}`,
      `platform: ${target.platform}`,
      `arch: ${target.arch}`,
    ]) {
      expect(matrixEntry).toContain(setting)
    }
    expect(workflow).toContain(
      'bunx electron-builder --${{ matrix.builder-platform }} ${{ matrix.target }} --${{ matrix.arch }} --publish never --config.npmRebuild=false'
    )
    expect(workflow).toContain('bun run package:smoke -- ${{ matrix.platform }} ${{ matrix.arch }}')
  })

  it('packages Linux at the advertised minimum Node version', () => {
    expect(JSON.parse(packageJson).engines.node).toBe('>=22.12.0')
    const linuxEntry = workflow.split('- name: Linux x64')[1]?.split(/\n\s+- name: /, 1)[0]
    expect(linuxEntry).toContain('node-version: 22.12.0')
    expect(workflow).toContain("node-version: ${{ matrix.node-version || '24.12.0' }}")
  })

  it('launches each generated distributable rather than its staging tree', () => {
    expect(workflow).toContain('buddy_apt sudo install --yes "./$package_file"')
    expect(workflow).toContain('./scripts/install-windows-package.ps1')
    expect(windowsInstaller).toContain('Get-ChildItem $ReleaseDirectory -Recurse')
    expect(windowsInstaller).toContain("Start-Process $installer -ArgumentList @('/S'")
    expect(windowsInstaller).toContain('BUDDY_PACKAGE_EXECUTABLE=$executable')
    expect(workflow).toContain('hdiutil attach "$dmg"')
    expect(workflow.match(/BUDDY_PACKAGE_EXECUTABLE=/g)).toHaveLength(2)
    expect(packageJson).toContain('"package:smoke": "bun scripts/package-smoke.ts"')
    expect(smokeRunner).toContain('process.env.BUDDY_PACKAGE_EXECUTABLE')
  })

  it('qualifies packages before CI can complete', () => {
    const ciComplete = workflow.split('  ci-complete:')[1]?.split(/\n {2}[\w-]+:/, 1)[0]
    for (const job of ['scope', 'package-smoke', 'package-smoke-macos'])
      expect(parseNeeds(ciComplete)).toContain(job)
    expect(workflow).toContain('if-no-files-found: warn')
    expect(workflow).toContain('release/package-smoke*.log')
    expect(workflow).toMatch(/name: Upload failed distributable\n\s+if: failure\(\)/)
  })

  it('keeps the advertised builder targets aligned with the matrix', () => {
    for (const value of ['nsis', 'deb', 'dmg', 'arm64', 'x64']) {
      expect(builderConfig).toMatch(new RegExp(`["']${value}["']`))
    }
    expect(builderConfig).toContain("maintainer: 'HemSoft <hemsoft@users.noreply.github.com>'")
    expect(builderConfig).toContain("afterPack: 'scripts/after-pack.mjs'")
    expect(afterPack).toContain("'app.asar.unpacked'")
    expect(afterPack).toContain("'node-pty'")
    expect(afterPack).toContain('readdir(nodePtyDirectory, { recursive: true })')
    expect(afterPack).toContain("endsWith('/spawn-helper')")
    expect(afterPack).toContain('0o755')
    expect(afterPack).toContain("context.electronPlatformName === 'win32'")
    expect(afterPack).toContain('await access(helper, constants.X_OK)')
    expect(afterPack).toContain('throw new Error(')
    expect(afterPack).toContain('${context.appOutDir}')
  })

  it('checks the renderer and native dependencies from the packaged runtime', () => {
    expect(mainProcess).toContain('window.__buddyPreloadReady === true')
    expect(mainProcess).toContain('document.getElementById("root")?.childElementCount > 0')
    expect(mainProcess).toContain('qualifyPackageDependencies(')
    expect(mainProcess).toContain('waitForMountedRenderer(')
    expect(mainProcess).toContain('process.resourcesPath')
    for (const dependency of ['node-pty', 'koffi']) {
      expect(runtimeQualification).toContain(`'${dependency}'`)
      expect(smokeRunner).toContain(`'${dependency}'`)
    }
    expect(runtimeQualification).toContain('@github/copilot-${platform}-${arch}')
    expect(smokeRunner).toContain('copilot-${target.platform}-${target.arch}')
    expect(smokeRunner).not.toContain("'--no-sandbox'")
    expect(smokeRunner).toContain("process.kill(-child.pid, 'SIGKILL')")
    expect(smokeRunner).toContain("spawnSync('taskkill'")
    expect(smokeRunner).toContain("detached: platform !== 'win32'")
    expect(smokeRunner).toContain("child.once('exit'")
    expect(smokeRunner).toContain("child.once('close'")
    expect(smokeRunner).toContain('5_000')
  })
})

const aptWorkflows = [
  '.github/workflows/ci.yml',
  '.github/workflows/rust-check.yml',
  '.github/workflows/native-os-qualify.yml',
  '.github/workflows/native-performance-os.yml',
]

describe('bounded apt installs', () => {
  const helperPath = 'scripts/lib/bounded-apt.sh'
  const read = (path: string) => readFileSync(path, 'utf8').replaceAll('\r\n', '\n')
  const helper = read(helperPath)
  const workflowPaths = readdirSync('.github/workflows')
    .filter(name => name.endsWith('.yml') && !name.endsWith('.lock.yml'))
    .map(name => `.github/workflows/${name}`)
  const scriptPaths = readdirSync('scripts', { recursive: true, encoding: 'utf8' })
    .filter(name => name.endsWith('.sh'))
    .map(name => `scripts/${name.replaceAll('\\', '/')}`)

  it('sends every apt update and install through the bounded helper', () => {
    const bareApt = /\bapt(?:-get)?\s+(?:-\S+\s+)*(?:update|install|upgrade|dist-upgrade)\b/
    const offenders = [...workflowPaths, ...scriptPaths]
      .filter(path => path !== helperPath)
      .flatMap(path =>
        read(path)
          .split('\n')
          .map((line, index) => ({ line, location: `${path}:${index + 1}` }))
          .filter(({ line }) => !line.trimStart().startsWith('#') && bareApt.test(line))
          .map(({ location, line }) => `${location}: ${line.trim()}`)
      )
    expect(offenders).toEqual([])
    expect(scriptPaths).toContain(helperPath)
  })

  it('bounds each attempt and names the mirror and step on failure', () => {
    expect(helper).toContain('timeout --kill-after=30 "$limit" apt-get')
    expect(helper).toContain('timeout --kill-after=30 "$remaining" dpkg --configure -a')
    // The killed apt-get leaves its dpkg running and holding the lock; the
    // recovery waits for it, and the wait and recovery share one limit.
    expect(helper).toContain(
      'while ((waited < limit)) && command -v pgrep >/dev/null && pgrep -x dpkg >/dev/null; do'
    )
    expect(helper).toContain('local remaining=$((limit > waited ? limit - waited : 1))')
    expect(helper).toContain('limit="${BUDDY_APT_LIMIT:-$limit}"')
    expect(helper).toContain(
      '-o Acquire::Retries=3 -o Acquire::http::Timeout=30 -o Acquire::https::Timeout=30'
    )
    expect(helper).toContain('local limit=600')
    expect(helper).toContain('if [[ "$step" == update ]]; then limit=300; fi')
    expect(helper).toContain('Step: apt-get %s. Mirrors: %s')
  })

  it('limits every workflow step that installs packages', () => {
    const steps = aptWorkflows.flatMap(path =>
      read(path)
        .split(/\n\s+- (?=name:|uses:)/)
        .filter(step => step.includes('buddy_apt'))
    )
    expect(steps).toHaveLength(9)
    for (const step of steps) {
      expect(step).toMatch(/\n\s+timeout-minutes: \d+\n/)
      expect(step).toContain('source scripts/lib/bounded-apt.sh')
    }
  })

  it('gives every apt step and its job room for both attempts and the failure message', () => {
    // Per buddy_apt call: two attempts, each allowed 30 s to die after its
    // limit; an install also runs one bounded dpkg recovery.
    const worstSeconds = (step: string) => {
      const override = step.match(/BUDDY_APT_LIMIT: '(\d+)'/)
      return [...step.matchAll(/buddy_apt sudo (update|install)/g)].reduce((total, [, kind]) => {
        const limit = override ? Number(override[1]) : kind === 'update' ? 300 : 600
        return total + (kind === 'update' ? 2 : 3) * (limit + 30)
      }, 0)
    }
    let checked = 0
    for (const path of aptWorkflows) {
      for (const job of read(path).split(/\n {2}(?=[\w-]+:\n)/)) {
        const jobLimit = job.match(/\n {4}timeout-minutes: (\d+)\n/)
        for (const step of job
          .split(/\n\s+- (?=name:|uses:)/)
          .filter(s => s.includes('buddy_apt'))) {
          const stepLimit = Number(step.match(/\n\s+timeout-minutes: (\d+)\n/)?.[1])
          expect(stepLimit * 60, step).toBeGreaterThanOrEqual(worstSeconds(step))
          if (jobLimit) expect(Number(jobLimit[1]), step).toBeGreaterThanOrEqual(stepLimit + 5)
          checked += 1
        }
      }
    }
    expect(checked).toBe(9)
  })
})

describe('cached apt downloads', () => {
  const read = (path: string) => readFileSync(path, 'utf8').replaceAll('\r\n', '\n')
  const jobs = {
    'native-build': read('.github/workflows/native-os-qualify.yml').split('\n  package:\n')[0],
    'native-runtime':
      read('.github/workflows/native-performance-os.yml').split(
        '\n  matching-fixture-performance:\n'
      )[1] ?? '',
  }

  it.each(Object.entries(jobs))(
    '%s restores, cleans and saves downloads around its install',
    (key, job) => {
      const steps = job.split(/\n\s+- (?=name:|uses:)/)
      const index = (name: string) => steps.findIndex(step => step.startsWith(`name: ${name}\n`))
      const install = steps.findIndex(step => step.includes('buddy_apt sudo install'))
      const order = [
        'Prepare cached apt downloads',
        'Restore cached apt downloads',
        'Drop superseded apt downloads',
        'Save cached apt downloads',
      ].map(index)
      expect(order.every(position => position > -1)).toBe(true)
      expect(order[1]).toBeLessThan(install)
      expect(order[2]).toBeGreaterThan(install)
      expect(order).toEqual([...order].sort((a, b) => a - b))

      const restore = steps[order[1]]
      const save = steps[order[3]]
      // Restore and save must name the same path, or the cache version differs.
      for (const step of [restore, save]) {
        expect(step).toContain('path: /var/cache/apt/archives/*.deb')
        expect(step).toContain("if: runner.os == 'Linux'")
      }
      expect(restore).toContain('uses: actions/cache/restore@')
      expect(restore).toContain(`key: apt-${key}-\${{ steps.apt-image.outputs.image }}-`)
      expect(restore).toMatch(new RegExp(`\\n\\s+apt-${key}-(?:\\n|$)`))
      expect(save).toContain('uses: actions/cache/save@')
      expect(save).toContain('key: ${{ steps.apt-cache.outputs.cache-primary-key }}')
      expect(save).toContain("steps.apt-cache.outputs.cache-hit != 'true'")
      // The runner user restores into apt's root-owned archive directory.
      expect(steps[order[0]]).toContain('sudo chown "$USER" /var/cache/apt/archives')
      expect(steps[order[2]]).toContain('sudo apt-get autoclean')
    }
  )
})

describe('performance runtime provisioning', () => {
  // The performance job runs the prebuilt native binary and an unpacked
  // Electron build; it compiles nothing. Run 42134408589 timed out on Ubuntu
  // fetching 181 packages (96.9 MB) for libwebkit2gtk-4.1-dev and libgtk-3-dev.
  // Under the same signed noble index, 101 of them (13.7 MB) were headers,
  // introspection data and tools pulled in only by that development closure.
  const read = (path: string) => readFileSync(path, 'utf8').replaceAll('\r\n', '\n')
  const job =
    read('.github/workflows/native-performance-os.yml')
      .split('\n  matching-fixture-performance:\n')[1]
      ?.split(/\n {2}(?=[\w-]+:\n)/, 1)[0] ?? ''
  const install =
    job.split('- name: Install performance dependencies\n')[1]?.split('\n      - ', 1)[0] ?? ''
  const compare =
    job
      .split('- name: Compare native and Electron matching fixtures\n')[1]
      ?.split('\n      - ', 1)[0] ?? ''
  const packages = (
    install.match(
      /\n {12}buddy_apt sudo install -y --no-install-recommends \\\n((?:[^\n]*\\\n)*[^\n]*)\n/
    )?.[1] ?? ''
  )
    .split(/[\s\\]+/)
    .filter(Boolean)
  // The native .deb's own runtime declaration, first alternative of each
  // relation. libc6, libgcc-s1 and libstdc++6 come with every runner image
  // (apt itself needs them), and naming them could upgrade the C library.
  const baseSystem = ['libc6', 'libgcc-s1', 'libstdc++6']
  const declared = (
    JSON.parse(read('rust/desktop-package.json')) as { linuxDependencies: string[] }
  ).linuxDependencies.map(relation => relation.split('|')[0].split('(')[0].trim())
  const nativeRuntime = declared.filter(name => !baseSystem.includes(name))
  const harness = ['xvfb', 'openbox']

  it('runs a downloaded native binary instead of building one', () => {
    expect(job).toContain('name: buddy-performance-binary-${{ inputs.runner_os }}')
    expect(job).toContain('path: rust/target/release')
    expect(job).not.toMatch(/\bcargo\s/)
    expect(packages.length).toBeGreaterThan(0)
  })

  it('installs no build SDK packages', () => {
    expect(packages.filter(name => /-dev(?:-bin)?$/.test(name))).toEqual([])
  })

  it('installs exactly the native runtime the .deb declares plus the display harness', () => {
    expect(baseSystem.every(name => declared.includes(name))).toBe(true)
    for (const name of nativeRuntime) expect(packages, name).toContain(name)
    for (const name of baseSystem) expect(packages, name).not.toContain(name)
    expect([...packages].sort()).toEqual([...nativeRuntime, ...harness].sort())
  })

  it('installs every display tool the comparison launches', () => {
    expect(compare).toContain(
      "xvfb-run -a -s '-screen 0 1600x1000x24' dbus-run-session -- bash -c '"
    )
    expect(compare).toContain('openbox >"$RUNNER_TEMP/performance-openbox.log" 2>&1 &')
    for (const name of harness) expect(packages, name).toContain(name)
  })

  it('keeps the install order, helper and bounds', () => {
    expect(install).toContain('timeout-minutes: 45\n')
    const order = [
      'bun install --frozen-lockfile',
      'if [[ "$RUNNER_OS" == Linux ]]; then',
      'source scripts/lib/bounded-apt.sh',
      'buddy_apt sudo update',
      'buddy_apt sudo install -y --no-install-recommends',
      'if [[ "$RUNNER_OS" != Windows ]]; then chmod +x rust/target/release/buddy; fi',
    ].map(line => install.indexOf(line))
    expect(order.every(index => index > -1)).toBe(true)
    expect(order).toEqual([...order].sort((a, b) => a - b))
    expect(install.match(/buddy_apt sudo (?:update|install)/g)).toEqual([
      'buddy_apt sudo update',
      'buddy_apt sudo install',
    ])
  })
})

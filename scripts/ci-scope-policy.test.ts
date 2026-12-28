import { execFileSync, spawnSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { scopePolicy, scopePolicyMap } from './ci-scope-policy'

const changes = (paths: string[]) => paths.map(path => ({ path }))

const fixtureEnv = Object.fromEntries(
  Object.entries(process.env).filter(([name]) => !name.startsWith('GIT_'))
)

describe('CI scope full-tier selection', () => {
  it('runs full Electron qualification and defers rust-check to rust.yml for main push', () => {
    const decision = scopePolicy('push', [], changes(['docs/guide.md']))
    expect(decision.tier).toBe('full')
    expect(scopePolicyMap(decision)).toEqual({
      benchmarks: 'run',
      'test-electron-memory': 'run',
      'package-smoke': 'run',
      'package-smoke-macos': 'run',
      'rust-check': 'skip',
    })
  })

  it.each(['schedule', 'workflow_dispatch', 'merge_group', 'unknown'])(
    'runs full qualification including rust-check with zero skips for %s',
    event => {
      const decision = scopePolicy(event, [], changes(['docs/guide.md']))
      expect(decision.tier).toBe('full')
      expect(scopePolicyMap(decision)).toEqual({
        benchmarks: 'run',
        'test-electron-memory': 'run',
        'package-smoke': 'run',
        'package-smoke-macos': 'run',
        'rust-check': 'run',
      })
    }
  )

  it('runs full qualification including rust-check on PRs carrying the full-qual label', () => {
    const decision = scopePolicy('pull_request', ['full-qual'], changes(['docs/guide.md']))
    expect(decision.tier).toBe('full')
    expect(scopePolicyMap(decision)).toEqual({
      benchmarks: 'run',
      'test-electron-memory': 'run',
      'package-smoke': 'run',
      'package-smoke-macos': 'run',
      'rust-check': 'run',
    })
  })
})

describe('CI scope native PR routing', () => {
  it('routes Rust-only PRs to rust-source and smoke-guards without Electron packaging', () => {
    const decision = scopePolicy('pull_request', [], changes(['rust/crates/buddy-app/src/main.rs']))
    expect(decision.rustSource).toBe('run')
    expect(decision.smokeGuards).toBe('run')
    expect(scopePolicyMap(decision)).toEqual({
      benchmarks: 'skip',
      'test-electron-memory': 'skip',
      'package-smoke': 'skip',
      'package-smoke-macos': 'skip',
      'rust-check': 'run',
    })
  })

  it('routes native-smoke and perf Python PRs to smoke-guards without compiling Rust', () => {
    const decision = scopePolicy(
      'pull_request',
      [],
      changes(['scripts/native-smoke/tab-menu-desktop.py', 'Package.swift'])
    )
    expect(decision.rustSource).toBe('skip')
    expect(decision.smokeGuards).toBe('run')
    expect(scopePolicyMap(decision)).toEqual({
      benchmarks: 'skip',
      'test-electron-memory': 'skip',
      'package-smoke': 'skip',
      'package-smoke-macos': 'skip',
      'rust-check': 'run',
    })
    const perfPy = scopePolicy('pull_request', [], changes(['perf/native-comparison.py']))
    expect(perfPy.rustSource).toBe('skip')
    expect(perfPy.smokeGuards).toBe('run')
    const nativeWf = scopePolicy(
      'pull_request',
      [],
      changes(['.github/workflows/native-os-qualify.yml', '.github/workflows/native-windows.yml'])
    )
    expect(nativeWf.packageSmoke).toBe('skip')
    expect(nativeWf.rustSource).toBe('skip')
    expect(nativeWf.smokeGuards).toBe('run')
  })

  it.each(['scripts/ralph-loops/ralph-pr.ps1', 'perf/matching-fixture.json', 'public/icon.ico'])(
    'routes Cargo build/test input %s to rust-source',
    file => {
      const decision = scopePolicy('pull_request', [], changes([file]))
      expect(decision.rustSource).toBe('run')
      expect(decision.rustCheck).toBe('run')
    }
  )

  it('routes package.json version bumps to rust-source while skipping dependency-only edits', () => {
    const before = JSON.stringify({ version: '1.0.0', dependencies: { react: '19' } })
    const versionBump = JSON.stringify({ version: '1.0.1', dependencies: { react: '19' } })
    const depBump = JSON.stringify({ version: '1.0.0', dependencies: { react: '20' } })
    expect(
      scopePolicy('pull_request', [], [{ path: 'package.json', before, after: versionBump }])
        .rustSource
    ).toBe('run')
    expect(
      scopePolicy('pull_request', [], [{ path: 'package.json', before, after: depBump }]).rustSource
    ).toBe('skip')
  })
})

describe('CI scope PR-tier selection', () => {
  it('defers heavy qualification and skips package-smoke and rust-check for docs-only PRs', () => {
    const decision = scopePolicy(
      'pull_request',
      [],
      changes([
        'docs/CI-FEEDBACK.md',
        'README.md',
        'e2e/fixtures.ts',
        'src/utils/dateUtils.test.ts',
        'scripts/ci-scope-policy.test.ts',
      ])
    )
    expect(decision.tier).toBe('pr')
    expect(scopePolicyMap(decision)).toEqual({
      benchmarks: 'skip',
      'test-electron-memory': 'skip',
      'package-smoke': 'skip',
      'package-smoke-macos': 'skip',
      'rust-check': 'skip',
    })
  })

  it.each([
    'src/main.tsx',
    'electron/main.ts',
    'electron-builder.json5',
    'vite.config.ts',
    'perf/startup-timing.ts',
    'bun.lock',
    '.github/workflows/ci.yml',
    'scripts/package-smoke.ts',
    'unknown-root-file.txt',
  ])('runs Linux/Windows package-smoke without rust-check on PR when %s changes', file => {
    const decision = scopePolicy('pull_request', [], changes(['docs/guide.md', file]))
    expect(decision.tier).toBe('pr')
    expect(scopePolicyMap(decision)).toEqual({
      benchmarks: 'skip',
      'test-electron-memory': 'skip',
      'package-smoke': 'run',
      'package-smoke-macos': 'skip',
      'rust-check': 'skip',
    })
  })

  it('fails closed to running package-smoke and rust-check on empty PR diff', () => {
    const before = JSON.stringify({ version: '1.0.0', dependencies: { react: '19' } })
    const versionBump = JSON.stringify({ version: '1.0.1', dependencies: { react: '19' } })
    const depBump = JSON.stringify({ version: '1.0.0', dependencies: { react: '20' } })
    const emptyDecision = scopePolicy('pull_request', [], [])
    expect(emptyDecision.packageSmoke).toBe('run')
    expect(emptyDecision.rustSource).toBe('run')
    expect(emptyDecision.smokeGuards).toBe('run')
    expect(emptyDecision.rustCheck).toBe('run')
    expect(
      scopePolicy('pull_request', [], changes(['electron/runtime.ts', 'docs/runtime.ts']))
        .packageSmoke
    ).toBe('run')
    expect(
      scopePolicy('pull_request', [], [{ path: 'package.json', before, after: versionBump }])
        .packageSmoke
    ).toBe('skip')
    expect(
      scopePolicy('pull_request', [], [{ path: 'package.json', before, after: depBump }])
        .packageSmoke
    ).toBe('run')
    expect(
      scopePolicy('pull_request', [], [{ path: 'package.json', before, after: depBump }]).rustCheck
    ).toBe('skip')
  })
})

describe('CI scope CLI', () => {
  it('writes outputs and policy JSON for real Git pull_request and push events', () => {
    const directory = mkdtempSync(join(tmpdir(), 'ci-scope-policy-'))
    const git = (...args: string[]) =>
      execFileSync('git', args, { cwd: directory, encoding: 'utf8', env: fixtureEnv }).trim()
    const commit = (message: string) => {
      git('add', '.')
      git(
        '-c',
        'user.name=Scope Test',
        '-c',
        'user.email=scope@example.test',
        'commit',
        '-qm',
        message
      )
      return git('rev-parse', 'HEAD')
    }
    try {
      git('init', '-q')
      git('config', 'core.autocrlf', 'false')
      writeFileSync(join(directory, 'package.json'), JSON.stringify({ version: '1.0.0' }))
      const base = commit('base')
      writeFileSync(join(directory, 'README.md'), 'docs change\n')
      const head = commit('docs')
      const eventPath = join(directory, 'event.json')
      writeFileSync(
        eventPath,
        JSON.stringify({ pull_request: { base: { sha: base }, head: { sha: head }, labels: [] } })
      )
      const outputPath = join(directory, 'output.txt')
      const summaryPath = join(directory, 'summary.md')
      const result = spawnSync('bun', [resolve('scripts/ci-scope-policy.ts')], {
        cwd: directory,
        encoding: 'utf8',
        env: {
          ...fixtureEnv,
          GITHUB_EVENT_NAME: 'pull_request',
          GITHUB_EVENT_PATH: eventPath,
          GITHUB_OUTPUT: outputPath,
          GITHUB_STEP_SUMMARY: summaryPath,
        },
      })
      expect(result.status, result.stderr).toBe(0)
      const output = readFileSync(outputPath, 'utf8')
      expect(output).toContain('tier=pr')
      expect(output).toContain('benchmarks=skip')
      expect(output).toContain('package_smoke=skip')
      expect(output).toContain('policy_json={')

      const liveOutputPath = join(directory, 'output-live.txt')
      const liveResult = spawnSync('bun', [resolve('scripts/ci-scope-policy.ts')], {
        cwd: directory,
        encoding: 'utf8',
        env: {
          ...fixtureEnv,
          GITHUB_EVENT_NAME: 'pull_request',
          GITHUB_EVENT_PATH: eventPath,
          GITHUB_OUTPUT: liveOutputPath,
          GITHUB_STEP_SUMMARY: summaryPath,
          LIVE_PR_LABELS_FETCHED: 'true',
          LIVE_PR_LABELS: 'full-qual\n',
        },
      })
      expect(liveResult.status, liveResult.stderr).toBe(0)
      expect(readFileSync(liveOutputPath, 'utf8')).toContain('tier=full')
    } finally {
      rmSync(directory, { recursive: true })
    }
  })
})

describe('CI scope native workflow routing', () => {
  it('classifies native-performance-os.yml under smoke-guards instead of Electron packaging', () => {
    const decision = scopePolicy(
      'pull_request',
      [],
      changes(['.github/workflows/native-performance-os.yml'])
    )
    expect(decision.tier).toBe('pr')
    expect(decision.rustSource).toBe('skip')
    expect(decision.smokeGuards).toBe('run')
    expect(scopePolicyMap(decision)).toEqual({
      benchmarks: 'skip',
      'test-electron-memory': 'skip',
      'package-smoke': 'skip',
      'package-smoke-macos': 'skip',
      'rust-check': 'run',
    })
  })
})

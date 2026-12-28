import { spawnSync } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

const workflow = readFileSync('.github/workflows/ci.yml', 'utf8').replaceAll('\r\n', '\n')
const rustCheckWorkflow = readFileSync('.github/workflows/rust-check.yml', 'utf8').replaceAll(
  '\r\n',
  '\n'
)
const nativeQualifyWorkflow = readFileSync(
  '.github/workflows/native-os-qualify.yml',
  'utf8'
).replaceAll('\r\n', '\n')
function stepScript(name: string, source = workflow): string {
  const start = source.indexOf(`      - name: ${name}\n`)
  if (start < 0) throw new Error(`Missing workflow step ${name}`)
  const block = source.slice(start).split('\n      - name:')[0]
  const script = `${block}\n`.match(/ {8}run: \|\n((?: {10}.*\n|\n)+)/)?.[1]
  if (!script) throw new Error(`Missing script for ${name}`)
  return script
    .split('\n')
    .map(line => line.slice(10))
    .join('\n')
}
function runGate(name: string, env: Record<string, string>, source = workflow) {
  const windowsBash = String.raw`C:\Program Files\Git\bin\bash.exe`
  const bash = process.platform === 'win32' && existsSync(windowsBash) ? windowsBash : 'bash'
  return spawnSync(
    bash,
    ['--noprofile', '--norc', '-eo', 'pipefail', '-c', stepScript(name, source)],
    {
      env: { ...process.env, ...env },
      encoding: 'utf8',
      timeout: 10000,
    }
  )
}

describe('CI qualification gates', () => {
  it.each([
    ['success', 'run', 'success', 0],
    ['success', 'skip', 'skipped', 0],
    ['success', 'run', 'skipped', 1],
    ['success', 'run', 'failure', 1],
    ['success', 'run', 'cancelled', 1],
    ['success', 'defer', 'skipped', 1],
    ['success', 'skip', 'failure', 1],
    ['failure', 'skip', 'skipped', 1],
    ['cancelled', 'skip', 'skipped', 1],
    ['success', '', 'skipped', 1],
  ])('enforces policy %s / %s / %s', (policy, mode, samples, expected) => {
    const result = runGate('Validate qualification policy and sample jobs', {
      POLICY_RESULT: policy,
      MODE: mode,
      SAMPLES_RESULT: samples,
    })
    expect(result.status, result.stderr).toBe(expected)
  })
  it('Check fast feedback jobs rejects failure, cancellation, and unexpected skips', () => {
    for (const state of ['failure', 'cancelled', 'skipped']) {
      expect(
        runGate('Check fast feedback jobs', {
          RESULTS: JSON.stringify({ a: { result: 'success' }, b: { result: state } }),
        }).status
      ).toBe(1)
    }
    expect(
      runGate('Check fast feedback jobs', {
        RESULTS: JSON.stringify({ a: { result: 'success' } }),
      }).status
    ).toBe(0)
  })
})

describe('CI final qualification scope gate', () => {
  const fullPolicy = JSON.stringify({
    benchmarks: 'run',
    'test-electron-memory': 'run',
    'package-smoke': 'run',
    'package-smoke-macos': 'run',
    'rust-check': 'run',
  })
  const prPolicy = JSON.stringify({
    benchmarks: 'skip',
    'test-electron-memory': 'skip',
    'package-smoke': 'run',
    'package-smoke-macos': 'skip',
    'rust-check': 'skip',
  })

  it('rejects failure, cancellation, and any skip on full tier', () => {
    for (const state of ['failure', 'cancelled', 'skipped']) {
      expect(
        runGate('Check final qualification', {
          SCOPE_RESULT: 'success',
          SCOPE_POLICY: fullPolicy,
          RESULTS: JSON.stringify({ scope: { result: 'success' }, benchmarks: { result: state } }),
        }).status
      ).toBe(1)
    }
  })

  it('allows only scope-approved skips on PR tier and fails closed on missing or failed scope', () => {
    expect(
      runGate('Check final qualification', {
        SCOPE_RESULT: 'success',
        SCOPE_POLICY: prPolicy,
        RESULTS: JSON.stringify({
          scope: { result: 'success' },
          'ci-feedback': { result: 'success' },
          benchmarks: { result: 'skipped' },
          'test-electron-memory': { result: 'skipped' },
          'package-smoke': { result: 'success' },
          'package-smoke-macos': { result: 'skipped' },
          'rust-check': { result: 'skipped' },
        }),
      }).status
    ).toBe(0)
    for (const job of ['ci-feedback', 'package-smoke']) {
      expect(
        runGate('Check final qualification', {
          SCOPE_RESULT: 'success',
          SCOPE_POLICY: prPolicy,
          RESULTS: JSON.stringify({ scope: { result: 'success' }, [job]: { result: 'skipped' } }),
        }).status
      ).toBe(1)
    }
    for (const bad of [
      { SCOPE_RESULT: 'failure', SCOPE_POLICY: prPolicy },
      { SCOPE_RESULT: 'success', SCOPE_POLICY: '' },
      { SCOPE_RESULT: 'success', SCOPE_POLICY: '[]' },
    ]) {
      expect(
        runGate('Check final qualification', {
          ...bad,
          RESULTS: JSON.stringify({ scope: { result: 'success' } }),
        }).status
      ).toBe(1)
    }
  })
})

describe('rust-check reusable workflow gate', () => {
  it.each([
    ['true', 'false', 'success', 'skipped', 0],
    ['false', 'true', 'skipped', 'success', 0],
    ['true', 'true', 'success', 'success', 0],
    ['false', 'false', 'skipped', 'skipped', 1],
    ['true', 'false', 'failure', 'skipped', 1],
    ['true', 'false', 'skipped', 'skipped', 1],
    ['false', 'true', 'skipped', 'failure', 1],
    ['true', 'true', 'success', 'skipped', 1],
  ])(
    'enforces rust=%s guards=%s with results %s/%s -> %d',
    (runRust, runGuards, rustResult, guardsResult, expected) => {
      const result = runGate(
        'Verify requested Rust checks',
        {
          RUN_RUST: runRust,
          RUN_SMOKE_GUARDS: runGuards,
          RUST_SOURCE_RESULT: rustResult,
          SMOKE_GUARDS_RESULT: guardsResult,
        },
        rustCheckWorkflow
      )
      expect(result.status, result.stderr).toBe(expected)
    }
  )
})

describe('native-os-qualify fail-closed aggregator gate', () => {
  const baseEnv = {
    PLAN_RESULT: 'success',
    VALIDATE_RESULT: 'success',
    PACKAGE_RESULT: 'success',
    SCENES_RESULT: 'success',
    LIFECYCLE_RESULT: 'success',
    IS_DIAGNOSTIC: 'false',
    REUSE_PACKAGE: 'false',
    PLATFORM_INPUT: 'windows',
    SUMMARY_RC: '0',
  }

  it.each([
    ['full Windows qualifying pass', {}, 0],
    ['full macOS qualifying pass', { PLATFORM_INPUT: 'macos', LIFECYCLE_RESULT: 'success' }, 0],
    [
      'diagnostic package reuse pass',
      {
        IS_DIAGNOSTIC: 'true',
        REUSE_PACKAGE: 'true',
        VALIDATE_RESULT: 'skipped',
        PACKAGE_RESULT: 'skipped',
        LIFECYCLE_RESULT: 'skipped',
      },
      0,
    ],
    ['missing or failed scene summary', { SUMMARY_RC: '1' }, 1],
    ['skipped Windows lifecycle on qualifying run', { LIFECYCLE_RESULT: 'skipped' }, 1],
    [
      'skipped macOS lifecycle on qualifying run',
      { PLATFORM_INPUT: 'macos', LIFECYCLE_RESULT: 'skipped' },
      1,
    ],
    ['failed validate job', { VALIDATE_RESULT: 'failure' }, 1],
    ['skipped package without reuse', { PACKAGE_RESULT: 'skipped' }, 1],
  ])('%s -> %d', (_, overrides, expected) => {
    const result = runGate(
      'Enforce fail-closed qualification gate',
      { ...baseEnv, ...overrides },
      nativeQualifyWorkflow
    )
    expect(result.status, result.stderr).toBe(expected)
  })
})

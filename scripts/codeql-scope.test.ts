import { execFileSync, spawnSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { codeqlMatrix } from './codeql-scope'

const fixtureEnv = Object.fromEntries(
  Object.entries(process.env).filter(([name]) => !name.startsWith('GIT_'))
)

const languages = (eventName: string, files: string[]) =>
  codeqlMatrix(eventName, files).map(entry => entry.language)

describe('CodeQL language selection', () => {
  it('scans all five languages on schedule and manual dispatch', () => {
    for (const eventName of ['schedule', 'workflow_dispatch']) {
      expect(languages(eventName, ['docs/CODEQL.md'])).toEqual([
        'actions',
        'javascript-typescript',
        'python',
        'rust',
        'swift',
      ])
    }
  })

  it('always scans Actions, JS/TS, Python, and Rust on main pushes and adds Swift when Swift changes', () => {
    expect(languages('push', ['src/main.tsx'])).toEqual([
      'actions',
      'javascript-typescript',
      'python',
      'rust',
    ])
    expect(languages('push', ['Package.swift'])).toEqual([
      'actions',
      'javascript-typescript',
      'python',
      'rust',
      'swift',
    ])
  })

  it('skips Rust and Swift on non-native PRs and includes them when native files change', () => {
    expect(languages('pull_request', ['src/main.tsx', 'docs/CODEQL.md'])).toEqual([
      'actions',
      'javascript-typescript',
      'python',
    ])
    expect(languages('pull_request', ['rust/crates/buddy-app/src/main.rs'])).toEqual([
      'actions',
      'javascript-typescript',
      'python',
      'rust',
    ])
    expect(languages('pull_request', ['scripts/native-smoke/macos-ocr-words/main.swift'])).toEqual([
      'actions',
      'javascript-typescript',
      'python',
      'swift',
    ])
  })

  it('fails closed to include Rust on empty PR diffs', () => {
    expect(languages('pull_request', [])).toEqual([
      'actions',
      'javascript-typescript',
      'python',
      'rust',
    ])
  })
})

function runScopeCli(directory: string, eventName: string, payload: unknown) {
  const eventPath = join(directory, `${eventName}-event.json`)
  const outputPath = join(directory, `${eventName}-output.txt`)
  writeFileSync(eventPath, JSON.stringify(payload))
  const result = spawnSync('bun', [resolve('scripts/codeql-scope.ts')], {
    cwd: directory,
    encoding: 'utf8',
    env: {
      ...fixtureEnv,
      GITHUB_EVENT_NAME: eventName,
      GITHUB_EVENT_PATH: eventPath,
      GITHUB_OUTPUT: outputPath,
      GITHUB_STEP_SUMMARY: join(directory, 'summary.md'),
    },
  })
  expect(result.status, result.stderr).toBe(0)
  return readFileSync(outputPath, 'utf8')
}

describe('CodeQL workflow contract', () => {
  it('uses pinned CodeQL actions, least-privilege permissions, and extended queries without path-filtering triggers', () => {
    const workflow = readFileSync('.github/workflows/codeql.yml', 'utf8').replaceAll('\r\n', '\n')
    const scopeBlock = workflow.split('\n  scope:\n')[1]?.split('\n  analyze:\n')[0] ?? ''
    const analyzeBlock = workflow.split('\n  analyze:\n')[1] ?? ''
    expect(scopeBlock).not.toContain('security-events: write')
    expect(analyzeBlock).toContain('security-events: write')
    expect(workflow).toContain('run: bun scripts/codeql-scope.ts')
    expect(workflow).toContain('build-mode: ${{ matrix.build_mode }}')
    expect(workflow).toContain('queries: security-extended')
    expect(workflow).toContain('category: /language:${{ matrix.language }}')
    expect(workflow).not.toContain('paths:')
    expect(workflow).not.toContain('paths-ignore:')
    expect(workflow).toMatch(/uses: github\/codeql-action\/init@[0-9a-f]{40}/)
    expect(workflow).toMatch(/uses: github\/codeql-action\/analyze@[0-9a-f]{40}/)
  })
})

describe('CodeQL scope CLI', () => {
  it('writes scoped matrices from real Git pull_request and merge_group events', () => {
    const directory = mkdtempSync(join(tmpdir(), 'codeql-scope-'))
    const git = (...args: string[]) =>
      execFileSync('git', args, { cwd: directory, encoding: 'utf8', env: fixtureEnv }).trim()
    const commit = (message: string) => {
      git('add', '.')
      git(
        '-c',
        'user.name=CodeQL Test',
        '-c',
        'user.email=codeql@example.test',
        'commit',
        '-qm',
        message
      )
      return git('rev-parse', 'HEAD')
    }
    try {
      git('init', '-q')
      git('config', 'core.autocrlf', 'false')
      writeFileSync(join(directory, 'README.md'), 'base\n')
      const base = commit('base')
      writeFileSync(join(directory, 'README.md'), 'docs change\n')
      const head = commit('docs')

      const prOutput = runScopeCli(directory, 'pull_request', {
        pull_request: { base: { sha: base }, head: { sha: head } },
      })
      expect(prOutput).toContain('"javascript-typescript"')
      expect(prOutput).not.toContain('"rust"')
      expect(prOutput).not.toContain('"swift"')

      const mgOutput = runScopeCli(directory, 'merge_group', {
        merge_group: { base_sha: base, head_sha: head },
      })
      expect(mgOutput).toContain('"rust"')
      expect(mgOutput).not.toContain('"swift"')
    } finally {
      rmSync(directory, { recursive: true })
    }
  })
})

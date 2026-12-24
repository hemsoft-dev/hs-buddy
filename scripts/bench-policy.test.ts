import { execFileSync, spawnSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { benchmarkPolicy, resolveBaselineSha } from './bench-policy'

const pkg = {
  version: '1.0.0',
  dependencies: { 'cron-parser': '5.0.0' },
  devDependencies: { vitest: '4.1.11' },
  scripts: { bench: 'vitest bench' },
}

// Hooks export repository-local Git variables. Temporary repositories must not
// inherit them, including when the policy CLI launches Git itself.
const fixtureEnv = Object.fromEntries(
  Object.entries(process.env).filter(([name]) => !name.startsWith('GIT_'))
)

function createGitFixtureRepo(prefix: string) {
  const directory = mkdtempSync(join(tmpdir(), prefix))
  const git = (...args: string[]) =>
    execFileSync('git', args, { cwd: directory, encoding: 'utf8', env: fixtureEnv }).trim()
  const commit = (message = 'fixture') => {
    git('add', '.')
    git(
      '-c',
      'user.name=Benchmark Test',
      '-c',
      'user.email=benchmark@example.test',
      'commit',
      '-qm',
      message
    )
    return git('rev-parse', 'HEAD')
  }
  git('init', '-q')
  git('config', 'core.autocrlf', 'false')
  return { directory, commit }
}

describe('benchmark policy CLI', () => {
  it.each(['documentation', 'initial history'])(
    'handles %s through the real Git/event CLI',
    kind => {
      const { directory, commit } = createGitFixtureRepo('bench-policy-test-')
      try {
        writeFileSync(join(directory, 'package.json'), JSON.stringify(pkg))
        const base = commit()
        if (kind === 'documentation') {
          writeFileSync(join(directory, 'README.md'), 'Documentation only\n')
          writeFileSync(
            join(directory, 'package.json'),
            JSON.stringify({ ...pkg, version: '1.0.1' })
          )
          commit()
        }
        const eventPath = join(directory, 'event.json')
        writeFileSync(
          eventPath,
          JSON.stringify(kind === 'documentation' ? { pull_request: { base: { sha: base } } } : {})
        )
        const result = spawnSync('bun', [resolve('scripts/bench-policy.ts')], {
          cwd: directory,
          encoding: 'utf8',
          env: {
            ...fixtureEnv,
            GITHUB_EVENT_NAME: kind === 'documentation' ? 'pull_request' : 'workflow_dispatch',
            GITHUB_EVENT_PATH: eventPath,
            GITHUB_OUTPUT: join(directory, 'output.txt'),
            GITHUB_STEP_SUMMARY: join(directory, 'summary.md'),
          },
        })
        expect(result.status, result.stderr).toBe(0)
        const mode = kind === 'documentation' ? 'skip' : 'advisory'
        expect(JSON.parse(readFileSync(join(directory, 'bench-policy.json'), 'utf8')).mode).toBe(
          mode
        )
        expect(readFileSync(join(directory, 'output.txt'), 'utf8')).toContain(`mode=${mode}`)
        expect(readFileSync(join(directory, 'summary.md'), 'utf8')).toContain(
          kind === 'documentation' ? 'No benchmarked runtime' : 'No earlier revision'
        )
      } finally {
        rmSync(directory, { recursive: true })
      }
    }
  )
})

describe('benchmark baseline CLI', () => {
  it('uses BENCH_BASELINE_SHA when it is an ancestor of HEAD on main push runs', () => {
    const { directory, commit } = createGitFixtureRepo('bench-policy-ancestor-')
    try {
      writeFileSync(join(directory, 'package.json'), JSON.stringify(pkg))
      const greenBase = commit('green-base')
      writeFileSync(join(directory, 'README.md'), 'intermediate commit\n')
      const skipped = commit('skipped-commit')
      writeFileSync(join(directory, 'README.md'), 'latest commit\n')
      commit('head-commit')

      const eventPath = join(directory, 'event.json')
      writeFileSync(eventPath, JSON.stringify({ before: skipped }))
      const runCli = (envBaselineSha: string) =>
        spawnSync('bun', [resolve('scripts/bench-policy.ts')], {
          cwd: directory,
          encoding: 'utf8',
          env: {
            ...fixtureEnv,
            GITHUB_EVENT_NAME: 'push',
            GITHUB_EVENT_PATH: eventPath,
            GITHUB_OUTPUT: join(directory, 'output.txt'),
            GITHUB_STEP_SUMMARY: join(directory, 'summary.md'),
            BENCH_BASELINE_SHA: envBaselineSha,
          },
        })

      expect(runCli(greenBase).status).toBe(0)
      expect(JSON.parse(readFileSync(join(directory, 'bench-policy.json'), 'utf8')).base).toBe(
        greenBase
      )
      expect(runCli('f'.repeat(40)).status).toBe(0)
      expect(JSON.parse(readFileSync(join(directory, 'bench-policy.json'), 'utf8')).base).toBe(
        skipped
      )
    } finally {
      rmSync(directory, { recursive: true })
    }
  })
})

describe('benchmark runtime and harness classification', () => {
  it('skips documentation and automatic package metadata bumps', () => {
    expect(
      benchmarkPolicy(
        ['docs/guide.md', 'CHANGELOG.md', 'package.json'],
        pkg,
        { ...pkg, version: '1.0.1' },
        'pull_request'
      ).mode
    ).toBe('skip')
  })
  it.each([
    'src/utils/dateUtils.ts',
    'electron/services/copilotSessionService.ts',
    'convex/lib/cronUtils.ts',
    'shared/constants.ts',
    'perf/ipc-throughput.ts',
    'bun.lock',
  ])('enforces runtime/dependency change %s', file => {
    expect(benchmarkPolicy([file], pkg, pkg, 'pull_request').mode).toBe('enforce')
  })
  it('enforces production dependency upgrades instead of making all dependencies advisory', () => {
    expect(
      benchmarkPolicy(
        ['package.json'],
        pkg,
        { ...pkg, dependencies: { 'cron-parser': '5.1.0' } },
        'pull_request'
      ).mode
    ).toBe('enforce')
  })
  it.each([
    'src/utils/dateUtils.bench.ts',
    'scripts/bench-median.ts',
    'vitest.config.ts',
    'tsconfig.json',
    'tsconfig.node.json',
    'bunfig.toml',
    '.github/workflows/benchmarks.yml',
    '.github/actions/setup-bun/action.yml',
    'src/test/setup.ts',
  ])('explains harness change %s', file => {
    const policy = benchmarkPolicy([file], pkg, pkg, 'pull_request')
    expect(policy.mode).toBe('advisory')
    expect(policy.reasons.join(' ')).toContain(file)
  })
  it('explains toolchain and benchmark command changes', () => {
    for (const change of [
      { devDependencies: { vitest: '5.0.0' } },
      { scripts: { bench: 'vitest bench --run' } },
      { engines: { node: '25' } },
    ]) {
      const policy = benchmarkPolicy(['package.json'], pkg, { ...pkg, ...change }, 'pull_request')
      expect(policy.mode).toBe('advisory')
      expect(policy.reasons.length).toBeGreaterThan(0)
    }
  })
  it.each(['push', 'workflow_dispatch', 'merge_group', 'schedule'])(
    'retains comparison on %s',
    event => {
      expect(benchmarkPolicy([], pkg, pkg, event).mode).toBe('enforce')
    }
  )
  it('enforces benchmarks on full-qual PRs even for documentation-only diffs', () => {
    expect(benchmarkPolicy(['docs/guide.md'], pkg, pkg, 'pull_request', true).mode).toBe('enforce')
  })
})

describe('benchmark baseline resolution', () => {
  const head = 'a'.repeat(40)
  const parent = 'b'.repeat(40)
  const lastGreen = 'c'.repeat(40)
  const eventBefore = 'd'.repeat(40)

  it('prefers the last qualified green main SHA on push and schedule runs', () => {
    for (const eventName of ['push', 'schedule', 'workflow_dispatch']) {
      expect(
        resolveBaselineSha({
          eventName,
          event: { before: eventBefore },
          envBaselineSha: lastGreen,
          headSha: head,
          parentSha: parent,
          isAncestorFn: (ancestor, descendant) => ancestor === lastGreen && descendant === head,
        })
      ).toBe(lastGreen)
    }
  })

  it('falls back to event.before or parent when env baseline is absent, equal to HEAD, or not an ancestor', () => {
    expect(
      resolveBaselineSha({
        eventName: 'push',
        event: { before: eventBefore },
        envBaselineSha: head,
        headSha: head,
        parentSha: parent,
        isAncestorFn: () => true,
      })
    ).toBe(eventBefore)
    expect(
      resolveBaselineSha({
        eventName: 'push',
        event: { before: eventBefore },
        envBaselineSha: lastGreen,
        headSha: head,
        parentSha: parent,
        isAncestorFn: () => false,
      })
    ).toBe(eventBefore)
    expect(
      resolveBaselineSha({
        eventName: 'schedule',
        event: {},
        envBaselineSha: '',
        headSha: head,
        parentSha: parent,
        isAncestorFn: () => true,
      })
    ).toBe(parent)
  })

  it('always uses the PR or merge-group base SHA instead of envBaselineSha', () => {
    expect(
      resolveBaselineSha({
        eventName: 'pull_request',
        event: { pull_request: { base: { sha: eventBefore } } },
        envBaselineSha: lastGreen,
        headSha: head,
        parentSha: parent,
        isAncestorFn: () => true,
      })
    ).toBe(eventBefore)
    expect(
      resolveBaselineSha({
        eventName: 'merge_group',
        event: { merge_group: { base_sha: eventBefore } },
        envBaselineSha: lastGreen,
        headSha: head,
        parentSha: parent,
        isAncestorFn: () => true,
      })
    ).toBe(eventBefore)
  })
})

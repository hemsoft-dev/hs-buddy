import { spawnSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import { cleanChildEnv, planPreCommitValidation } from './pre-commit-validate'

describe('staged-file pre-commit validation planner', () => {
  it('skips heavy checks for documentation, Markdown, or workflow-only commits', () => {
    const files = ['docs/CI-FEEDBACK.md', '.github/workflows/ci.yml', '.husky/pre-commit']
    expect(planPreCommitValidation(files, files)).toEqual([])
  })

  it('routes renderer, Electron, and Convex staged files to their matching Vitest configs plus typecheck', () => {
    const renderer = planPreCommitValidation(['src/utils/dateUtils.ts'], ['src/utils/dateUtils.ts'])
    expect(renderer.map(step => [step.command, ...step.args])).toEqual([
      ['bun', 'x', 'vitest', 'related', '--run', '--passWithNoTests', 'src/utils/dateUtils.ts'],
      ['bun', 'run', 'typecheck'],
    ])

    const electron = planPreCommitValidation(['electron/main.ts'], ['electron/main.ts'])
    expect(electron[0]?.args).toEqual([
      'x',
      'vitest',
      'related',
      '--config',
      'vitest.electron.config.ts',
      '--run',
      '--passWithNoTests',
      'electron/main.ts',
    ])

    const convex = planPreCommitValidation(['convex/runs.ts'], ['convex/runs.ts'])
    expect(convex[0]?.args).toEqual([
      'x',
      'vitest',
      'related',
      '--config',
      'vitest.convex.config.ts',
      '--run',
      '--passWithNoTests',
      'convex/runs.ts',
    ])
  })

  it('runs typecheck without vitest related when only lockfile, config, or deleted TS files are staged', () => {
    expect(planPreCommitValidation(['bun.lock'], ['bun.lock']).map(step => step.args)).toEqual([
      ['run', 'typecheck'],
    ])
    expect(planPreCommitValidation(['src/removed.ts'], []).map(step => step.args)).toEqual([
      ['run', 'typecheck'],
    ])
  })

  it('runs cargo fmt check inside rust/ so rust-toolchain.toml applies', () => {
    const files = ['rust/crates/buddy-app/src/main.rs']
    const steps = planPreCommitValidation(files, files)
    expect(steps).toEqual([
      { label: 'rustfmt check', command: 'cargo', args: ['fmt', '--all', '--check'], cwd: 'rust' },
    ])
  })
})

describe('staged-file Python smoke test planner', () => {
  it('strips Git hook local environment variables before spawning child test processes', () => {
    const cleaned = cleanChildEnv(
      {
        PATH: '/usr/bin',
        GIT_DIR: '/repo/.git/worktrees/wt',
        GIT_INDEX_FILE: '/repo/.git/worktrees/wt/index',
        GIT_WORK_TREE: '/repo/wt',
      },
      ['GIT_DIR', 'GIT_INDEX_FILE', 'GIT_WORK_TREE']
    )
    expect(cleaned.PATH).toBe('/usr/bin')
    expect(cleaned.GIT_DIR).toBeUndefined()
    expect(cleaned.GIT_INDEX_FILE).toBeUndefined()
    expect(cleaned.GIT_WORK_TREE).toBeUndefined()
  })

  it('uses unittest discover with -s scripts/native-smoke so sibling imports resolve', () => {
    const matched = planPreCommitValidation(
      ['scripts/native-smoke/tab-menu-desktop.py'],
      ['scripts/native-smoke/tab-menu-desktop.py'],
      path => path === 'scripts/native-smoke/test_tab_menu_desktop.py'
    )
    expect(matched[0]?.args).toEqual([
      '-m',
      'unittest',
      'discover',
      '-s',
      'scripts/native-smoke',
      '-p',
      'test_tab_menu_desktop.py',
    ])

    const pythonProbe = spawnSync(matched[0].command, ['--version'], { encoding: 'utf8' })
    if (pythonProbe.status === 0) {
      const run = spawnSync(matched[0].command, matched[0].args, {
        encoding: 'utf8',
        timeout: 15_000,
      })
      expect(run.status, run.stderr).toBe(0)
    }

    const fallback = planPreCommitValidation(
      ['scripts/native-smoke/shared-helper.py'],
      ['scripts/native-smoke/shared-helper.py'],
      () => false
    )
    expect(fallback[0]?.args).toEqual([
      '-m',
      'unittest',
      'discover',
      '-s',
      'scripts/native-smoke',
      '-p',
      'test_*.py',
    ])
  }, 20_000)
})

describe('weekly coverage threshold workflow contract', () => {
  it('separates read-only coverage measurement from issue reporting without requiring PR creation permissions', () => {
    const workflow = readFileSync('.github/workflows/coverage-thresholds.yml', 'utf8').replaceAll(
      '\r\n',
      '\n'
    )
    const measureBlock = workflow.split('\n  measure:\n')[1]?.split('\n  report:\n')[0] ?? ''
    const reportBlock = workflow.split('\n  report:\n')[1] ?? ''
    expect(measureBlock).toContain('persist-credentials: false')
    expect(measureBlock).not.toContain('contents: write')
    expect(measureBlock).not.toContain('issues: write')
    expect(measureBlock).toContain('bun run test:coverage')
    expect(measureBlock).toContain('bun run coverage:ratchet')
    expect(measureBlock).toContain('bun run test:electron:coverage')
    expect(measureBlock).toContain('bun run coverage:ratchet:electron')
    expect(reportBlock).toContain('issues: write')
    expect(reportBlock).not.toContain('bun install')
    expect(reportBlock).not.toContain('gh pr create')
  })
})

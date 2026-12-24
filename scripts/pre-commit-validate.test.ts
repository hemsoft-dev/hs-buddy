import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import { planPreCommitValidation } from './pre-commit-validate'

describe('staged-file pre-commit validation planner', () => {
  it('skips heavy checks for documentation, Markdown, or workflow-only commits', () => {
    const files = ['docs/CI-FEEDBACK.md', '.github/workflows/ci.yml', '.husky/pre-commit']
    expect(planPreCommitValidation(files, files)).toEqual([])
  })

  it('runs vitest related and typecheck when TypeScript or JavaScript files are staged', () => {
    const files = ['src/utils/dateUtils.ts', 'docs/README.md']
    const steps = planPreCommitValidation(files, files)
    expect(steps.map(step => [step.command, ...step.args])).toEqual([
      ['bun', 'x', 'vitest', 'related', '--run', '--passWithNoTests', 'src/utils/dateUtils.ts'],
      ['bun', 'run', 'typecheck'],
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

  it('runs cargo fmt check when Rust files are staged', () => {
    const files = ['rust/crates/buddy-app/src/main.rs']
    const steps = planPreCommitValidation(files, files)
    expect(steps.map(step => [step.command, ...step.args])).toEqual([
      ['cargo', 'fmt', '--manifest-path', 'rust/Cargo.toml', '--all', '--check'],
    ])
  })

  it('runs matching Python smoke unit tests or falls back to discovery', () => {
    const matched = planPreCommitValidation(
      ['scripts/native-smoke/tab-menu-desktop.py'],
      ['scripts/native-smoke/tab-menu-desktop.py'],
      path => path === 'scripts/native-smoke/test_tab_menu_desktop.py'
    )
    expect(matched[0]?.args).toEqual([
      '-m',
      'unittest',
      'scripts/native-smoke/test_tab_menu_desktop.py',
    ])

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
  })
})

describe('weekly coverage threshold workflow contract', () => {
  it('runs coverage threshold updates on schedule and opens a PR instead of mutating local commits', () => {
    const workflow = readFileSync('.github/workflows/coverage-thresholds.yml', 'utf8').replaceAll(
      '\r\n',
      '\n'
    )
    expect(workflow).toContain('schedule:')
    expect(workflow).toContain('workflow_dispatch:')
    expect(workflow).toContain('bun run test:coverage')
    expect(workflow).toContain('bun run coverage:ratchet')
    expect(workflow).toContain('bun run test:electron:coverage')
    expect(workflow).toContain('bun run coverage:ratchet:electron')
    expect(workflow).toContain('pull-requests: write')
    expect(workflow).toContain('chore/weekly-coverage-thresholds')
  })
})

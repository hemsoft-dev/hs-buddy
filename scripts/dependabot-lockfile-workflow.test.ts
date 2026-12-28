import { existsSync, readdirSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

const normalizeLineEndings = (text: string): string => text.replaceAll('\r\n', '\n')

const readRepositoryText = (path: string): string =>
  normalizeLineEndings(readFileSync(resolve(process.cwd(), path), 'utf8'))

const ciWorkflow = readRepositoryText('.github/workflows/ci.yml')
const dependabotConfig = readRepositoryText('.github/dependabot.yml')
const enableWorkflowScript = readRepositoryText('scripts/admin/enable-workflow.ps1')
const packageJson = JSON.parse(readFileSync(resolve(process.cwd(), 'package.json'), 'utf8')) as {
  scripts: Record<string, string>
}
const convexConfig = readRepositoryText('vitest.convex.config.ts')
const convexJob = ciWorkflow.slice(
  ciWorkflow.indexOf('\n  test-convex:\n'),
  ciWorkflow.indexOf('\n  test-e2e:\n')
)

describe('workflow text normalization', () => {
  it.each([
    ['LF', '\n'],
    ['CRLF', '\r\n'],
  ])('normalizes %s text before section assertions', (_label, lineEnding) => {
    const fixture = ['jobs:', '  read-only:', '  write-only:'].join(lineEnding)
    const normalized = normalizeLineEndings(fixture)

    expect(normalized).toContain('\n  read-only:\n')
    expect(normalized).toContain('\n  write-only:')
  })
})

describe('Dependabot lockfile workflow retirement', () => {
  it('retires dependabot-lockfile.yml and forbids pull_request_target in workflows', () => {
    const workflowsDir = resolve(process.cwd(), '.github/workflows')
    expect(existsSync(resolve(workflowsDir, 'dependabot-lockfile.yml'))).toBe(false)

    const workflowFiles = readdirSync(workflowsDir).filter(
      name => name.endsWith('.yml') && !name.endsWith('.lock.yml')
    )
    expect(workflowFiles.length).toBeGreaterThan(0)
    for (const file of workflowFiles) {
      const content = readRepositoryText(`.github/workflows/${file}`)
      expect(content, `${file} must not use pull_request_target`).not.toMatch(
        /^\s*pull_request_target\s*:/m
      )
    }
  })

  it('uses native Dependabot Bun lockfile updates and removes legacy admin allowlist entries', () => {
    expect(dependabotConfig).toContain('package-ecosystem: bun')
    expect(enableWorkflowScript).not.toContain('dependabot-lockfile.yml')
    expect(enableWorkflowScript).not.toContain('Dependabot Lockfile Fix')
  })

  it('keeps coverage-gated Convex validation in CI', () => {
    expect(ciWorkflow).toContain('  workflow_dispatch:')
    expect(convexJob).toContain('run: bun run test:convex:coverage')
    expect(packageJson.scripts['test:convex:coverage']).toContain('--coverage')
    for (const metric of ['statements', 'branches', 'functions', 'lines']) {
      expect(convexConfig).toContain(`${metric}: 90`)
    }
  })
})

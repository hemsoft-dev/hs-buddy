import { spawnSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { codeqlMatrix } from './codeql-scope'

describe('CodeQL language selection', () => {
  it('scans the four production-relevant languages consistently without Swift test helpers', () => {
    expect(codeqlMatrix()).toEqual([
      { language: 'actions', runner: 'ubuntu-latest', build_mode: 'none' },
      { language: 'javascript-typescript', runner: 'ubuntu-latest', build_mode: 'none' },
      { language: 'python', runner: 'ubuntu-latest', build_mode: 'none' },
      { language: 'rust', runner: 'ubuntu-latest', build_mode: 'none' },
    ])
  })
})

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

  it('writes the four-language matrix JSON to GITHUB_OUTPUT', () => {
    const directory = mkdtempSync(join(tmpdir(), 'codeql-scope-'))
    const outputPath = join(directory, 'output.txt')
    try {
      const result = spawnSync('bun', [resolve('scripts/codeql-scope.ts')], {
        cwd: directory,
        encoding: 'utf8',
        env: {
          ...process.env,
          GITHUB_EVENT_NAME: 'pull_request',
          GITHUB_OUTPUT: outputPath,
          GITHUB_STEP_SUMMARY: join(directory, 'summary.md'),
        },
      })
      expect(result.status, result.stderr).toBe(0)
      const output = readFileSync(outputPath, 'utf8')
      expect(output).toContain('"actions"')
      expect(output).toContain('"javascript-typescript"')
      expect(output).toContain('"python"')
      expect(output).toContain('"rust"')
      expect(output).not.toContain('"swift"')
    } finally {
      rmSync(directory, { recursive: true })
    }
  })
})

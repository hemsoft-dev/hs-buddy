import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

const workflow = readFileSync('.github/workflows/benchmarks.yml', 'utf8').replaceAll('\r\n', '\n')
const ci = readFileSync('.github/workflows/ci.yml', 'utf8').replaceAll('\r\n', '\n')
const guide = readFileSync('docs/BENCHMARK-CI.md', 'utf8')

const sampleJob = workflow.slice(
  workflow.indexOf('\n  benchmark-samples:\n'),
  workflow.indexOf('\n  benchmarks:\n')
)

describe('Benchmarks workflow', () => {
  it('documents the enforced per-round sampling timeout consistently', () => {
    const enforced = sampleJob.match(/^ {4}timeout-minutes: (\d+)\s*$/m)?.[1]
    const documented = guide.match(/Each sampling round has a \*\*(\d+)-minute timeout\*\*/)?.[1]
    const rationale = guide.match(/The\s+(\d+)-minute per-round budget/)?.[1]
    expect(enforced).toBeDefined()
    expect(documented).toBeDefined()
    expect(rationale).toBeDefined()
    expect(Number(enforced)).toBeGreaterThan(0)
    expect(documented).toBe(enforced)
    expect(rationale).toBe(enforced)
  })

  it('runs through CI on pull requests and main, plus standalone manual dispatch', () => {
    expect(workflow).toContain('  workflow_call:')
    expect(workflow).toContain('  workflow_dispatch:')
    expect(ci).toContain('  pull_request:')
    expect(ci).toMatch(/push:\n {4}branches: \[main\]/)
    expect(ci).toContain('uses: ./.github/workflows/benchmarks.yml')
    const dependencies = ci
      .split('  ci-complete:')[1]
      .match(/needs:\s*\[([^\]]+)\]/)?.[1]
      .split(',')
      .map(value => value.trim())
    expect(dependencies).toContain('benchmarks')
  })

  it('classifies every PR before optional expensive steps and records skip evidence', () => {
    expect(workflow).toContain('actions: read')
    expect(workflow).toContain('Resolve last qualified main baseline')
    expect(workflow).toContain('BENCH_BASELINE_SHA: ${{ steps.main-baseline.outputs.sha }}')
    expect(workflow).toContain('run: bun scripts/bench-policy.ts')
    expect(workflow).toContain("if: needs.policy.outputs.mode != 'skip'")
    expect(workflow).toContain('bench-policy.json')
    expect(workflow).toContain(
      'tee "$GITHUB_WORKSPACE/bench-summary.md" | tee -a "$GITHUB_STEP_SUMMARY"'
    )
    expect(workflow).toContain('if: always()')
    expect(workflow).not.toContain('paths-ignore:')
    expect(workflow).not.toContain('continue-on-error:')
  })

  it('parallelizes three interleaved rounds with paired same-runner baseline and candidate', () => {
    expect(sampleJob).toContain('fail-fast: false')
    expect(sampleJob).toContain('round: [1, 2, 3]')
    expect(sampleJob).toContain('order="baseline candidate"')
    expect(sampleJob).toContain('order="candidate baseline"')
    expect(sampleJob).toContain(
      'bun "$GITHUB_WORKSPACE/scripts/bench-json.ts" --directory "$directory" --output "$output"'
    )
    expect(sampleJob).toContain('timeout-minutes: 20')
    expect(workflow).toContain('pattern: bench-samples-round-*')
    expect(workflow).toContain('run: bun scripts/bench-qualify.ts')
  })
})

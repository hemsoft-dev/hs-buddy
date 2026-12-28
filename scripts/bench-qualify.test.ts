import { spawnSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import {
  CI_REGRESSION_THRESHOLD,
  CI_SAMPLE_COUNT,
  PROCESS_SPEED_SPREAD,
  qualifyBenchmarks,
} from './bench-qualify'
import type { BenchmarkOutput, BenchmarkResult } from './bench-compare'

function samples(rates: number[], rme = 1): BenchmarkOutput[] {
  return rates.map(hz => ({
    files: [
      {
        filepath: 'src/example.bench.ts',
        groups: [
          {
            fullName: 'src/example.bench.ts > suite',
            benchmarks: [
              {
                id: '0',
                name: 'operation',
                hz,
                rme,
                rank: 1,
                mean: 1 / hz,
                min: 1 / hz,
                max: 1 / hz,
                p75: 1 / hz,
                p99: 1 / hz,
                p995: 1 / hz,
                p999: 1 / hz,
                sampleCount: 1000,
                median: 1 / hz,
              } satisfies BenchmarkResult,
            ],
          },
        ],
      },
    ],
  }))
}

describe('pre-merge benchmark qualification', () => {
  it.each([
    ['enforce', 100, ['Runtime changed'], 0, false],
    ['enforce', 50, ['Runtime changed'], 1, false],
    ['advisory', 50, ['Benchmark definition changed'], 0, false],
    ['advisory', 50, [], 1, false],
    ['advisory', 50, ['Benchmark identities changed'], 0, true],
    ['enforce', 50, ['Runtime changed'], 1, true],
  ])('CLI policy %s with throughput %s exits correctly', (mode, hz, reasons, expected, renamed) => {
    const directory = mkdtempSync(join(tmpdir(), 'bench-gate-test-'))
    try {
      for (const [prefix, runs] of [
        ['bench-baseline', samples([100, 100, 100])],
        ['bench-results', samples([hz, hz, hz])],
      ] as const) {
        if (prefix === 'bench-results' && renamed) {
          for (const run of runs) run.files[0].groups[0].benchmarks[0].name = 'new identity'
        }
        runs.forEach((run, index) =>
          writeFileSync(join(directory, `${prefix}-run-${index + 1}.json`), JSON.stringify(run))
        )
      }
      writeFileSync(join(directory, 'bench-policy.json'), JSON.stringify({ mode, reasons }))
      const summaryPath = join(directory, 'step-summary.md')
      const result = spawnSync('bun', [resolve('scripts/bench-qualify.ts')], {
        cwd: directory,
        encoding: 'utf8',
        env: { ...process.env, GITHUB_STEP_SUMMARY: summaryPath },
      })
      expect(result.status, result.stderr).toBe(expected)
      expect(readFileSync(summaryPath, 'utf8')).toBe(
        readFileSync(join(directory, 'bench-summary.md'), 'utf8')
      )
    } finally {
      rmSync(directory, { recursive: true })
    }
  })
})

describe('benchmark sample decisions', () => {
  it('keeps three-run medians and the maintained 20 percent threshold', () => {
    expect(CI_SAMPLE_COUNT).toBe(3)
    expect(CI_REGRESSION_THRESHOLD).toBe(20)
    expect(PROCESS_SPEED_SPREAD).toBe(1.5)
    const { result } = qualifyBenchmarks(samples([100, 100, 1000]), samples([99, 99, 1]))
    expect(result.passed).toBe(true)
    expect(result.entries[0].changePercent).toBe(-1)
  })
  it('rejects a controlled slowdown before merge', () => {
    expect(qualifyBenchmarks(samples([100, 101, 99]), samples([50, 51, 49])).result.passed).toBe(
      false
    )
  })
  it('cancels runner-to-runner speed differences via per-round paired ratios', () => {
    // Three parallel runners with up to ~1.4x speed spread plus one noisy candidate sample:
    // unpaired medians would compare 800k vs 605k (-24%), while paired ratios are -0.3%, -1.2%, -42.4%.
    const noisy = qualifyBenchmarks(
      samples([607_000, 850_000, 800_000]),
      samples([605_000, 840_000, 461_000])
    ).result
    expect(noisy.passed).toBe(true)
    expect(noisy.entries[0].changePercent).toBeCloseTo((840_000 / 850_000 - 1) * 100, 4)

    // Wide 1.8x speed difference across runners with identical code passes.
    const varied = qualifyBenchmarks(
      samples([500_000, 900_000, 750_000]),
      samples([495_000, 895_000, 745_000])
    ).result
    expect(varied.passed).toBe(true)

    // Wide 1.8x speed difference across runners with a real -25% slowdown still fails.
    const regressed = qualifyBenchmarks(
      samples([500_000, 900_000, 750_000]),
      samples([375_000, 675_000, 562_500])
    ).result
    expect(regressed.passed).toBe(false)
    expect(regressed.entries[0].changePercent).toBeCloseTo(-25, 4)
  })
  it('requires both a threshold crossing and nonoverlapping uncertainty bounds', () => {
    expect(qualifyBenchmarks(samples([100, 100, 100]), samples([80, 80, 80])).result.passed).toBe(
      true
    )
    expect(qualifyBenchmarks(samples([100, 100, 100]), samples([79, 79, 79])).result.passed).toBe(
      false
    )
    expect(
      qualifyBenchmarks(samples([100, 100, 100], 30), samples([79, 79, 79], 30)).result.passed
    ).toBe(true)
  })
  it.each([0, 1, 2, 4])('rejects %s samples', count => {
    expect(() =>
      qualifyBenchmarks(samples(Array.from({ length: count }, () => 100)), samples([100, 100, 100]))
    ).toThrow('Expected 3')
  })
  it.each([0, -1, NaN, Infinity])('rejects invalid throughput %s', hz => {
    expect(() => qualifyBenchmarks(samples([100, 100, 100]), samples([hz, hz, hz]))).toThrow(
      'invalid'
    )
  })
  it.each([100, 150, Infinity])('rejects unusable relative error %s on either revision', rme => {
    expect(() => qualifyBenchmarks(samples([100, 100, 100], rme), samples([50, 50, 50]))).toThrow(
      'invalid'
    )
    expect(() => qualifyBenchmarks(samples([100, 100, 100]), samples([50, 50, 50], rme))).toThrow(
      'invalid'
    )
  })
  it('rejects empty, mismatched, and malformed evidence', () => {
    expect(() =>
      qualifyBenchmarks([{ files: [] }, { files: [] }, { files: [] }], samples([100, 100, 100]))
    ).toThrow('Missing')
    const runs = samples([100, 100, 100])
    runs[1].files[0].groups[0].benchmarks[0].name = 'different'
    expect(() => qualifyBenchmarks(runs, samples([100, 100, 100]))).toThrow(/missing|unexpected/)
    expect(() =>
      qualifyBenchmarks(samples([100, 100, 100]), samples([100, 100, 100], NaN))
    ).toThrow('invalid')
  })
})

describe('process-speed noise', () => {
  it('tolerates processes that settle at different speeds', () => {
    // Observed in CI run 37923876615 on identical code: the baseline median
    // landed on the faster speed and reported a -20.7% change.
    const { result } = qualifyBenchmarks(
      samples([711, 544, 758], 1.7),
      samples([555, 565, 564], 1.7)
    )
    expect(result.entries[0].changePercent).toBeLessThan(-20)
    expect(result.passed).toBe(true)
  })
  it.each([
    ['uniformly', [561.69, 429.76, 598.82]],
    ['across process speeds', [430, 569, 430]],
  ])('rejects slowdowns that shift every sample %s', (_, rates) => {
    expect(
      qualifyBenchmarks(samples([711, 544, 758], 1.7), samples(rates, 1.7)).result.passed
    ).toBe(false)
  })
  it.each([
    ['fast candidate', [100, 100, 100], [50, 50, 100]],
    ['extreme fast candidate', [100, 100, 100], [50, 50, 1000]],
    ['extreme slow baseline', [100, 100, 1], [50, 50, 50]],
    ['fast candidate and slow baseline', [100, 100, 66.7], [62, 62, 93]],
    ['bounded fast candidate', [100, 100, 100], [70, 70, 105]],
  ])('does not let one %s sample hide a slowdown', (_, baseRates, candidateRates) => {
    expect(qualifyBenchmarks(samples(baseRates), samples(candidateRates)).result.passed).toBe(false)
  })
  it('never passes a majority of candidate samples beyond the slowest baseline sample', () => {
    const rates = [40, 55, 70, 80, 90, 100, 110]
    const masked: string[] = []
    for (const base of rates.flatMap(a => rates.flatMap(b => rates.map(c => [a, b, c]))))
      for (const candidate of rates.flatMap(a => rates.flatMap(b => rates.map(c => [a, b, c])))) {
        const floor = 0.8 * Math.min(...base)
        if (candidate.filter(rate => rate < floor).length < 2) continue
        if (qualifyBenchmarks(samples(base), samples(candidate)).result.passed)
          masked.push(`${base} -> ${candidate}`)
      }
    expect(masked).toEqual([])
  })
})

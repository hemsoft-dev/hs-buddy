import { appendFileSync, readFileSync, writeFileSync } from 'node:fs'
import {
  compareBenchmarks,
  formatResults,
  isValidBenchOutput,
  normalizeBenchOutput,
  parseBenchOutput,
  type BenchmarkOutput,
} from './bench-compare'
import { buildMedianBenchmarkOutput } from './bench-median'

export const CI_SAMPLE_COUNT = 3
export const CI_REGRESSION_THRESHOLD = 20

function validateSamples(runs: BenchmarkOutput[]) {
  if (runs.length !== CI_SAMPLE_COUNT)
    throw new Error(`Expected ${CI_SAMPLE_COUNT} benchmark samples per revision`)
  for (const run of runs) {
    if (!isValidBenchOutput(run)) throw new Error('Invalid benchmark output')
    const values = [...parseBenchOutput(run).values()]
    if (
      !values.length ||
      values.some(
        value =>
          !Number.isFinite(value.hz) ||
          value.hz <= 0 ||
          !Number.isFinite(value.rme) ||
          value.rme < 0 ||
          value.rme >= 100
      )
    )
      throw new Error('Missing or invalid benchmark measurements')
  }
}

// Widest spread between process speeds still treated as noise. CI has measured
// one benchmark at about 540 and about 720 ops/s per process on identical code.
export const PROCESS_SPEED_SPREAD = 1.5

type SampleSet = ReturnType<typeof parseBenchOutput>[]

// Geometric mean of samples that stay within the process-speed spread. A wider
// spread means an outlier, so the median alone decides.
function processSpeedMean(samples: SampleSet, key: string): number | undefined {
  const rates = samples.map(sample => sample.get(key)!.hz)
  if (Math.max(...rates) > Math.min(...rates) * PROCESS_SPEED_SPREAD) return undefined
  return Math.exp(rates.reduce((sum, rate) => sum + Math.log(rate), 0) / rates.length)
}

function medianOfThree(values: number[]): number {
  const sorted = [...values].sort((a, b) => a - b)
  return sorted[1]
}

export function qualifyBenchmarks(baseRuns: BenchmarkOutput[], candidateRuns: BenchmarkOutput[]) {
  validateSamples(baseRuns)
  validateSamples(candidateRuns)
  const baseline = buildMedianBenchmarkOutput(baseRuns)
  const candidate = buildMedianBenchmarkOutput(candidateRuns)
  const result = compareBenchmarks(baseline, candidate, CI_REGRESSION_THRESHOLD)
  // Within each round, baseline and candidate run back-to-back on the same runner,
  // while different rounds can land on runners with different CPU speeds. Qualify
  // on per-round paired ratios so runner-to-runner speed variance cancels out, and
  // retain the bimodal process-speed noise check for same-runner speed shifts.
  const baseSamples = baseRuns.map(run => parseBenchOutput(run))
  const candidateSamples = candidateRuns.map(run => parseBenchOutput(run))
  for (const entry of result.entries) {
    const pairedChanges = baseSamples.map((baseSample, index) => {
      const b = baseSample.get(entry.key)!
      const c = candidateSamples[index].get(entry.key)!
      return ((c.hz - b.hz) / b.hz) * 100
    })
    const pairedUpperRatios = baseSamples.map((baseSample, index) => {
      const b = baseSample.get(entry.key)!
      const c = candidateSamples[index].get(entry.key)!
      const bLower = b.hz / (1 + b.rme / 100)
      const cUpper = c.hz / (1 - c.rme / 100)
      return cUpper / bLower
    })
    entry.changePercent = medianOfThree(pairedChanges)
    const medianUpperRatio = medianOfThree(pairedUpperRatios)

    const candidateUpper = entry.currentHz / (1 - entry.rme / 100)
    const slowestBaselineLower = Math.min(
      ...baseSamples.map(sample => {
        const { hz, rme } = sample.get(entry.key)!
        return hz / (1 + rme / 100)
      })
    )
    const baseMean = processSpeedMean(baseSamples, entry.key)
    const candidateMean = processSpeedMean(candidateSamples, entry.key)
    const processSpeedNoise =
      candidateUpper >= slowestBaselineLower &&
      baseMean !== undefined &&
      candidateMean !== undefined &&
      (candidateMean / baseMean - 1) * 100 >= -CI_REGRESSION_THRESHOLD
    entry.passed =
      entry.changePercent >= -CI_REGRESSION_THRESHOLD || medianUpperRatio >= 1 || processSpeedNoise
  }
  result.passed = result.entries.every(entry => entry.passed)
  return { baseline, candidate, result }
}

if (import.meta.main) {
  try {
    const load = (prefix: string) =>
      Array.from({ length: CI_SAMPLE_COUNT }, (_, index) => {
        const path = `${prefix}-run-${index + 1}.json`
        const output = normalizeBenchOutput(JSON.parse(readFileSync(path, 'utf8')))
        if (!output) throw new Error(`Invalid benchmark output: ${path}`)
        return output
      })
    const { baseline, candidate, result } = qualifyBenchmarks(
      load('bench-baseline'),
      load('bench-results')
    )
    writeFileSync('bench-baseline.json', JSON.stringify(baseline, null, 2) + '\n')
    writeFileSync('bench-results.json', JSON.stringify(candidate, null, 2) + '\n')
    const policy = JSON.parse(readFileSync('bench-policy.json', 'utf8')) as {
      mode: string
      reasons: string[]
    }
    if (!['enforce', 'advisory'].includes(policy.mode)) throw new Error('Invalid comparison policy')
    if (
      !Array.isArray(policy.reasons) ||
      !policy.reasons.length ||
      policy.reasons.some(reason => typeof reason !== 'string' || !reason.trim())
    )
      throw new Error('Missing comparison policy reason')
    if (
      policy.mode === 'enforce' &&
      (result.newBenchmarks.length || result.removedBenchmarks.length)
    )
      throw new Error('Benchmark set changed without an advisory harness policy')
    const comparison = result.entries.length
      ? formatResults(result)
      : `## Benchmark comparison unavailable\n\nNo matching benchmark identities; ${result.newBenchmarks.length} new and ${result.removedBenchmarks.length} removed. Both measured revisions are retained for this advisory run.`
    const summary = `${comparison}\n\nDecision uses ${CI_SAMPLE_COUNT}-round paired same-runner median ratios, a >${CI_REGRESSION_THRESHOLD}% throughput drop, and nonoverlapping reported uncertainty bounds. A drop counts as process-speed noise only when the baseline produced the candidate's median speed, every sample stays within a ${PROCESS_SPEED_SPREAD}x spread, and the geometric means stay within the threshold.\n\nGate: ${policy.mode}. ${policy.reasons.join('; ')}\n`
    console.log(summary)
    writeFileSync('bench-summary.md', summary)
    if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, summary)
    if (!result.passed && policy.mode === 'enforce') process.exitCode = 1
  } catch (error: unknown) {
    const summary = `Benchmark qualification failed: ${error instanceof Error ? error.message : String(error)}\n`
    console.error(summary)
    writeFileSync('bench-summary.md', summary)
    if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, summary)
    process.exitCode = 1
  }
}

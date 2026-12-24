import { execFileSync } from 'node:child_process'
import { appendFileSync, readFileSync, writeFileSync } from 'node:fs'
import { isDeepStrictEqual } from 'node:util'

type Package = Record<string, unknown>
export interface BenchmarkPolicy {
  mode: 'skip' | 'enforce' | 'advisory'
  reasons: string[]
}

const dependencyFields = [
  'dependencies',
  'devDependencies',
  'optionalDependencies',
  'peerDependencies',
  'overrides',
]
const harnessPackages = [
  'vitest',
  'vite',
  '@vitejs/plugin-react',
  'happy-dom',
  '@vitest/coverage-v8',
]

function harnessPackage(pkg: Package, name: string): unknown[] {
  return dependencyFields.map(field => (pkg[field] as Package | undefined)?.[name])
}

function benchmarkScripts(pkg: Package): unknown {
  return Object.fromEntries(
    Object.entries((pkg.scripts ?? {}) as Package).filter(([name]) => name.startsWith('bench'))
  )
}

function advisoryReasons(files: string[], before: Package, after: Package): string[] {
  const reasons = files
    .filter(file =>
      /(?:\.bench\.[cm]?[jt]sx?$|^scripts\/bench.*\.ts$|^vitest.*config\.|^vite\.config\.|^tsconfig[^/]*\.json$|^bunfig\.toml$|^src\/test\/setup\.ts$|^\.github\/workflows\/benchmarks\.yml$|^\.github\/actions\/setup-bun\/|^\.(?:bun|node)-version$)/.test(
        file
      )
    )
    .map(file => `Benchmark harness or toolchain changed: ${file}`)
  for (const name of harnessPackages) {
    if (!isDeepStrictEqual(harnessPackage(before, name), harnessPackage(after, name)))
      reasons.push(`Benchmark toolchain dependency changed: ${name}`)
  }
  for (const field of ['engines', 'packageManager']) {
    if (!isDeepStrictEqual(before[field], after[field]))
      reasons.push(`Package toolchain configuration changed: ${field}`)
  }
  if (!isDeepStrictEqual(benchmarkScripts(before), benchmarkScripts(after)))
    reasons.push('Benchmark package scripts changed')
  return reasons
}

export function benchmarkPolicy(
  files: string[],
  before: Package,
  after: Package,
  event: string,
  fullQual = false
): BenchmarkPolicy {
  const reasons = advisoryReasons(files, before, after)
  if (reasons.length) return { mode: 'advisory', reasons }
  const dependenciesChanged = dependencyFields.some(
    field => !isDeepStrictEqual(before[field], after[field])
  )
  const runtimeChanged = files.some(
    file =>
      file === 'bun.lock' ||
      file === '.github/workflows/ci.yml' ||
      (/^(src|electron|convex|shared|perf)\//.test(file) &&
        !/(?:\.(test|spec)\.[jt]sx?$|\.md$)/.test(file) &&
        !/^src\/test\//.test(file))
  )
  if (dependenciesChanged || runtimeChanged || fullQual || event !== 'pull_request')
    return { mode: 'enforce', reasons: ['Compare base and candidate on the same runner'] }
  return { mode: 'skip', reasons: ['No benchmarked runtime, dependency, or harness changes'] }
}

function git(...args: string[]): string {
  return execFileSync('git', args, { encoding: 'utf8' }).trim()
}

const HEX_SHA_PATTERN = /^[0-9a-f]{40}$/

function isAncestor(ancestor: string, descendant: string): boolean {
  try {
    execFileSync('git', ['merge-base', '--is-ancestor', ancestor, descendant], {
      stdio: 'ignore',
    })
    return true
  } catch (_: unknown) {
    return false
  }
}

function validEnvBaseline(
  envBaselineSha: string | undefined,
  headSha: string,
  ancestorCheck: (ancestor: string, descendant: string) => boolean
): string | undefined {
  const candidate = envBaselineSha?.trim()
  if (!candidate || !HEX_SHA_PATTERN.test(candidate) || candidate === headSha) return undefined
  return ancestorCheck(candidate, headSha) ? candidate : undefined
}

function validEventBefore(before: string | undefined): string | undefined {
  if (!before || !HEX_SHA_PATTERN.test(before) || /^0+$/.test(before)) return undefined
  return before
}

function resolveEventBase(
  eventName: string,
  event: { pull_request?: { base?: { sha?: string } }; merge_group?: { base_sha?: string } }
): string | undefined {
  if (eventName === 'pull_request') {
    const prBase = event.pull_request?.base?.sha
    if (!prBase) throw new Error('Missing pull request baseline context')
    return prBase
  }
  return eventName === 'merge_group' ? event.merge_group?.base_sha : undefined
}

export function resolveBaselineSha(options: {
  eventName: string
  event: {
    pull_request?: { base?: { sha?: string } }
    merge_group?: { base_sha?: string }
    before?: string
  }
  envBaselineSha?: string
  headSha: string
  parentSha?: string
  isAncestorFn?: (ancestor: string, descendant: string) => boolean
}): string {
  const { eventName, event, envBaselineSha, headSha, parentSha } = options
  const eventBase = resolveEventBase(eventName, event)
  if (eventBase) return eventBase
  const envBase = validEnvBaseline(envBaselineSha, headSha, options.isAncestorFn ?? isAncestor)
  return envBase ?? validEventBefore(event.before) ?? parentSha ?? headSha
}

if (import.meta.main) {
  const event = JSON.parse(readFileSync(process.env.GITHUB_EVENT_PATH!, 'utf8'))
  const eventName = process.env.GITHUB_EVENT_NAME ?? ''
  const headSha = git('rev-parse', 'HEAD')
  const parentSha = git('rev-list', '--parents', '-n', '1', 'HEAD').split(' ')[1]
  const base = resolveBaselineSha({
    eventName,
    event,
    envBaselineSha: process.env.BENCH_BASELINE_SHA,
    headSha,
    parentSha,
  })
  if (!/^[0-9a-f]{40}$/.test(base)) throw new Error('Invalid benchmark baseline SHA')
  const files = git('diff', '--no-renames', '--name-only', '-z', base, 'HEAD')
    .split('\0')
    .filter(Boolean)
  const policy = benchmarkPolicy(
    files,
    JSON.parse(git('show', `${base}:package.json`)),
    JSON.parse(readFileSync('package.json', 'utf8')),
    eventName,
    process.env.BENCH_FULL_QUAL === 'true'
  )
  if (base === headSha) {
    policy.mode = 'advisory'
    policy.reasons = ['No earlier revision; initial trend measurements only']
  }
  writeFileSync(
    'bench-policy.json',
    JSON.stringify({ ...policy, base, candidate: headSha }, null, 2) + '\n'
  )
  const summary = `## Benchmark gate: ${policy.mode}\n\n${policy.reasons.map(reason => `- ${reason}`).join('\n')}\n\nBase: ${base}\n\nCandidate: ${headSha}\n`
  console.log(summary)
  appendFileSync(process.env.GITHUB_STEP_SUMMARY!, summary)
  appendFileSync(process.env.GITHUB_OUTPUT!, `mode=${policy.mode}\nbase=${base}\n`)
}

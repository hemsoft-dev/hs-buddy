import { execFileSync } from 'node:child_process'
import { appendFileSync, readFileSync, writeFileSync } from 'node:fs'

type ScopeAction = 'run' | 'skip'

interface ScopeChange {
  path: string
  before?: string
  after?: string
}

interface ScopeDecision {
  tier: 'full' | 'pr'
  benchmarks: ScopeAction
  electronMemory: ScopeAction
  packageSmoke: ScopeAction
  packageSmokeMacos: ScopeAction
  rustSource: ScopeAction
  smokeGuards: ScopeAction
  rustCheck: ScopeAction
  reasons: string[]
}

const NON_ELECTRON_PACKAGE_PATTERNS: RegExp[] = [
  /^(docs|e2e|rust|scripts\/native-smoke|\.agents|\.husky)\//,
  /^(README|CHANGELOG|CONTRIBUTING|AGENTS)\.md$/,
  /^playwright\.config\.ts$/,
  /^Package\.swift$/,
  /^\.github\/workflows\/(rust-check|native-os-qualify|native-windows|native-linux|native-macos-arm|native-nightly|native-performance-os|main-health|release-windows-gpui|dependabot-lockfile|security|codeql|coverage-thresholds)\.yml$/,
  /^scripts\/main-health\.ts$/,
  /^scripts\/.*\.(test|spec)\.[jt]sx?$/,
  /^(src|electron|convex|shared)\/.*\.(test|spec)\.[jt]sx?$/,
]

const RUST_SOURCE_PATTERNS: RegExp[] = [
  /^rust\//,
  /^scripts\/ralph-loops\//,
  /^perf\/matching-fixture\.json$/,
  /^public\/icon\.ico$/,
  /^\.github\/workflows\/rust-check\.yml$/,
]

const SMOKE_GUARD_PATTERNS: RegExp[] = [
  /^rust\//,
  /^scripts\/native-smoke\//,
  /^scripts\/package-native/,
  /^scripts\/native-binary\.mjs$/,
  /^scripts\/lib\/bounded-apt\.sh$/,
  /^perf\/.*\.py$/,
  /^Package\.swift$/,
  /^public\/icon-512\.png$/,
  /^public\/icon\.ico$/,
  /^LICENSE$/,
  /^\.github\/workflows\/(rust-check|native-os-qualify|native-windows|native-linux|native-macos-arm|native-nightly|native-performance-os)\.yml$/,
]

const RUST_WORKFLOW_OWNED_EVENTS = new Set(['push'])

function isVersionOnlyPackageChange(change: ScopeChange): boolean {
  if (change.path !== 'package.json' || !change.before || !change.after) return false
  const before = JSON.parse(change.before) as Record<string, unknown>
  const after = JSON.parse(change.after) as Record<string, unknown>
  delete before.version
  delete after.version
  return JSON.stringify(before) === JSON.stringify(after)
}

function cannotAffectElectronPackage(change: ScopeChange): boolean {
  if (NON_ELECTRON_PACKAGE_PATTERNS.some(pattern => pattern.test(change.path))) return true
  return isVersionOnlyPackageChange(change)
}

function isPackageVersionChanged(change: ScopeChange): boolean {
  if (change.path !== 'package.json') return false
  if (!change.before || !change.after) return true
  const before = JSON.parse(change.before) as Record<string, unknown>
  const after = JSON.parse(change.after) as Record<string, unknown>
  return before.version !== after.version
}

function matchesAny(changes: ScopeChange[], patterns: RegExp[]): boolean {
  return changes.length === 0 || changes.some(change => patterns.some(p => p.test(change.path)))
}

function needsRustSource(changes: ScopeChange[]): boolean {
  return matchesAny(changes, RUST_SOURCE_PATTERNS) || changes.some(isPackageVersionChanged)
}

function fullTierDecision(rustAction: ScopeAction, reason: string): ScopeDecision {
  return {
    tier: 'full',
    benchmarks: 'run',
    electronMemory: 'run',
    packageSmoke: 'run',
    packageSmokeMacos: 'run',
    rustSource: rustAction,
    smokeGuards: rustAction,
    rustCheck: rustAction,
    reasons: [reason],
  }
}

function prTierDecision(changes: ScopeChange[]): ScopeDecision {
  const packageRelevant =
    changes.length === 0 || changes.some(change => !cannotAffectElectronPackage(change))
  const rustSource: ScopeAction = needsRustSource(changes) ? 'run' : 'skip'
  const smokeGuards: ScopeAction = matchesAny(changes, SMOKE_GUARD_PATTERNS) ? 'run' : 'skip'
  const rustCheck: ScopeAction = rustSource === 'run' || smokeGuards === 'run' ? 'run' : 'skip'
  return {
    tier: 'pr',
    benchmarks: 'skip',
    electronMemory: 'skip',
    packageSmoke: packageRelevant ? 'run' : 'skip',
    packageSmokeMacos: 'skip',
    rustSource,
    smokeGuards,
    rustCheck,
    reasons: [
      'Regular PR tier defers benchmarks, Electron memory sampling, and macOS packaging to main/nightly/release.',
      packageRelevant
        ? 'Packaging or runtime inputs changed (or empty diff); running Linux and Windows package-smoke.'
        : 'Only non-Electron paths changed; skipping package-smoke.',
      rustCheck === 'run'
        ? `Native inputs changed (rustSource=${rustSource}, smokeGuards=${smokeGuards}); gating PR via rust-check.`
        : 'No Rust or native-smoke inputs changed; skipping rust-check.',
    ],
  }
}

export function scopePolicy(
  eventName: string,
  labels: string[],
  changes: ScopeChange[]
): ScopeDecision {
  if (eventName !== 'pull_request') {
    const rustOwnedElsewhere = RUST_WORKFLOW_OWNED_EVENTS.has(eventName)
    return fullTierDecision(
      rustOwnedElsewhere ? 'skip' : 'run',
      rustOwnedElsewhere
        ? 'Full Electron qualification required; native OS workflows own push-to-main native qualification.'
        : 'Full qualification required for schedule, manual dispatch, merge group, or unknown event, including Rust checks.'
    )
  }
  if (labels.includes('full-qual')) {
    return fullTierDecision(
      'run',
      'PR carries full-qual label; running full qualification suite including Rust checks.'
    )
  }
  return prTierDecision(changes)
}

export function scopePolicyMap(decision: ScopeDecision): Record<string, ScopeAction> {
  return {
    benchmarks: decision.benchmarks,
    'test-electron-memory': decision.electronMemory,
    'package-smoke': decision.packageSmoke,
    'package-smoke-macos': decision.packageSmokeMacos,
    'rust-check': decision.rustCheck,
  }
}

function git(...args: string[]): string {
  return execFileSync('git', args, { encoding: 'utf8' })
}

function readChanges(base: string, head: string): ScopeChange[] {
  const mergeBase = git('merge-base', base, head).trim()
  // Disabling rename detection includes both old and new paths so moving a
  // runtime file into a skipped directory cannot hide its deletion.
  return git('diff', '--no-renames', '--name-only', '-z', mergeBase, head)
    .split('\0')
    .filter(Boolean)
    .map(file => {
      if (file !== 'package.json') return { path: file }
      return {
        path: file,
        before: git('show', `${mergeBase}:package.json`),
        after: git('show', `${head}:package.json`),
      }
    })
}

if (import.meta.main) {
  const eventName = process.env.GITHUB_EVENT_NAME ?? ''
  const event = JSON.parse(readFileSync(process.env.GITHUB_EVENT_PATH!, 'utf8')) as {
    pull_request?: {
      base: { sha: string }
      head: { sha: string }
      labels?: Array<{ name?: string }>
    }
  }
  const pr = event.pull_request
  if (eventName === 'pull_request' && !pr) throw new Error('Missing pull request context')
  const eventLabels = (pr?.labels ?? [])
    .map(label => label.name)
    .filter((name): name is string => Boolean(name))
  const labels =
    process.env.LIVE_PR_LABELS_FETCHED === 'true'
      ? (process.env.LIVE_PR_LABELS ?? '')
          .split(/\r?\n/)
          .map(name => name.trim())
          .filter(Boolean)
      : eventLabels
  const changes = pr ? readChanges(pr.base.sha, pr.head.sha) : []
  const decision = scopePolicy(eventName, labels, changes)
  const policyJson = JSON.stringify(scopePolicyMap(decision))

  writeFileSync(
    'ci-scope.json',
    JSON.stringify({ ...decision, policy: scopePolicyMap(decision) }, null, 2) + '\n'
  )
  appendFileSync(
    process.env.GITHUB_OUTPUT!,
    [
      `tier=${decision.tier}`,
      `benchmarks=${decision.benchmarks}`,
      `electron_memory=${decision.electronMemory}`,
      `package_smoke=${decision.packageSmoke}`,
      `package_smoke_macos=${decision.packageSmokeMacos}`,
      `rust_source=${decision.rustSource}`,
      `smoke_guards=${decision.smokeGuards}`,
      `rust_check=${decision.rustCheck}`,
      `policy_json=${policyJson}`,
      '',
    ].join('\n')
  )
  const summary = [
    `## CI scope tier: ${decision.tier}`,
    '',
    ...decision.reasons.map(reason => `- ${reason}`),
    '',
    `Policy: \`${policyJson}\``,
    '',
  ].join('\n')
  appendFileSync(process.env.GITHUB_STEP_SUMMARY!, summary)
  console.log(summary)
}

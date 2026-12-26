import { execFileSync } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

export interface MainHealthRun {
  repository: string
  workflowName: string
  workflowId: number
  runId: number
  runUrl: string
  event: string
  conclusion: string
  headSha: string
}

export interface FailedJob {
  name: string
  conclusion: string
  htmlUrl: string
}

export interface SuspectCommit {
  sha: string
  title: string
}

export interface TrackedIssue {
  number: number
  body: string
}

export type HealthAction =
  | { kind: 'noop'; reason: string }
  | { kind: 'open'; title: string; body: string }
  | { kind: 'update'; issueNumber: number; body: string; comment: string | null }
  | { kind: 'close'; issueNumber: number; comment: string }

const FAILURE_CONCLUSIONS = new Set(['failure', 'timed_out', 'startup_failure', 'action_required'])
const MONITORED_EVENTS = new Set(['push', 'schedule'])
export const MAIN_RED_LABEL = 'main-red'

export function workflowSlug(name: string): string {
  return name
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
}

export function workflowMarker(name: string): string {
  return `<!-- main-health:workflow=${workflowSlug(name)} -->`
}

export function runMarker(runId: number): string {
  return `<!-- main-health:run=${runId} -->`
}

export function parseRecordedRunId(body: string): number | null {
  const match = body.match(/<!-- main-health:run=(\d+) -->/)
  if (!match) return null
  const parsed = Number(match[1])
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : null
}

export function formatFailureBody(
  run: MainHealthRun,
  failedJobs: FailedJob[],
  lastGreenSha: string | null,
  commits: SuspectCommit[]
): string {
  const shortHead = run.headSha.slice(0, 8)
  const rangeText = lastGreenSha
    ? `\`${lastGreenSha.slice(0, 8)}..${shortHead}\``
    : `\`${shortHead}\` (no prior green run found in recent history)`
  const jobLines =
    failedJobs.length > 0
      ? failedJobs.map(job => `- [${job.name}](${job.htmlUrl}) (${job.conclusion})`)
      : [`- Workflow concluded with \`${run.conclusion}\` (no individual failed jobs reported)`]
  const commitLines =
    commits.length > 0
      ? commits.map(c => `- \`${c.sha.slice(0, 8)}\` ${c.title}`)
      : ['- No intermediate commits enumerated for this range.']
  return [
    workflowMarker(run.workflowName),
    runMarker(run.runId),
    '',
    `## Main qualification failure: ${run.workflowName}`,
    '',
    `- **Latest failing run:** [#${run.runId}](${run.runUrl}) (\`${run.event}\`, \`${run.conclusion}\`)`,
    `- **Head commit:** \`${run.headSha}\``,
    `- **Suspect range:** ${rangeText}`,
    '',
    '### Failing jobs',
    '',
    ...jobLines,
    '',
    '### Commits since last green run',
    '',
    ...commitLines,
    '',
    '### Remediation policy',
    '',
    '- Fix forward within one business day or revert the offending change.',
    '- Releases stay blocked at the exact failing SHA until qualification passes.',
    '- Unrelated pull requests may continue merging while this failure is investigated.',
    '',
  ].join('\n')
}

export function formatFailureComment(run: MainHealthRun, failedJobs: FailedJob[]): string {
  const names =
    failedJobs.length > 0
      ? failedJobs.map(j => `\`${j.name}\``).join(', ')
      : `\`${run.conclusion}\``
  return [
    runMarker(run.runId),
    `Still red on \`${run.headSha.slice(0, 8)}\` via [${run.workflowName} #${run.runId}](${run.runUrl}) (${run.event}). Failing: ${names}.`,
  ].join('\n')
}

export function formatRecoveryComment(run: MainHealthRun): string {
  return [
    runMarker(run.runId),
    `Recovered on \`${run.headSha.slice(0, 8)}\` via [${run.workflowName} #${run.runId}](${run.runUrl}) (${run.event}). Closing automatically.`,
  ].join('\n')
}

function planSuccessAction(run: MainHealthRun, existing: TrackedIssue | null): HealthAction {
  if (!existing) return { kind: 'noop', reason: `${run.workflowName} is green with no open issue` }
  const recordedRunId = parseRecordedRunId(existing.body)
  if (recordedRunId !== null && run.runId < recordedRunId) {
    return {
      kind: 'noop',
      reason: `Ignoring stale green run #${run.runId}; issue #${existing.number} tracks newer run #${recordedRunId}`,
    }
  }
  return {
    kind: 'close',
    issueNumber: existing.number,
    comment: formatRecoveryComment(run),
  }
}

function staleFailureReason(
  run: MainHealthRun,
  existing: TrackedIssue | null,
  latestGreenRunId: number | null
): string | null {
  if (latestGreenRunId !== null && run.runId < latestGreenRunId) {
    return `Ignoring stale failure #${run.runId}; newer green run #${latestGreenRunId} already recovered main`
  }
  const recordedRunId = existing ? parseRecordedRunId(existing.body) : null
  if (existing && recordedRunId !== null && run.runId < recordedRunId) {
    return `Ignoring stale failure #${run.runId}; issue #${existing.number} tracks newer run #${recordedRunId}`
  }
  return null
}

export function planHealthAction(
  run: MainHealthRun,
  existing: TrackedIssue | null,
  failedJobs: FailedJob[],
  lastGreenSha: string | null,
  commits: SuspectCommit[],
  latestGreenRunId: number | null = null
): HealthAction {
  if (!MONITORED_EVENTS.has(run.event)) {
    return { kind: 'noop', reason: `Ignoring non-monitored event ${run.event}` }
  }
  if (run.conclusion === 'success') return planSuccessAction(run, existing)
  if (!FAILURE_CONCLUSIONS.has(run.conclusion)) {
    return { kind: 'noop', reason: `Ignoring non-failing conclusion ${run.conclusion}` }
  }
  const staleReason = staleFailureReason(run, existing, latestGreenRunId)
  if (staleReason) return { kind: 'noop', reason: staleReason }
  const body = formatFailureBody(run, failedJobs, lastGreenSha, commits)
  if (!existing) {
    return { kind: 'open', title: `[main-red] ${run.workflowName}`, body }
  }
  const alreadyRecorded = existing.body.includes(runMarker(run.runId))
  return {
    kind: 'update',
    issueNumber: existing.number,
    body,
    comment: alreadyRecorded ? null : formatFailureComment(run, failedJobs),
  }
}

function ghJson<T>(args: string[]): T {
  const raw = execFileSync('gh', args, { encoding: 'utf8' })
  return JSON.parse(raw) as T
}

function ghWithBody(args: string[], body: string): void {
  const dir = mkdtempSync(join(tmpdir(), 'main-health-'))
  try {
    const file = join(dir, 'body.md')
    writeFileSync(file, body, 'utf8')
    execFileSync('gh', [...args, '--body-file', file], { stdio: 'inherit' })
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
}

function ensureLabel(repository: string): void {
  try {
    execFileSync(
      'gh',
      [
        'label',
        'create',
        MAIN_RED_LABEL,
        '--repo',
        repository,
        '--color',
        'b60205',
        '--description',
        'Automated tracking issue for a failing main branch qualification workflow',
        '--force',
      ],
      { stdio: 'pipe' }
    )
  } catch (_: unknown) {
    // Label may already exist or token may lack label creation rights; issue creation proceeds.
  }
}

function findTrackedIssue(repository: string, workflowName: string): TrackedIssue | null {
  const marker = workflowMarker(workflowName)
  const issues = ghJson<Array<{ number: number; body?: string; pull_request?: unknown }>>([
    'api',
    `repos/${repository}/issues?state=open&labels=${encodeURIComponent(MAIN_RED_LABEL)}&per_page=100`,
  ])
  const match = issues.find(issue => !issue.pull_request && (issue.body ?? '').includes(marker))
  return match ? { number: match.number, body: match.body ?? '' } : null
}

function fetchFailedJobs(repository: string, runId: number): FailedJob[] {
  const pages = ghJson<
    Array<{ jobs: Array<{ name: string; conclusion: string | null; html_url: string }> }>
  >(['api', '--paginate', '--slurp', `repos/${repository}/actions/runs/${runId}/jobs?per_page=100`])
  return pages
    .flatMap(page => page.jobs)
    .filter(job => job.conclusion !== null && FAILURE_CONCLUSIONS.has(job.conclusion))
    .map(job => ({ name: job.name, conclusion: job.conclusion!, htmlUrl: job.html_url }))
}

function fetchGreenRunContext(
  repository: string,
  workflowId: number,
  currentRunId: number
): { lastGreenSha: string | null; latestGreenRunId: number | null } {
  const data = ghJson<{
    workflow_runs: Array<{ id: number; event: string; head_sha: string }>
  }>([
    'api',
    `repos/${repository}/actions/workflows/${workflowId}/runs?branch=main&status=success&per_page=30`,
  ])
  const greenRuns = data.workflow_runs.filter(
    r => r.id !== currentRunId && MONITORED_EVENTS.has(r.event)
  )
  const latestGreenRunId = greenRuns.reduce<number | null>(
    (max, r) => (max === null || r.id > max ? r.id : max),
    null
  )
  const priorGreen = greenRuns.filter(r => r.id < currentRunId).sort((a, b) => b.id - a.id)[0]
  return { lastGreenSha: priorGreen?.head_sha ?? null, latestGreenRunId }
}

function fetchSuspectCommits(
  repository: string,
  lastGreenSha: string | null,
  headSha: string
): SuspectCommit[] {
  if (!lastGreenSha || lastGreenSha === headSha) return []
  try {
    const compare = ghJson<{
      commits?: Array<{ sha: string; commit: { message: string } }>
    }>(['api', `repos/${repository}/compare/${lastGreenSha}...${headSha}`])
    return (compare.commits ?? []).slice(0, 20).map(c => ({
      sha: c.sha,
      title: c.commit.message.split('\n')[0] ?? '',
    }))
  } catch (_: unknown) {
    return []
  }
}

function executeAction(repository: string, action: HealthAction): void {
  if (action.kind === 'noop') {
    console.log(action.reason)
    return
  }
  if (action.kind === 'open') {
    ensureLabel(repository)
    ghWithBody(
      ['issue', 'create', '--repo', repository, '--title', action.title, '--label', MAIN_RED_LABEL],
      action.body
    )
    return
  }
  if (action.kind === 'update') {
    ghWithBody(['issue', 'edit', String(action.issueNumber), '--repo', repository], action.body)
    if (action.comment) {
      ghWithBody(
        ['issue', 'comment', String(action.issueNumber), '--repo', repository],
        action.comment
      )
    }
    return
  }
  ghWithBody(['issue', 'comment', String(action.issueNumber), '--repo', repository], action.comment)
  execFileSync(
    'gh',
    ['issue', 'close', String(action.issueNumber), '--repo', repository, '--reason', 'completed'],
    { stdio: 'inherit' }
  )
}

if (import.meta.main) {
  const run: MainHealthRun = {
    repository: process.env.REPOSITORY ?? '',
    workflowName: process.env.WORKFLOW_NAME ?? '',
    workflowId: Number(process.env.WORKFLOW_ID ?? '0'),
    runId: Number(process.env.RUN_ID ?? '0'),
    runUrl: process.env.RUN_URL ?? '',
    event: process.env.RUN_EVENT ?? '',
    conclusion: process.env.RUN_CONCLUSION ?? '',
    headSha: process.env.HEAD_SHA ?? '',
  }
  if (!run.repository || !run.workflowName || !run.runId || !run.headSha) {
    throw new Error('Missing required Main Health environment variables')
  }
  const existing = findTrackedIssue(run.repository, run.workflowName)
  const isFailure = FAILURE_CONCLUSIONS.has(run.conclusion)
  const failedJobs = isFailure ? fetchFailedJobs(run.repository, run.runId) : []
  const green = isFailure
    ? fetchGreenRunContext(run.repository, run.workflowId, run.runId)
    : { lastGreenSha: null, latestGreenRunId: null }
  const commits = isFailure
    ? fetchSuspectCommits(run.repository, green.lastGreenSha, run.headSha)
    : []
  const action = planHealthAction(
    run,
    existing,
    failedJobs,
    green.lastGreenSha,
    commits,
    green.latestGreenRunId
  )
  executeAction(run.repository, action)
}

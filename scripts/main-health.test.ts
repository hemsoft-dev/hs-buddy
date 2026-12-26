import { describe, expect, it } from 'vitest'
import {
  formatFailureBody,
  formatFailureComment,
  formatRecoveryComment,
  MAIN_RED_LABEL,
  planHealthAction,
  runMarker,
  workflowMarker,
  workflowSlug,
  type FailedJob,
  type MainHealthRun,
  type SuspectCommit,
} from './main-health'

const baseRun: MainHealthRun = {
  repository: 'hemsoft-dev/hs-buddy',
  workflowName: 'Native Windows',
  workflowId: 123,
  runId: 9001,
  runUrl: 'https://github.com/hemsoft-dev/hs-buddy/actions/runs/9001',
  event: 'push',
  conclusion: 'failure',
  headSha: 'abcdef1234567890abcdef1234567890abcdef12',
}

const sampleJobs: FailedJob[] = [
  {
    name: 'qualify / Scenes / windows-2025 / shard-2',
    conclusion: 'failure',
    htmlUrl: 'https://github.com/hemsoft-dev/hs-buddy/actions/runs/9001/job/1',
  },
]

const sampleCommits: SuspectCommit[] = [
  { sha: 'abcdef1234567890', title: 'fix: adjust copilot layout' },
]

describe('main-health tracking helpers', () => {
  it('normalizes workflow names into deterministic markers', () => {
    expect(MAIN_RED_LABEL).toBe('main-red')
    expect(workflowSlug('Native macOS ARM')).toBe('native-macos-arm')
    expect(workflowMarker('Native Windows')).toBe('<!-- main-health:workflow=native-windows -->')
    expect(runMarker(9001)).toBe('<!-- main-health:run=9001 -->')
  })

  it('opens one tracked issue on failure when none is open', () => {
    const action = planHealthAction(baseRun, null, sampleJobs, '1111222233334444', sampleCommits)
    expect(action.kind).toBe('open')
    if (action.kind === 'open') {
      expect(action.title).toBe('[main-red] Native Windows')
      expect(action.body).toContain(workflowMarker('Native Windows'))
      expect(action.body).toContain('`11112222..abcdef12`')
      expect(action.body).toContain('qualify / Scenes / windows-2025 / shard-2')
      expect(action.body).toContain('fix: adjust copilot layout')
    }
  })

  it('updates an existing issue with a comment on a new failing run and stays idempotent on replay', () => {
    const existing = {
      number: 42,
      body: formatFailureBody({ ...baseRun, runId: 8999 }, sampleJobs, null, []),
    }
    const update = planHealthAction(baseRun, existing, sampleJobs, null, [])
    expect(update.kind).toBe('update')
    if (update.kind === 'update') {
      expect(update.issueNumber).toBe(42)
      expect(update.comment).toBe(formatFailureComment(baseRun, sampleJobs))
    }

    const replay = planHealthAction(
      baseRun,
      { number: 42, body: formatFailureBody(baseRun, sampleJobs, null, []) },
      sampleJobs,
      null,
      []
    )
    expect(replay.kind).toBe('update')
    if (replay.kind === 'update') {
      expect(replay.comment).toBeNull()
    }
  })

  it('closes the open issue on recovery and ignores cancelled or dispatched runs', () => {
    const recoveryRun = { ...baseRun, runId: 9002, conclusion: 'success' }
    const close = planHealthAction(recoveryRun, { number: 42, body: '' }, [], null, [])
    expect(close).toEqual({
      kind: 'close',
      issueNumber: 42,
      comment: formatRecoveryComment(recoveryRun),
    })

    expect(planHealthAction(recoveryRun, null, [], null, []).kind).toBe('noop')
    expect(
      planHealthAction(
        { ...baseRun, conclusion: 'cancelled' },
        { number: 42, body: '' },
        [],
        null,
        []
      ).kind
    ).toBe('noop')
    expect(
      planHealthAction({ ...baseRun, event: 'workflow_dispatch' }, null, sampleJobs, null, []).kind
    ).toBe('noop')
  })
})

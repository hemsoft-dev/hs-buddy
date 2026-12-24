import { execFileSync } from 'node:child_process'
import { appendFileSync, readFileSync } from 'node:fs'

interface CodeqlMatrixEntry {
  language: 'actions' | 'javascript-typescript' | 'python' | 'rust' | 'swift'
  runner: 'ubuntu-latest' | 'macos-15'
  build_mode: 'none' | 'autobuild'
}

const ALWAYS_ENTRIES: CodeqlMatrixEntry[] = [
  { language: 'actions', runner: 'ubuntu-latest', build_mode: 'none' },
  { language: 'javascript-typescript', runner: 'ubuntu-latest', build_mode: 'none' },
  { language: 'python', runner: 'ubuntu-latest', build_mode: 'none' },
]

const RUST_ENTRY: CodeqlMatrixEntry = {
  language: 'rust',
  runner: 'ubuntu-latest',
  build_mode: 'none',
}

const SWIFT_ENTRY: CodeqlMatrixEntry = {
  language: 'swift',
  runner: 'macos-15',
  build_mode: 'autobuild',
}

function touchesRust(files: string[]): boolean {
  return files.some(file => /^rust\//.test(file))
}

function touchesSwift(files: string[]): boolean {
  return files.some(file => file === 'Package.swift' || /\.swift$/i.test(file))
}

export function codeqlMatrix(eventName: string, files: string[]): CodeqlMatrixEntry[] {
  const entries = [...ALWAYS_ENTRIES]
  if (eventName === 'schedule' || eventName === 'workflow_dispatch') {
    entries.push(RUST_ENTRY, SWIFT_ENTRY)
    return entries
  }
  if (eventName !== 'pull_request') {
    entries.push(RUST_ENTRY)
    if (files.length === 0 || touchesSwift(files)) entries.push(SWIFT_ENTRY)
    return entries
  }
  // Fail closed on empty PR diffs so a diff failure never skips Rust scanning.
  if (files.length === 0 || touchesRust(files)) entries.push(RUST_ENTRY)
  if (touchesSwift(files)) entries.push(SWIFT_ENTRY)
  return entries
}

function git(...args: string[]): string {
  return execFileSync('git', args, { encoding: 'utf8' })
}

function readChangedFiles(base: string, head: string): string[] {
  const mergeBase = git('merge-base', base, head).trim()
  return git('diff', '--no-renames', '--name-only', '-z', mergeBase, head)
    .split('\0')
    .filter(Boolean)
}

const HEX_SHA_PATTERN = /^[0-9a-f]{40}$/

function validDiffRange(
  base: string | undefined,
  head: string | undefined
): [string, string] | null {
  if (!base || !head || /^0+$/.test(base)) return null
  if (!HEX_SHA_PATTERN.test(base) || !HEX_SHA_PATTERN.test(head)) return null
  return [base, head]
}

interface CodeqlEvent {
  before?: string
  after?: string
  pull_request?: { base: { sha: string }; head: { sha: string } }
  merge_group?: { base_sha?: string; head_sha?: string }
}

function eventDiffRange(eventName: string, event: CodeqlEvent): [string, string] | null {
  if (eventName === 'pull_request') {
    if (!event.pull_request) throw new Error('Missing pull request context')
    return [event.pull_request.base.sha, event.pull_request.head.sha]
  }
  if (eventName === 'merge_group') {
    return validDiffRange(event.merge_group?.base_sha, event.merge_group?.head_sha)
  }
  if (eventName === 'push') {
    return validDiffRange(event.before, event.after)
  }
  return null
}

if (import.meta.main) {
  const eventName = process.env.GITHUB_EVENT_NAME ?? ''
  const event = JSON.parse(readFileSync(process.env.GITHUB_EVENT_PATH!, 'utf8')) as CodeqlEvent
  const range = eventDiffRange(eventName, event)
  const files = range ? readChangedFiles(range[0], range[1]) : []
  const matrix = codeqlMatrix(eventName, files)
  const json = JSON.stringify(matrix)
  appendFileSync(process.env.GITHUB_OUTPUT!, `matrix=${json}\n`)
  const summary = `## CodeQL language scope (${eventName || 'unknown'})\n\n${matrix
    .map(
      entry =>
        `- \`${entry.language}\` on \`${entry.runner}\` (\`build-mode: ${entry.build_mode}\`)`
    )
    .join('\n')}\n`
  appendFileSync(process.env.GITHUB_STEP_SUMMARY!, summary)
  console.log(summary)
}

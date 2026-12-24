import { appendFileSync } from 'node:fs'

interface CodeqlMatrixEntry {
  language: 'actions' | 'javascript-typescript' | 'python' | 'rust'
  runner: 'ubuntu-latest'
  build_mode: 'none'
}

// GitHub's code_scanning ruleset requires every CodeQL configuration present on
// refs/heads/main to report on pull requests as well. Keeping the exact same
// four production-relevant languages across PRs, main, merge groups, and
// schedules eliminates the 15-minute Swift test-helper scan while preventing
// "configuration not found" blocks on non-Rust PRs.
const CODEQL_ENTRIES: CodeqlMatrixEntry[] = [
  { language: 'actions', runner: 'ubuntu-latest', build_mode: 'none' },
  { language: 'javascript-typescript', runner: 'ubuntu-latest', build_mode: 'none' },
  { language: 'python', runner: 'ubuntu-latest', build_mode: 'none' },
  { language: 'rust', runner: 'ubuntu-latest', build_mode: 'none' },
]

export function codeqlMatrix(): CodeqlMatrixEntry[] {
  return [...CODEQL_ENTRIES]
}

if (import.meta.main) {
  const eventName = process.env.GITHUB_EVENT_NAME ?? 'unknown'
  const matrix = codeqlMatrix()
  const json = JSON.stringify(matrix)
  appendFileSync(process.env.GITHUB_OUTPUT!, `matrix=${json}\n`)
  const summary = `## CodeQL language scope (${eventName})\n\n${matrix
    .map(
      entry =>
        `- \`${entry.language}\` on \`${entry.runner}\` (\`build-mode: ${entry.build_mode}\`)`
    )
    .join('\n')}\n`
  appendFileSync(process.env.GITHUB_STEP_SUMMARY!, summary)
  console.log(summary)
}

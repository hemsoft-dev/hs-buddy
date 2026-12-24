import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { basename, join } from 'node:path'

interface ValidationStep {
  label: string
  command: string
  args: string[]
}

const TS_JS_FILE = /\.(?:[cm]?[jt]sx?)$/
const TYPECHECK_CONFIG =
  /^(?:package\.json|bun\.lock|tsconfig[^/]*\.json|vitest(?:\.[^/]+)?\.config\.ts|vite\.config\.ts|aspire-apphost\/.*)$/
const RUST_FILE = /^rust\//
const PYTHON_SMOKE_FILE = /^scripts\/native-smoke\/.*\.py$/

function matchingPythonSmokeTests(
  files: string[],
  fileExists: (path: string) => boolean
): string[] {
  const matched = new Set<string>()
  for (const file of files) {
    const name = basename(file)
    if (name.startsWith('test_')) {
      if (fileExists(file)) matched.add(file)
      continue
    }
    const candidate = `scripts/native-smoke/test_${name.replaceAll('-', '_')}`
    if (fileExists(candidate)) {
      matched.add(candidate)
    } else {
      return []
    }
  }
  return [...matched]
}

function planPythonSmokeStep(
  stagedFiles: string[],
  fileExists: (path: string) => boolean
): ValidationStep | null {
  const pySmoke = stagedFiles.filter(file => PYTHON_SMOKE_FILE.test(file))
  if (pySmoke.length === 0) return null
  const pythonCmd = process.platform === 'win32' ? 'python' : 'python3'
  const matchedTests = matchingPythonSmokeTests(pySmoke, fileExists)
  return matchedTests.length > 0
    ? {
        label: 'matching native-smoke Python tests',
        command: pythonCmd,
        args: ['-m', 'unittest', ...matchedTests],
      }
    : {
        label: 'native-smoke Python test suite',
        command: pythonCmd,
        args: ['-m', 'unittest', 'discover', '-s', 'scripts/native-smoke', '-p', 'test_*.py'],
      }
}

export function planPreCommitValidation(
  stagedFiles: string[],
  existingStagedFiles: string[],
  fileExists: (path: string) => boolean = existsSync
): ValidationStep[] {
  if (stagedFiles.length === 0) return []
  const steps: ValidationStep[] = []
  const existingSet = new Set(existingStagedFiles)

  const tsJsStaged = stagedFiles.filter(file => TS_JS_FILE.test(file))
  const existingTsJs = tsJsStaged.filter(file => existingSet.has(file))
  const needsTypecheck =
    tsJsStaged.length > 0 || stagedFiles.some(file => TYPECHECK_CONFIG.test(file))

  if (existingTsJs.length > 0) {
    steps.push({
      label: 'related unit tests',
      command: 'bun',
      args: ['x', 'vitest', 'related', '--run', '--passWithNoTests', ...existingTsJs],
    })
  }
  if (needsTypecheck) {
    steps.push({ label: 'typecheck', command: 'bun', args: ['run', 'typecheck'] })
  }
  if (stagedFiles.some(file => RUST_FILE.test(file))) {
    steps.push({
      label: 'rustfmt check',
      command: 'cargo',
      args: ['fmt', '--manifest-path', 'rust/Cargo.toml', '--all', '--check'],
    })
  }
  const pyStep = planPythonSmokeStep(stagedFiles, fileExists)
  if (pyStep) steps.push(pyStep)
  return steps
}

function stagedPaths(diffFilter: string): string[] {
  const raw = execFileSync(
    'git',
    ['diff', '--cached', '--name-only', '-z', `--diff-filter=${diffFilter}`],
    {
      encoding: 'utf8',
    }
  )
  return raw.split('\0').filter(Boolean)
}

if (import.meta.main) {
  const allStaged = stagedPaths('ACMRD')
  const existingStaged = stagedPaths('ACMR')
  const steps = planPreCommitValidation(allStaged, existingStaged, path =>
    existsSync(join(process.cwd(), path))
  )
  if (steps.length === 0) {
    console.log('Pre-commit validation: no TS/JS, Rust, or Python smoke files staged; skipping.')
    process.exit(0)
  }
  for (const step of steps) {
    console.log(`Pre-commit validation: running ${step.label}...`)
    const result = spawnSync(step.command, step.args, { stdio: 'inherit' })
    if (result.error) throw result.error
    if (result.status !== 0) process.exit(result.status ?? 1)
  }
}

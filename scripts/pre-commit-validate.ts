import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { basename, join } from 'node:path'

interface ValidationStep {
  label: string
  command: string
  args: string[]
  cwd?: string
}

const TS_JS_FILE = /\.(?:[cm]?[jt]sx?)$/
const TYPECHECK_CONFIG =
  /^(?:package\.json|bun\.lock|tsconfig[^/]*\.json|vitest(?:\.[^/]+)?\.config\.ts|vite\.config\.ts|aspire-apphost\/.*)$/
const RUST_FILE = /^rust\//
const PYTHON_SMOKE_FILE = /^scripts\/native-smoke\/.*\.py$/

function matchingPythonSmokePatterns(
  files: string[],
  fileExists: (path: string) => boolean
): string[] {
  const matched = new Set<string>()
  for (const file of files) {
    const name = basename(file)
    if (name.startsWith('test_')) {
      if (fileExists(file)) matched.add(name)
      continue
    }
    const pattern = `test_${name.replaceAll('-', '_')}`
    if (fileExists(`scripts/native-smoke/${pattern}`)) {
      matched.add(pattern)
    } else {
      return []
    }
  }
  return [...matched]
}

function planVitestSteps(existingTsJs: string[]): ValidationStep[] {
  const steps: ValidationStep[] = []
  const renderer = existingTsJs.filter(file => !/^(?:electron|convex|e2e)\//.test(file))
  const electron = existingTsJs.filter(file => /^(?:electron|shared)\//.test(file))
  const convex = existingTsJs.filter(file => /^(?:convex|shared)\//.test(file))

  if (renderer.length > 0) {
    steps.push({
      label: 'related renderer/script unit tests',
      command: 'bun',
      args: ['x', 'vitest', 'related', '--run', '--passWithNoTests', ...renderer],
    })
  }
  if (electron.length > 0) {
    steps.push({
      label: 'related Electron unit tests',
      command: 'bun',
      args: [
        'x',
        'vitest',
        'related',
        '--config',
        'vitest.electron.config.ts',
        '--run',
        '--passWithNoTests',
        ...electron,
      ],
    })
  }
  if (convex.length > 0) {
    steps.push({
      label: 'related Convex unit tests',
      command: 'bun',
      args: [
        'x',
        'vitest',
        'related',
        '--config',
        'vitest.convex.config.ts',
        '--run',
        '--passWithNoTests',
        ...convex,
      ],
    })
  }
  return steps
}

function planPythonSmokeSteps(
  stagedFiles: string[],
  fileExists: (path: string) => boolean
): ValidationStep[] {
  const pySmoke = stagedFiles.filter(file => PYTHON_SMOKE_FILE.test(file))
  if (pySmoke.length === 0) return []
  const pythonCmd = process.platform === 'win32' ? 'python' : 'python3'
  const patterns = matchingPythonSmokePatterns(pySmoke, fileExists)
  if (patterns.length === 0) {
    return [
      {
        label: 'native-smoke Python test suite',
        command: pythonCmd,
        args: ['-m', 'unittest', 'discover', '-s', 'scripts/native-smoke', '-p', 'test_*.py'],
      },
    ]
  }
  return patterns.map(pattern => ({
    label: `native-smoke Python tests (${pattern})`,
    command: pythonCmd,
    args: ['-m', 'unittest', 'discover', '-s', 'scripts/native-smoke', '-p', pattern],
  }))
}

export function planPreCommitValidation(
  stagedFiles: string[],
  existingStagedFiles: string[],
  fileExists: (path: string) => boolean = existsSync
): ValidationStep[] {
  if (stagedFiles.length === 0) return []
  const existingSet = new Set(existingStagedFiles)
  const tsJsStaged = stagedFiles.filter(file => TS_JS_FILE.test(file))
  const existingTsJs = tsJsStaged.filter(file => existingSet.has(file))
  const needsTypecheck =
    tsJsStaged.length > 0 || stagedFiles.some(file => TYPECHECK_CONFIG.test(file))

  const steps = planVitestSteps(existingTsJs)
  if (needsTypecheck) {
    steps.push({ label: 'typecheck', command: 'bun', args: ['run', 'typecheck'] })
  }
  if (stagedFiles.some(file => RUST_FILE.test(file))) {
    steps.push({
      label: 'rustfmt check',
      command: 'cargo',
      args: ['fmt', '--all', '--check'],
      cwd: 'rust',
    })
  }
  steps.push(...planPythonSmokeSteps(stagedFiles, fileExists))
  return steps
}

function gitLocalEnvVarNames(): string[] {
  try {
    return execFileSync('git', ['rev-parse', '--local-env-vars'], { encoding: 'utf8' })
      .split(/\r?\n/)
      .map(name => name.trim())
      .filter(Boolean)
  } catch (_: unknown) {
    return ['GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_COMMON_DIR', 'GIT_OBJECT_DIRECTORY']
  }
}

export function cleanChildEnv(
  baseEnv: NodeJS.ProcessEnv = process.env,
  localVars: string[] = gitLocalEnvVarNames()
): NodeJS.ProcessEnv {
  const env = { ...baseEnv }
  for (const name of localVars) delete env[name]
  return env
}

function stagedPaths(diffFilter: string): string[] {
  const raw = execFileSync(
    'git',
    ['diff', '--cached', '--name-only', '-z', `--diff-filter=${diffFilter}`],
    { encoding: 'utf8' }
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
  const childEnv = cleanChildEnv()
  for (const step of steps) {
    console.log(`Pre-commit validation: running ${step.label}...`)
    const result = spawnSync(step.command, step.args, {
      stdio: 'inherit',
      cwd: step.cwd ? join(process.cwd(), step.cwd) : process.cwd(),
      env: childEnv,
    })
    if (result.error) throw result.error
    if (result.status !== 0) process.exit(result.status ?? 1)
  }
}

import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import process from 'node:process'
import { test } from 'node:test'
import { fileURLToPath, URL } from 'node:url'

const installer = fileURLToPath(new URL('./install-native-pty.mjs', import.meta.url))

function fixture(t, { prebuild = 0, cleanup = 0 } = {}) {
  const root = mkdtempSync(join(tmpdir(), 'buddy native install '))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  writeFileSync(join(root, 'package.json'), '{}')
  const pty = join(root, 'node_modules', 'node-pty')
  mkdirSync(join(pty, 'scripts'), { recursive: true })
  writeFileSync(join(pty, 'package.json'), '{}')
  const log = join(root, 'calls.jsonl')
  const record = stage =>
    `require('node:fs').appendFileSync(${JSON.stringify(log)}, JSON.stringify({stage:${JSON.stringify(stage)},cwd:process.cwd()})+'\\n');`
  writeFileSync(
    join(pty, 'scripts', 'prebuild.js'),
    `${record('prebuild')} process.exit(${prebuild});`
  )
  writeFileSync(
    join(pty, 'scripts', 'post-install.js'),
    `${record('cleanup')} process.exit(${cleanup});`
  )
  return { root, pty, log }
}

function exercise(target, env = {}) {
  const result = spawnSync(process.execPath, [installer], {
    cwd: target.root,
    encoding: 'utf8',
    env: { ...process.env, npm_config_build_from_source: '', ...env },
  })
  const calls = existsSync(target.log)
    ? readFileSync(target.log, 'utf8')
        .trim()
        .split('\n')
        .map(line => JSON.parse(line))
    : []
  return { result, calls }
}

test('available prebuild runs upstream cleanup inside node-pty', t => {
  const target = fixture(t)
  const { result, calls } = exercise(target)
  assert.equal(result.status, 0, result.stderr)
  assert.deepEqual(
    calls.map(call => call.stage),
    ['prebuild', 'cleanup']
  )
  const pty = realpathSync(target.pty)
  assert.ok(calls.every(call => realpathSync(call.cwd) === pty))
})

test('missing prebuild fails without compiling or cleanup', t => {
  const { result, calls } = exercise(fixture(t, { prebuild: 1 }))
  assert.equal(result.status, 1)
  assert.match(result.stderr, /no prebuilt binary for .*does not compile it from source/)
  assert.deepEqual(
    calls.map(call => call.stage),
    ['prebuild']
  )
})

test('unexpected prebuild failure is preserved without cleanup', t => {
  const { result, calls } = exercise(fixture(t, { prebuild: 42 }))
  assert.equal(result.status, 42)
  assert.deepEqual(
    calls.map(call => call.stage),
    ['prebuild']
  )
})

test('upstream cleanup failure prevents installation from qualifying', t => {
  const { result, calls } = exercise(fixture(t, { cleanup: 29 }))
  assert.equal(result.status, 29)
  assert.deepEqual(
    calls.map(call => call.stage),
    ['prebuild', 'cleanup']
  )
})

test('a source-build request is refused before node-pty can delete its prebuilds', t => {
  const { result, calls } = exercise(fixture(t), { npm_config_build_from_source: 'true' })
  assert.equal(result.status, 1)
  assert.match(result.stderr, /npm_config_build_from_source is set/)
  assert.deepEqual(calls, [])
})

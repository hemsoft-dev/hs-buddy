import console from 'node:console'
import { existsSync, readdirSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join, resolve } from 'node:path'
import process from 'node:process'
import { clearTimeout, setTimeout } from 'node:timers'
import { fileURLToPath } from 'node:url'

const MARKER = 'buddy-native-pty-ok'

// Load node-pty's prebuilt binary on this host and run one command through it.
export async function checkNativePty(root = process.cwd(), timeoutMs = 30_000) {
  const require = createRequire(resolve(root, 'package.json'))
  const { version } = require('node-pty/package.json')
  const ptyRoot = dirname(require.resolve('node-pty/package.json'))
  // node-pty loads build/Release and build/Debug before prebuilds, so a
  // compiled binding there would hide a missing or broken prebuild.
  const prebuild = join(ptyRoot, 'prebuilds', `${process.platform}-${process.arch}`)
  if (!existsSync(prebuild)) throw new Error(`node-pty ${version} has no prebuild at ${prebuild}.`)
  for (const dir of ['build/Release', 'build/Debug']) {
    const full = join(ptyRoot, dir)
    const compiled = existsSync(full)
      ? readdirSync(full).filter(name => name.endsWith('.node'))
      : []
    if (compiled.length) {
      throw new Error(
        `A compiled node-pty binding in ${full} would be loaded instead of the prebuild.`
      )
    }
  }
  const pty = require('node-pty')
  return new Promise((done, fail) => {
    let output = ''
    const child = pty.spawn(process.execPath, ['-e', `process.stdout.write('${MARKER}')`], {
      cols: 80,
      rows: 24,
    })
    const timer = setTimeout(() => {
      child.kill()
      fail(new Error(`node-pty ${version} did not exit within ${timeoutMs} ms.`))
    }, timeoutMs)
    child.onData(data => {
      output += data
    })
    child.onExit(({ exitCode }) => {
      clearTimeout(timer)
      if (exitCode === 0 && output.includes(MARKER)) done(version)
      else
        fail(new Error(`node-pty ${version} child exited ${exitCode}: ${JSON.stringify(output)}`))
    })
  })
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  checkNativePty().then(
    version => {
      console.log(`node-pty ${version} prebuilt binary works on Node ${process.versions.node}`)
      process.exit(0)
    },
    error => {
      console.error(error instanceof Error ? error.message : String(error))
      process.exit(1)
    }
  )
}

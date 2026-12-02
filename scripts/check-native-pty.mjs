import console from 'node:console'
import { createRequire } from 'node:module'
import { resolve } from 'node:path'
import process from 'node:process'
import { clearTimeout, setTimeout } from 'node:timers'
import { fileURLToPath } from 'node:url'

const MARKER = 'buddy-native-pty-ok'

// Load node-pty's prebuilt binary on this host and run one command through it.
export function checkNativePty(root = process.cwd(), timeoutMs = 30_000) {
  const require = createRequire(resolve(root, 'package.json'))
  const { version } = require('node-pty/package.json')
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

import { spawnSync } from 'node:child_process'
import console from 'node:console'
import { createRequire } from 'node:module'
import { dirname, resolve } from 'node:path'
import process from 'node:process'
import { fileURLToPath } from 'node:url'

// Bun's isolated linker can start dependency lifecycles before a sibling's
// transitive links exist. Run node-pty's lifecycle from the root postinstall.
// Buddy only uses node-pty's prebuilt binaries. Compiling it would need
// node-gyp, which still pins a tar release with open advisories.
export function installNativePty(root = process.cwd()) {
  const require = createRequire(resolve(root, 'package.json'))
  const ptyRoot = dirname(require.resolve('node-pty/package.json'))
  function run(script) {
    const result = spawnSync(process.execPath, [script], { cwd: ptyRoot, stdio: 'inherit' })
    if (result.error) throw result.error
    if (result.signal) throw new Error(`Native install terminated by ${result.signal}.`)
    return result.status ?? 1
  }

  // node-pty's prebuild.js deletes every prebuild when a source build is
  // requested, so refuse before it runs.
  if (process.env.npm_config_build_from_source === 'true') {
    throw new Error(
      'npm_config_build_from_source is set, but Buddy uses only node-pty prebuilt binaries. ' +
        'Unset it and install again.'
    )
  }
  const prebuildStatus = run(resolve(ptyRoot, 'scripts/prebuild.js'))
  if (prebuildStatus === 1) {
    throw new Error(
      `node-pty has no prebuilt binary for ${process.platform}-${process.arch}, ` +
        'and Buddy does not compile it from source.'
    )
  }
  if (prebuildStatus !== 0) return prebuildStatus
  return run(resolve(ptyRoot, 'scripts/post-install.js'))
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    process.exitCode = installNativePty()
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error))
    process.exitCode = 1
  }
}

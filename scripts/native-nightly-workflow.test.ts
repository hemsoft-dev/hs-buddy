import { readdirSync, readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

describe('Native Nightly per-OS performance workflow', () => {
  it('moves Intel macOS and paired performance to native-nightly without monolithic rust.yml', () => {
    expect(readdirSync('.github/workflows')).not.toContain('rust.yml')
    const nightly = readFileSync('.github/workflows/native-nightly.yml', 'utf8').replaceAll(
      '\r\n',
      '\n'
    )
    const perfOs = readFileSync('.github/workflows/native-performance-os.yml', 'utf8').replaceAll(
      '\r\n',
      '\n'
    )
    expect(nightly).toContain('  schedule:\n')
    expect(nightly).toContain('  cancel-in-progress: false\n')
    expect(nightly).toContain('runner_os: macos-15-intel')
    for (const [job, os] of [
      ['performance-linux', 'ubuntu-24.04'],
      ['performance-windows', 'windows-2025'],
      ['performance-macos-arm', 'macos-15'],
      ['performance-macos-intel', 'macos-15-intel'],
    ]) {
      const block = nightly.split(`\n  ${job}:\n`)[1]?.split(/\n {2}[\w-]+:\n/, 1)[0] ?? ''
      expect(block, job).toContain('uses: ./.github/workflows/native-performance-os.yml')
      expect(block, job).toContain(`runner_os: ${os}`)
      expect(block, job).toContain(`inputs.target_os == '${os}'`)
      expect(block, job).toContain(
        `inputs.run_performance != false && inputs.scenes == '' && inputs.package_run_id == ''`
      )
    }
    expect(perfOs).toContain('shared-key: rust-release-${{ inputs.runner_os }}')
    const performance = perfOs.split('\n  matching-fixture-performance:\n')[1] ?? ''
    expect(performance).toContain('needs: build-performance-binary')
  })
})

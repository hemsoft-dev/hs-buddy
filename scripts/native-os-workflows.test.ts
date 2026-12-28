import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

const read = (path: string) => readFileSync(path, 'utf8').replaceAll('\r\n', '\n')

describe('split per-OS native qualification workflows', () => {
  it('defines parallel debug validate, release package, sharded scenes, and fail-closed aggregate', () => {
    const qualify = read('.github/workflows/native-os-qualify.yml')
    expect(qualify).toContain('shared-key: rust-workspace-${{ inputs.runner_os }}')
    expect(qualify).toContain('shared-key: rust-release-${{ inputs.runner_os }}')
    expect(qualify).toContain('sudo mdutil -a -i off')
    expect(qualify).toContain("format('{0}-qualified', inputs.runner_os)")
    expect(qualify).toContain("format('Diagnostic / {0}', inputs.runner_os)")
    expect(qualify).toContain('name: buddy-native-${{ inputs.runner_os }}')
    expect(qualify).toContain('name: buddy-diagnostic-${{ inputs.runner_os }}')
    expect(qualify).not.toContain('buddy-performance-binary-')
    const gatePos = qualify.indexOf('- name: Enforce fail-closed qualification gate')
    const uploadPos = qualify.indexOf(
      '- name: Upload canonical native package and qualification bundle'
    )
    expect(gatePos).toBeGreaterThan(-1)
    expect(uploadPos).toBeGreaterThan(gatePos)
    expect(qualify).toContain('"$PACKAGE_DIRECTORY/"*.deb gnome-keyring libglib2.0-bin')
  })

  it.each([
    ['native-windows.yml', 'windows-2025', 'windows'],
    ['native-linux.yml', 'ubuntu-24.04', 'linux'],
    ['native-macos-arm.yml', 'macos-15', 'macos'],
  ])('wires %s cleanly to native-os-qualify without bun.lock churn', (file, runner, platform) => {
    const src = read(`.github/workflows/${file}`)
    expect(src).toContain('uses: ./.github/workflows/native-os-qualify.yml')
    expect(src).toContain(`runner_os: ${runner}`)
    expect(src).toContain(`platform: ${platform}`)
    expect(src).toContain('cancel-in-progress: false')
    expect(src).not.toContain("- 'bun.lock'")
  })

  it('decouples release-windows-gpui.yml to trigger from Native Windows', () => {
    const releaseWin = read('.github/workflows/release-windows-gpui.yml')
    expect(releaseWin).toContain('workflows: [Native Windows, Release]')
    expect(releaseWin).toContain('windows-2025-qualified')
    expect(releaseWin).toContain('workflows/native-windows.yml/runs')
    expect(releaseWin).toContain(
      'test "$(jq -r .electronRollbackConvexUrlVerified "$rollback_json")" = "true"'
    )
  })

  it('builds the published Windows Electron rollback installer with the hosted Convex URL', () => {
    const electronConfig = read('electron/config.ts')
    const hostedUrlMatch = electronConfig.match(
      /export const CONVEX_URL =\s*import\.meta\.env\.VITE_CONVEX_URL \|\| '(https:\/\/[^']+)'/
    )
    expect(hostedUrlMatch?.[1]).toBe('https://balanced-trout-451.convex.cloud')

    const qualify = read('.github/workflows/native-os-qualify.yml')
    const rollbackStep = qualify
      .split('- name: Qualify Windows Electron upgrade and rollback')[1]
      ?.split('\n      - name:', 1)[0]
    expect(rollbackStep).toBeDefined()
    expect(rollbackStep).toContain(`VITE_CONVEX_URL: ${hostedUrlMatch?.[1]}`)
    expect(rollbackStep).not.toContain('127.0.0.1')
    expect(rollbackStep).not.toContain('placeholder-')
  })

  it('tracks main failures via main-health.yml across all main qualification workflows', () => {
    const health = read('.github/workflows/main-health.yml')
    for (const wf of [
      'CI',
      'Native Windows',
      'Native Linux',
      'Native macOS ARM',
      'Native Nightly',
    ]) {
      expect(health).toContain(`- ${wf}`)
    }
    expect(health).toContain('issues: write')
    expect(health).toContain('ref: ${{ github.event.repository.default_branch }}')
    expect(health).toContain(
      '    concurrency:\n      group: main-health-${{ github.event.workflow_run.name }}'
    )
    expect(health).toContain("github.event.workflow_run.head_branch == 'main'")
    expect(health).toContain('bun scripts/main-health.ts')
  })
})

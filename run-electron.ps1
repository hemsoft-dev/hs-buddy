#!/usr/bin/env pwsh
#Requires -Version 7.0
<#
.SYNOPSIS
  Start the legacy Electron version of Buddy together with its local Convex backend.

.DESCRIPTION
  Reuses a running local Convex dev server started for this checkout (or pass
  `-ConvexUrl` to connect to an external server). Otherwise it starts
  `bun run convex:dev` non-interactively (no prompts), waits until Convex
  reports its functions ready, launches Electron with `bun dev`, and stops that
  Convex server again when the app exits.

.EXAMPLE
  ./run-electron.ps1               # start Convex if needed, then Electron
.EXAMPLE
  ./run-electron.ps1 -Setup        # run `bun run setup` first (fresh clone or new dependencies)
.EXAMPLE
  ./run-electron.ps1 -KeepConvex   # leave the Convex server running after the app closes
#>
[CmdletBinding()]
param(
    [switch] $Setup,
    [switch] $KeepConvex,
    [string] $ConvexUrl,
    [ValidateRange(10, 600)]
    [int] $ConvexTimeoutSeconds = 120
)

$ErrorActionPreference = 'Stop'
$InformationPreference = 'Continue'
. (Join-Path $PSScriptRoot 'scripts/lib/ConvexLauncher.ps1')

function Invoke-Main([bool] $RunSetup, [bool] $LeaveConvexRunning, [string] $OverrideConvexUrl, [int] $TimeoutSeconds) {
    Assert-BunPrerequisite
    Push-Location -LiteralPath $PSScriptRoot
    $convex = $null
    $appExit = 1
    $savedEnv = @{
        'VITE_CONVEX_URL'      = [Environment]::GetEnvironmentVariable('VITE_CONVEX_URL', 'Process')
        'VITE_CONVEX_SITE_URL' = [Environment]::GetEnvironmentVariable('VITE_CONVEX_SITE_URL', 'Process')
    }
    $leaseRegistered = $false
    try {
        # Electron always launches `bun dev`, which requires `node_modules` even when
        # connecting to an explicit -ConvexUrl or inherited VITE_CONVEX_URL.
        Invoke-RepoSetupIfNeeded -RepoRoot $PSScriptRoot -RunSetup $RunSetup

        $effectiveConvexUrl = if ($OverrideConvexUrl) { $OverrideConvexUrl } else { $env:VITE_CONVEX_URL }
        $resolvedEndpoint = $null
        if ([string]::IsNullOrWhiteSpace($effectiveConvexUrl)) {
            $runningCheckout = Find-RunningCheckoutConvexEndpoint -RepoRoot $PSScriptRoot
            if ($runningCheckout) {
                $resolvedEndpoint = $runningCheckout
                Write-LauncherStep "Using this checkout's running Convex server ($($resolvedEndpoint.ApiUrl))." 'Green'
            }
            else {
                $deployment = Resolve-LocalConvexDeployment -RepoRoot $PSScriptRoot

                $session = Enter-ManagedConvexSession -RepoRoot $PSScriptRoot -Deployment $deployment -TimeoutSeconds $TimeoutSeconds
                $leaseRegistered = $session.LeaseRegistered
                $convex = $session.StartedServer
                $resolvedEndpoint = $session.Endpoint
                if ($convex) {
                    $resolvedEndpoint = Wait-ConvexReady -Server $convex -TimeoutSeconds $TimeoutSeconds
                    Write-LauncherStep "Convex functions ready ($($resolvedEndpoint.ApiUrl))." 'Green'
                }
            }
        }

        if ($resolvedEndpoint) {
            $env:VITE_CONVEX_URL = $resolvedEndpoint.ApiUrl
            $env:VITE_CONVEX_SITE_URL = $resolvedEndpoint.SiteUrl
        }
        elseif ($effectiveConvexUrl) {
            $env:VITE_CONVEX_URL = $effectiveConvexUrl
        }

        Write-LauncherStep 'Launching legacy Electron Buddy (bun dev)...' 'Green'
        & bun dev
        $appExit = $LASTEXITCODE
    }
    finally {
        foreach ($entry in $savedEnv.GetEnumerator()) {
            [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value, 'Process')
        }
        if ($leaseRegistered -or $convex) {
            Exit-ManagedConvexSession -RepoRoot $PSScriptRoot -StartedServer $convex -LeaveConvexRunning $LeaveConvexRunning
        }
        Pop-Location
    }
    exit $appExit
}

# Dot-sourcing the script (`. ./run-electron.ps1`) loads the functions without running it.
if ($MyInvocation.InvocationName -ne '.') {
    Invoke-Main -RunSetup $Setup.IsPresent -LeaveConvexRunning $KeepConvex.IsPresent `
        -OverrideConvexUrl $ConvexUrl -TimeoutSeconds $ConvexTimeoutSeconds
}

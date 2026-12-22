#!/usr/bin/env pwsh
#Requires -Version 7.0
<#
.SYNOPSIS
  Start the legacy Electron version of Buddy together with its local Convex backend.

.DESCRIPTION
  Reuses a local Convex dev server already listening on port 3210. Otherwise it
  starts `bun run convex:dev` non-interactively (no prompts), waits until Convex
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
    [ValidateRange(10, 600)]
    [int] $ConvexTimeoutSeconds = 120
)

$ErrorActionPreference = 'Stop'
$InformationPreference = 'Continue'
. (Join-Path $PSScriptRoot 'scripts/lib/ConvexLauncher.ps1')

function Invoke-Main([bool] $RunSetup, [bool] $LeaveConvexRunning, [int] $TimeoutSeconds) {
    Assert-BunPrerequisite
    Push-Location $PSScriptRoot
    $convex = $null
    $appExit = 1
    $savedEnv = @{
        'VITE_CONVEX_URL'      = [Environment]::GetEnvironmentVariable('VITE_CONVEX_URL', 'Process')
        'VITE_CONVEX_SITE_URL' = [Environment]::GetEnvironmentVariable('VITE_CONVEX_SITE_URL', 'Process')
    }
    $leaseRegistered = $false
    try {
        $deployment = Resolve-LocalConvexDeployment -RepoRoot $PSScriptRoot
        Invoke-RepoSetupIfNeeded -RepoRoot $PSScriptRoot -RunSetup $RunSetup

        Register-ConvexClientLease -RepoRoot $PSScriptRoot | Out-Null
        $leaseRegistered = $true

        $resolvedEndpoint = Get-ReusableLocalConvexEndpoint -RepoRoot $PSScriptRoot -Deployment $deployment
        if ($resolvedEndpoint) {
            Write-LauncherStep "Using this checkout's running Convex server ($($resolvedEndpoint.ApiUrl))." 'Green'
        }
        else {
            $convex = Start-ConvexServer -RepoRoot $PSScriptRoot -Deployment $deployment
            $resolvedEndpoint = Wait-ConvexReady -Server $convex -TimeoutSeconds $TimeoutSeconds
            Write-LauncherStep "Convex functions ready ($($resolvedEndpoint.ApiUrl))." 'Green'
        }

        $env:VITE_CONVEX_URL = $resolvedEndpoint.ApiUrl
        $env:VITE_CONVEX_SITE_URL = $resolvedEndpoint.SiteUrl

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
        -TimeoutSeconds $ConvexTimeoutSeconds
}

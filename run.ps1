#!/usr/bin/env pwsh
#Requires -Version 7.0
<#
.SYNOPSIS
  Start the native Rust (GPUI) Buddy app together with its local Convex backend.

.DESCRIPTION
  Reuses a local Convex dev server already listening on port 3210. Otherwise it
  starts `bun run convex:dev` non-interactively (no prompts) while building
  `buddy-app`, waits until Convex reports its functions ready, launches Buddy,
  and stops that Convex server again when the app exits.

.EXAMPLE
  ./run.ps1                    # start Convex if needed, build & run native Buddy
.EXAMPLE
  ./run.ps1 -NoBuild           # reuse the existing compiled binary for instant launch
.EXAMPLE
  ./run.ps1 -Release           # build and run optimized release binary
.EXAMPLE
  ./run.ps1 -KeepConvex        # leave the Convex server running after the app closes
.EXAMPLE
  ./run.ps1 -Setup             # run `bun run setup` first (fresh clone or new dependencies)
#>
[CmdletBinding()]
param(
    [switch] $Release,
    [switch] $NoBuild,
    [switch] $Setup,
    [switch] $KeepConvex,
    [string] $ConvexUrl,
    [string] $ConfigPath,
    [ValidateSet('error', 'warn', 'info', 'debug', 'trace')]
    [string] $LogLevel = 'warn',
    [ValidateRange(10, 600)]
    [int] $ConvexTimeoutSeconds = 120
)

$ErrorActionPreference = 'Stop'
$InformationPreference = 'Continue'
. (Join-Path $PSScriptRoot 'scripts/lib/ConvexLauncher.ps1')

function Assert-NativePrerequisite {
    Assert-BunPrerequisite

    $cargoBin = Join-Path $HOME '.cargo/bin'
    if ((Test-Path $cargoBin) -and ($env:PATH -notlike "*$cargoBin*")) {
        $env:PATH = "$cargoBin$([IO.Path]::PathSeparator)$env:PATH"
    }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw 'cargo not found. Install Rust (https://rustup.rs), then re-open the shell.'
    }
}

function Resolve-BuddyBinary([string] $RustDir, [bool] $UseRelease) {
    $exe = if ($IsWindows) { 'buddy.exe' } else { 'buddy' }
    $profileDir = if ($UseRelease) { 'release' } else { 'debug' }

    Push-Location $RustDir
    try {
        $targetDir = (& cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
    }
    finally {
        Pop-Location
    }

    if (-not $targetDir) { $targetDir = Join-Path $RustDir 'target' }
    return Join-Path (Join-Path $targetDir $profileDir) $exe
}

function Test-UsesLocalConvex([string] $OverrideUrl) {
    if (-not $OverrideUrl) { return $true }
    $uri = $null
    if (-not [System.Uri]::TryCreate($OverrideUrl, [System.UriKind]::Absolute, [ref] $uri)) {
        return $false
    }
    return ($uri.Host -in @('127.0.0.1', 'localhost')) -and ($uri.Port -eq $script:ConvexApiPort)
}

function Invoke-Main {
    param(
        [bool] $UseRelease,
        [bool] $SkipBuild,
        [bool] $RunSetup,
        [bool] $LeaveConvexRunning,
        [string] $OverrideConvexUrl,
        [string] $OverrideConfigPath,
        [string] $RustLogLevel,
        [int] $TimeoutSeconds
    )

    Assert-NativePrerequisite
    $rustDir = Join-Path $PSScriptRoot 'rust'
    $manageLocalConvex = Test-UsesLocalConvex -OverrideUrl $OverrideConvexUrl
    $convex = $null
    $appExit = 1

    Push-Location $PSScriptRoot
    try {
        if ($manageLocalConvex) {
            Initialize-LocalEnvFile -RepoRoot $PSScriptRoot
            Invoke-RepoSetupIfNeeded -RepoRoot $PSScriptRoot -RunSetup $RunSetup

            if (Test-PortOpen -Port $script:ConvexApiPort) {
                Write-LauncherStep "Using the Convex server already running on port $script:ConvexApiPort." 'Green'
            }
            else {
                $convex = Start-ConvexServer -RepoRoot $PSScriptRoot
            }
        }

        $binary = Resolve-BuddyBinary -RustDir $rustDir -UseRelease $UseRelease
        if ($SkipBuild -and (Test-Path $binary)) {
            Write-LauncherStep "Skipping build; using existing binary: $binary" 'Green'
        }
        else {
            if ($SkipBuild) {
                Write-LauncherStep "No prebuilt binary found at $binary; building..." 'Yellow'
            }
            $profileArgs = if ($UseRelease) { @('--release') } else { @() }
            Write-LauncherStep "Building buddy-app ($(if ($UseRelease) { 'release' } else { 'debug' }))..."
            Push-Location $rustDir
            try {
                & cargo build -p buddy-app @profileArgs
                if ($LASTEXITCODE -ne 0) {
                    throw "cargo build failed with exit code $LASTEXITCODE"
                }
            }
            finally {
                Pop-Location
            }
        }

        if ($convex) {
            Wait-ConvexReady -Process $convex -TimeoutSeconds $TimeoutSeconds
            Write-LauncherStep 'Convex functions ready.' 'Green'
        }

        if ($OverrideConvexUrl) { $env:BUDDY_CONVEX_URL = $OverrideConvexUrl }
        if ($OverrideConfigPath) { $env:BUDDY_CONFIG_PATH = $OverrideConfigPath }
        if (-not $env:RUST_LOG) { $env:RUST_LOG = $RustLogLevel }

        Write-LauncherStep "Launching native Buddy ($binary)..." 'Green'
        if ($UseRelease -and $IsWindows) {
            # Release builds use windows_subsystem = "windows", so direct & invocation
            # returns immediately instead of waiting for the window to close.
            $proc = Start-Process -FilePath $binary -WorkingDirectory $PSScriptRoot -Wait -PassThru
            $appExit = $proc.ExitCode
        }
        else {
            & $binary
            $appExit = $LASTEXITCODE
        }
    }
    finally {
        if ($convex -and -not $LeaveConvexRunning) { Stop-ConvexServer -Process $convex }
        elseif ($convex) { Write-LauncherStep "Convex left running (PID $($convex.Id))." 'Yellow' }
        Pop-Location
    }

    exit $appExit
}

# Dot-sourcing the script (`. ./run.ps1`) loads the functions without running it.
if ($MyInvocation.InvocationName -ne '.') {
    Invoke-Main `
        -UseRelease $Release.IsPresent `
        -SkipBuild $NoBuild.IsPresent `
        -RunSetup $Setup.IsPresent `
        -LeaveConvexRunning $KeepConvex.IsPresent `
        -OverrideConvexUrl $ConvexUrl `
        -OverrideConfigPath $ConfigPath `
        -RustLogLevel $LogLevel `
        -TimeoutSeconds $ConvexTimeoutSeconds
}

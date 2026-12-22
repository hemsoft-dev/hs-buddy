#!/usr/bin/env pwsh
#Requires -Version 7.0
<#
.SYNOPSIS
  Start the native Rust (GPUI) Buddy app together with its local Convex backend.

.DESCRIPTION
  Reuses a running local Convex dev server started for this checkout (or pass
  `-ConvexUrl` to connect to an external server). Otherwise it starts
  `bun run convex:dev` non-interactively (no prompts) while building `buddy-app`,
  waits until Convex reports its functions ready, launches Buddy, and stops that
  Convex server again when the app exits.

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
    if ((Test-Path -LiteralPath $cargoBin) -and ($env:PATH -notlike "*$cargoBin*")) {
        $env:PATH = "$cargoBin$([IO.Path]::PathSeparator)$env:PATH"
    }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw 'cargo not found. Install Rust (https://rustup.rs), then re-open the shell.'
    }
}

function Get-RustHostTargetTriple([string] $RustDir = '') {
    $rustcCmd = Get-Command rustc -ErrorAction SilentlyContinue
    if (-not $rustcCmd) { return $null }
    $pushed = $false
    if ($RustDir -and (Test-Path -LiteralPath $RustDir -PathType Container)) {
        Push-Location -LiteralPath $RustDir
        $pushed = $true
    }
    try {
        $out = (& $rustcCmd.Source -vV 2>$null) -join "`n"
    }
    finally {
        if ($pushed) { Pop-Location }
    }
    $match = [regex]::Match($out, '(?m)^host:\s*(\S+)\s*$')
    if ($match.Success) { return $match.Groups[1].Value.Trim() }
    return $null
}

function Select-HostBuddyExecutable([string[]] $Executables, [string] $HostTriple) {
    $candidates = @($Executables | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    if ($candidates.Count -eq 0) { return $null }
    if ($candidates.Count -eq 1) { return $candidates[0] }

    if ($HostTriple) {
        $escapedHost = [regex]::Escape($HostTriple)
        foreach ($candidate in $candidates) {
            $forward = $candidate -replace '\\', '/'
            if ($forward -match "/$escapedHost/(?:debug|release)/") {
                return $candidate
            }
        }
    }

    # Prefer the default (non-cross-compiled) target/<profile>/buddy executable over
    # foreign target/<triple>/<profile>/buddy artifacts when present.
    foreach ($candidate in $candidates) {
        $forward = $candidate -replace '\\', '/'
        if ($forward -match '/target/(?:debug|release)/buddy(?:\.exe)?$') {
            return $candidate
        }
    }

    return $candidates[0]
}

function Resolve-CargoBuildTarget([string] $RustDir) {
    if ($env:CARGO_BUILD_TARGET) {
        return $env:CARGO_BUILD_TARGET.Trim()
    }

    $hostTriple = Get-RustHostTargetTriple -RustDir $RustDir
    $candidates = [System.Collections.Generic.List[string]]::new()
    $resolvedRustDir = Resolve-Path -LiteralPath $RustDir -ErrorAction SilentlyContinue
    $cursor = if ($resolvedRustDir) { $resolvedRustDir.Path } else { $RustDir }
    while ($cursor) {
        # Cargo prefers extensionless `.cargo/config` over `.cargo/config.toml` in the same directory.
        $candidates.Add((Join-Path $cursor '.cargo/config'))
        $candidates.Add((Join-Path $cursor '.cargo/config.toml'))
        $parent = Split-Path -Path $cursor -Parent
        if (-not $parent -or $parent -eq $cursor) { break }
        $cursor = $parent
    }

    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
    $candidates.Add((Join-Path $cargoHome 'config'))
    $candidates.Add((Join-Path $cargoHome 'config.toml'))

    foreach ($configPath in $candidates) {
        if (-not (Test-Path -LiteralPath $configPath)) { continue }
        $inBuild = $false
        foreach ($rawLine in [IO.File]::ReadLines($configPath)) {
            $line = ($rawLine -replace '#.*$', '').Trim()
            if (-not $line) { continue }
            if ($line -match '^\[(.+)\]$') {
                $inBuild = ($Matches[1].Trim() -eq 'build')
                continue
            }
            if ($inBuild -and $line -match '^target\s*=\s*["'']([^"'']+)["'']$') {
                return $Matches[1].Trim()
            }
            if ($inBuild -and $line -match '^target\s*=\s*\[(.*)\]$') {
                $triples = @([regex]::Matches($Matches[1], '["'']([^"'']+)["'']') | ForEach-Object { $_.Groups[1].Value.Trim() })
                if ($hostTriple -and ($triples -contains $hostTriple)) {
                    return $hostTriple
                }
                if ($triples.Count -gt 0) {
                    return $triples[0]
                }
            }
        }
    }

    return $null
}

function Resolve-BuddyBinary([string] $RustDir, [bool] $UseRelease) {
    $exe = if ($IsWindows) { 'buddy.exe' } else { 'buddy' }
    $profileDir = if ($UseRelease) { 'release' } else { 'debug' }

    Push-Location -LiteralPath $RustDir
    try {
        $targetDir = (& cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
    }
    finally {
        Pop-Location
    }

    if (-not $targetDir) { $targetDir = Join-Path $RustDir 'target' }
    $triple = Resolve-CargoBuildTarget -RustDir $RustDir
    $baseDir = if ($triple) { Join-Path $targetDir $triple } else { $targetDir }
    return Join-Path (Join-Path $baseDir $profileDir) $exe
}

function Invoke-CargoBuildBuddy([string] $RustDir, [bool] $UseRelease) {
    $profileArgs = if ($UseRelease) { @('--release') } else { @() }
    Write-LauncherStep "Building buddy-app ($(if ($UseRelease) { 'release' } else { 'debug' }))..."
    $builtExes = [System.Collections.Generic.List[string]]::new()
    Push-Location -LiteralPath $RustDir
    try {
        & cargo build -p buddy-app @profileArgs --message-format=json-render-diagnostics | ForEach-Object {
            if ($_ -and $_.StartsWith('{')) {
                try {
                    $msg = $_ | ConvertFrom-Json -ErrorAction Stop
                    if ($msg.reason -eq 'compiler-artifact' -and $msg.target.name -eq 'buddy' -and $msg.executable) {
                        $builtExes.Add([string]$msg.executable)
                    }
                }
                catch {
                    Write-Verbose "Ignoring non-JSON cargo line: $_"
                }
            }
        }
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE"
        }
    }
    finally {
        Pop-Location
    }
    return (Select-HostBuddyExecutable -Executables @($builtExes) -HostTriple (Get-RustHostTargetTriple -RustDir $RustDir))
}

function Test-UsesLocalConvex([string] $Url) {
    # Any explicit URL (-ConvexUrl or inherited BUDDY_CONVEX_URL), including a
    # user-managed loopback backend, skips launcher-managed Convex startup.
    return [string]::IsNullOrWhiteSpace($Url)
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
    $effectiveConvexUrl = if ($OverrideConvexUrl) {
        $OverrideConvexUrl
    }
    elseif ($env:BUDDY_CONVEX_URL) {
        $env:BUDDY_CONVEX_URL
    }
    else {
        $env:VITE_CONVEX_URL
    }
    $manageLocalConvex = Test-UsesLocalConvex -Url $effectiveConvexUrl
    $convex = $null
    $appExit = 1

    $savedEnv = @{
        'BUDDY_CONVEX_URL'  = [Environment]::GetEnvironmentVariable('BUDDY_CONVEX_URL', 'Process')
        'BUDDY_CONFIG_PATH' = [Environment]::GetEnvironmentVariable('BUDDY_CONFIG_PATH', 'Process')
        'RUST_LOG'          = [Environment]::GetEnvironmentVariable('RUST_LOG', 'Process')
    }

    Push-Location -LiteralPath $PSScriptRoot
    $leaseRegistered = $false
    try {
        if ($RunSetup) {
            Invoke-RepoSetupIfNeeded -RepoRoot $PSScriptRoot -RunSetup $true
        }

        $resolvedEndpoint = $null
        if ($manageLocalConvex) {
            $runningCheckout = Find-RunningCheckoutConvexEndpoint -RepoRoot $PSScriptRoot
            if ($runningCheckout) {
                $resolvedEndpoint = $runningCheckout
                Write-LauncherStep "Using this checkout's running Convex server ($($resolvedEndpoint.ApiUrl))." 'Green'
            }
            else {
                $deployment = Resolve-LocalConvexDeployment -RepoRoot $PSScriptRoot
                if (-not $RunSetup) {
                    Invoke-RepoSetupIfNeeded -RepoRoot $PSScriptRoot -RunSetup $false
                }

                $session = Enter-ManagedConvexSession -RepoRoot $PSScriptRoot -Deployment $deployment -TimeoutSeconds $TimeoutSeconds
                $leaseRegistered = $session.LeaseRegistered
                $convex = $session.StartedServer
                $resolvedEndpoint = $session.Endpoint
            }
        }

        $binary = Resolve-BuddyBinary -RustDir $rustDir -UseRelease $UseRelease
        if ($SkipBuild -and (Test-Path -LiteralPath $binary)) {
            Write-LauncherStep "Skipping build; using existing binary: $binary" 'Green'
        }
        else {
            if ($SkipBuild) {
                Write-LauncherStep "No prebuilt binary found at $binary; building..." 'Yellow'
            }
            $builtBinary = Invoke-CargoBuildBuddy -RustDir $rustDir -UseRelease $UseRelease
            if ($builtBinary) { $binary = $builtBinary }
        }

        if ($convex) {
            $resolvedEndpoint = Wait-ConvexReady -Server $convex -TimeoutSeconds $TimeoutSeconds
            Write-LauncherStep "Convex functions ready ($($resolvedEndpoint.ApiUrl))." 'Green'
        }

        if ($resolvedEndpoint) {
            $env:BUDDY_CONVEX_URL = $resolvedEndpoint.ApiUrl
        }
        elseif ($effectiveConvexUrl) {
            $env:BUDDY_CONVEX_URL = $effectiveConvexUrl
        }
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

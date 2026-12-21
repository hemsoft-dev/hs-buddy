# Shared local Convex dev-server lifecycle helpers for root launcher scripts.
# Dot-source from a root script: . (Join-Path $PSScriptRoot 'scripts/lib/ConvexLauncher.ps1')

. (Join-Path $PSScriptRoot 'PortUtils.ps1')

$script:ConvexApiPort = 3210
$script:ConvexLog = Join-Path ([IO.Path]::GetTempPath()) 'hs-buddy-convex-dev.log'
$script:ConvexErrLog = Join-Path ([IO.Path]::GetTempPath()) 'hs-buddy-convex-dev.err.log'
$script:ConvexStdin = Join-Path ([IO.Path]::GetTempPath()) 'hs-buddy-convex-dev.stdin'
$script:ConvexEnvFile = Join-Path ([IO.Path]::GetTempPath()) 'hs-buddy-convex-local.env'
$script:ConvexBlockedEnvVars = @(
    'CONVEX_DEPLOY_KEY'
    'CONVEX_DEPLOYMENT'
    'CONVEX_URL'
    'CONVEX_SELF_HOSTED_URL'
    'CONVEX_SELF_HOSTED_ADMIN_KEY'
)

function Get-LocalConvexUrl {
    return "http://127.0.0.1:$script:ConvexApiPort"
}

function Get-LocalConvexSiteUrl {
    return "http://127.0.0.1:$($script:ConvexApiPort + 1)"
}

function Write-LauncherStep([string] $Message, [string] $Color = 'Cyan') {
    Write-Host $Message -ForegroundColor $Color
}

function Assert-BunPrerequisite {
    if (-not (Get-Command bun -ErrorAction SilentlyContinue)) {
        throw 'bun not found. Install Bun (https://bun.sh), then re-open the shell.'
    }
}

function Format-LocalConvexEnvContent {
    return @(
        '# Deployment used by `npx convex dev`'
        'CONVEX_DEPLOYMENT=anonymous:anonymous-hs-buddy'
        ''
        "VITE_CONVEX_URL=$(Get-LocalConvexUrl)"
        ''
        "VITE_CONVEX_SITE_URL=$(Get-LocalConvexSiteUrl)"
        ''
    ) -join "`n"
}

function Initialize-LocalEnvFile([string] $RepoRoot) {
    $envPath = Join-Path $RepoRoot '.env.local'
    if (Test-Path $envPath) {
        # Never modify an existing .env.local; local launches override it
        # non-destructively via --env-file in Start-ConvexServer.
        return
    }
    Write-LauncherStep 'Creating .env.local for local anonymous Convex backend...' 'Yellow'
    [IO.File]::WriteAllText($envPath, (Format-LocalConvexEnvContent), [System.Text.UTF8Encoding]::new($false))
}

function Write-LocalConvexEnvFile {
    [IO.File]::WriteAllText($script:ConvexEnvFile, (Format-LocalConvexEnvContent), [System.Text.UTF8Encoding]::new($false))
    return $script:ConvexEnvFile
}

function Invoke-RepoSetupIfNeeded([string] $RepoRoot, [bool] $RunSetup) {
    if ($RunSetup -or -not (Test-Path (Join-Path $RepoRoot 'node_modules'))) {
        Write-LauncherStep 'Running bun run setup...'
        & bun run setup
        if ($LASTEXITCODE -ne 0) {
            throw "bun run setup failed with exit code $LASTEXITCODE"
        }
    }
}

function Format-PortOwnerSummary([int] $Port) {
    $pids = @(Get-PortOwner -Port $Port)
    if ($pids.Count -eq 0) {
        return 'unknown process'
    }
    $parts = foreach ($processId in $pids) {
        $proc = Get-Process -Id $processId -ErrorAction SilentlyContinue
        if ($proc) { "$($proc.ProcessName) (PID $processId)" } else { "PID $processId" }
    }
    return ($parts -join ', ')
}

function Start-ConvexServer([string] $RepoRoot) {
    # A local backend left behind with no dev watcher keeps the dashboard port alive
    # but never serves the API; clear only orphaned convex-local-backend processes.
    $orphan = Get-Process -Name 'convex-local-backend' -ErrorAction SilentlyContinue
    if ($orphan) {
        Write-LauncherStep "Stopping orphaned convex-local-backend (PID $($orphan.Id -join ', '))..." 'Yellow'
        $orphan | Stop-Process -Force
        Start-Sleep -Seconds 2
    }

    if (-not (Test-PortBindable -Port $script:ConvexApiPort)) {
        $owner = Format-PortOwnerSummary -Port $script:ConvexApiPort
        throw ("Port $script:ConvexApiPort is already in use by $owner. " +
            'Stop that process or point Buddy at a different Convex URL instead of letting the launcher terminate unrelated services.')
    }

    foreach ($file in $script:ConvexLog, $script:ConvexErrLog) {
        if (Test-Path $file) { Remove-Item $file -Force }
    }

    # Give Convex an empty stdin instead of this console. With a console it sees a TTY
    # and can stop at an interactive question (such as "link this deployment to your
    # account?") when a Convex cloud session exists in ~/.convex/config.json. Without
    # a TTY it runs non-interactively against the isolated anonymous local env file.
    Set-Content -Path $script:ConvexStdin -Value $null -NoNewline
    $envFile = Write-LocalConvexEnvFile

    Write-LauncherStep "Starting local Convex server (log: $script:ConvexErrLog)..."
    $bun = (Get-Command bun).Source

    # Scrub cloud/remote Convex environment variables from the child process so a
    # local launch can never target or deploy to Convex Cloud, then restore them.
    $savedEnv = @{}
    foreach ($name in $script:ConvexBlockedEnvVars) {
        $savedEnv[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        [Environment]::SetEnvironmentVariable($name, $null, 'Process')
    }
    try {
        return Start-Process -FilePath $bun -ArgumentList 'run', 'convex:dev', '--', '--env-file', $envFile `
            -WorkingDirectory $RepoRoot -NoNewWindow -PassThru `
            -RedirectStandardInput $script:ConvexStdin `
            -RedirectStandardOutput $script:ConvexLog -RedirectStandardError $script:ConvexErrLog
    }
    finally {
        foreach ($entry in $savedEnv.GetEnumerator()) {
            [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value, 'Process')
        }
    }
}

function Get-ConvexLogText {
    $text = foreach ($file in $script:ConvexLog, $script:ConvexErrLog) {
        if (Test-Path $file) { Get-Content $file -Raw -ErrorAction SilentlyContinue }
    }
    return ($text -join "`n")
}

function Wait-ConvexReady([System.Diagnostics.Process] $Process, [int] $TimeoutSeconds) {
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        if ($Process.HasExited) {
            throw "Convex dev server exited (code $($Process.ExitCode)) before it was ready.`n$(Get-ConvexLogText)"
        }
        $text = Get-ConvexLogText
        if ($text -match 'Convex functions ready') { return }
        # Convex prompts start a line with "? "; nobody can answer them here.
        $question = [regex]::Match($text, '(?m)^\? .*(\r?\n(?!\s*$).*)?')
        if ($question.Success) {
            $plain = $question.Value -replace "$([char]27)\[[0-9;]*[A-Za-z]", ''
            throw ("Convex is asking a question this script can't answer:`n  $plain`n" +
                "Check $script:ConvexLog and $script:ConvexErrLog.")
        }
        Start-Sleep -Milliseconds 500
    }
    throw "Convex was not ready after $TimeoutSeconds s. See $script:ConvexLog and $script:ConvexErrLog."
}

function Stop-ConvexServer([System.Diagnostics.Process] $Process) {
    if (-not $Process -or $Process.HasExited) { return }
    Write-LauncherStep 'Stopping the Convex dev server this script started...'
    if ($IsWindows) {
        # Process.Kill($true) ends bun but leaves its node child and the
        # convex-local-backend running on Windows; taskkill /T ends the whole tree.
        & taskkill.exe /PID $Process.Id /T /F 2>&1 | Out-Null
    }
    else {
        try { $Process.Kill($true) } catch { Write-Verbose "Convex process already gone: $_" }
    }
    $Process.WaitForExit(10000) | Out-Null
}

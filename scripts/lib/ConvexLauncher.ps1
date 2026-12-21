# Shared local Convex dev-server lifecycle helpers for root launcher scripts.
# Dot-source from a root script: . (Join-Path $PSScriptRoot 'scripts/lib/ConvexLauncher.ps1')

. (Join-Path $PSScriptRoot 'PortUtils.ps1')

$script:ConvexApiPort = 3210
$script:ConvexLog = Join-Path ([IO.Path]::GetTempPath()) 'hs-buddy-convex-dev.log'
$script:ConvexErrLog = Join-Path ([IO.Path]::GetTempPath()) 'hs-buddy-convex-dev.err.log'
$script:ConvexStdin = Join-Path ([IO.Path]::GetTempPath()) 'hs-buddy-convex-dev.stdin'

function Write-LauncherStep([string] $Message, [string] $Color = 'Cyan') {
    Write-Host $Message -ForegroundColor $Color
}

function Assert-BunPrerequisite {
    if (-not (Get-Command bun -ErrorAction SilentlyContinue)) {
        throw 'bun not found. Install Bun (https://bun.sh), then re-open the shell.'
    }
}

function Test-LocalConvexEndpoint([string] $Value, [int] $ExpectedPort) {
    $trimmed = $Value.Trim().Trim('"').Trim("'")
    $uri = $null
    if (-not [System.Uri]::TryCreate($trimmed, [System.UriKind]::Absolute, [ref] $uri)) {
        return $false
    }
    return ($uri.Scheme -eq 'http') -and ($uri.Host -in @('127.0.0.1', 'localhost')) -and ($uri.Port -eq $ExpectedPort)
}

function Initialize-LocalEnvFile([string] $RepoRoot) {
    $envPath = Join-Path $RepoRoot '.env.local'
    $defaults = [ordered]@{
        'CONVEX_DEPLOYMENT'   = 'anonymous:anonymous-hs-buddy'
        'VITE_CONVEX_URL'     = 'http://127.0.0.1:3210'
        'VITE_CONVEX_SITE_URL' = 'http://127.0.0.1:3211'
    }

    if (-not (Test-Path $envPath)) {
        Write-LauncherStep 'Creating .env.local for local anonymous Convex backend...' 'Yellow'
        $content = @(
            '# Deployment used by `npx convex dev`'
            "CONVEX_DEPLOYMENT=$($defaults['CONVEX_DEPLOYMENT'])"
            ''
            "VITE_CONVEX_URL=$($defaults['VITE_CONVEX_URL'])"
            ''
            "VITE_CONVEX_SITE_URL=$($defaults['VITE_CONVEX_SITE_URL'])"
            ''
        ) -join "`n"
        [IO.File]::WriteAllText($envPath, $content, [System.Text.UTF8Encoding]::new($false))
        return
    }

    $raw = [IO.File]::ReadAllText($envPath)
    $eol = if ($raw.Contains("`r`n")) { "`r`n" } else { "`n" }
    $lines = [System.Collections.Generic.List[string]]::new()
    if ($raw.Length -gt 0) {
        $split = $raw -split "`r?`n"
        # Preserve trailing newline without adding an extra blank entry on rewrite.
        $endIndex = $split.Length
        if ($endIndex -gt 0 -and $split[$endIndex - 1] -eq '' -and ($raw.EndsWith("`n") -or $raw.EndsWith("`r"))) {
            $endIndex--
        }
        for ($i = 0; $i -lt $endIndex; $i++) {
            $lines.Add($split[$i])
        }
    }

    $seen = @{}
    $changed = $false
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $line = $lines[$i]
        $match = [regex]::Match($line, '^\s*(?:export\s+)?(CONVEX_DEPLOYMENT|VITE_CONVEX_URL|VITE_CONVEX_SITE_URL)\s*=(.*)$')
        if (-not $match.Success) { continue }

        $key = $match.Groups[1].Value
        $val = $match.Groups[2].Value
        $seen[$key] = $true

        $isValid = switch ($key) {
            'CONVEX_DEPLOYMENT' { $val.Trim().Trim('"').Trim("'") -match '^anonymous:[A-Za-z0-9._-]+$' }
            'VITE_CONVEX_URL' { Test-LocalConvexEndpoint -Value $val -ExpectedPort $script:ConvexApiPort }
            'VITE_CONVEX_SITE_URL' { Test-LocalConvexEndpoint -Value $val -ExpectedPort ($script:ConvexApiPort + 1) }
        }
        if (-not $isValid) {
            $lines[$i] = "$key=$($defaults[$key])"
            $changed = $true
        }
    }

    foreach ($key in $defaults.Keys) {
        if (-not $seen.ContainsKey($key)) {
            $lines.Add("$key=$($defaults[$key])")
            $changed = $true
        }
    }

    if ($changed) {
        Write-LauncherStep 'Updating .env.local Convex entries for local anonymous backend (preserving other variables)...' 'Yellow'
        [IO.File]::WriteAllText($envPath, ($lines -join $eol) + $eol, [System.Text.UTF8Encoding]::new($false))
    }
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

function Start-ConvexServer([string] $RepoRoot) {
    # A local backend left behind with no dev watcher keeps the dashboard port alive
    # but never serves the API; clear it the same way scripts/runServer.ps1 does.
    $orphan = Get-Process -Name 'convex-local-backend' -ErrorAction SilentlyContinue
    if ($orphan) {
        Write-LauncherStep "Stopping orphaned convex-local-backend (PID $($orphan.Id -join ', '))..." 'Yellow'
        $orphan | Stop-Process -Force
        Start-Sleep -Seconds 2
    }

    Stop-PortOwner -Port $script:ConvexApiPort -Label "Convex port $script:ConvexApiPort"

    foreach ($file in $script:ConvexLog, $script:ConvexErrLog) {
        if (Test-Path $file) { Remove-Item $file -Force }
    }

    # Give Convex an empty stdin instead of this console. With a console it sees a TTY
    # and can stop at an interactive question (such as "link this deployment to your
    # account?") when a Convex cloud session exists in ~/.convex/config.json. Without
    # a TTY it runs non-interactively against the configured anonymous local backend.
    Set-Content -Path $script:ConvexStdin -Value $null -NoNewline

    Write-LauncherStep "Starting local Convex server (log: $script:ConvexErrLog)..."
    $bun = (Get-Command bun).Source
    return Start-Process -FilePath $bun -ArgumentList 'run', 'convex:dev' `
        -WorkingDirectory $RepoRoot -NoNewWindow -PassThru `
        -RedirectStandardInput $script:ConvexStdin `
        -RedirectStandardOutput $script:ConvexLog -RedirectStandardError $script:ConvexErrLog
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

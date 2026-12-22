# Shared local Convex dev-server lifecycle helpers for root launcher scripts.
# Dot-source from a root script: . (Join-Path $PSScriptRoot 'scripts/lib/ConvexLauncher.ps1')

. (Join-Path $PSScriptRoot 'PortUtils.ps1')

$script:ConvexApiPort = 3210
$script:ConvexLog = Join-Path ([IO.Path]::GetTempPath()) 'hs-buddy-convex-dev.log'
$script:ConvexErrLog = Join-Path ([IO.Path]::GetTempPath()) 'hs-buddy-convex-dev.err.log'
$script:ConvexStdin = Join-Path ([IO.Path]::GetTempPath()) 'hs-buddy-convex-dev.stdin'
$script:ConvexBlockedEnvVars = @(
    'CONVEX_DEPLOY_KEY'
    'CONVEX_DEPLOYMENT'
    'CONVEX_URL'
    'CONVEX_SELF_HOSTED_URL'
    'CONVEX_SELF_HOSTED_ADMIN_KEY'
)

function Get-LocalConvexUrl([int] $Port = $script:ConvexApiPort) {
    return "http://127.0.0.1:$Port"
}

function Get-LocalConvexSiteUrl([int] $Port = ($script:ConvexApiPort + 1)) {
    return "http://127.0.0.1:$Port"
}

function Write-LauncherStep([string] $Message, [string] $Color = 'Cyan') {
    Write-Host $Message -ForegroundColor $Color
}

function Assert-BunPrerequisite {
    if (-not (Get-Command bun -ErrorAction SilentlyContinue)) {
        throw 'bun not found. Install Bun (https://bun.sh), then re-open the shell.'
    }
}

function Get-NormalizedRepoRoot([string] $RepoRoot) {
    $resolved = Resolve-Path -Path $RepoRoot -ErrorAction SilentlyContinue
    if ($resolved) { return $resolved.Path }
    return [IO.Path]::GetFullPath($RepoRoot)
}

function Get-RepoHash([string] $RepoRoot) {
    $normalized = (Get-NormalizedRepoRoot -RepoRoot $RepoRoot).ToLowerInvariant()
    $bytes = [Text.Encoding]::UTF8.GetBytes($normalized)
    $hash = [Security.Cryptography.SHA256]::HashData($bytes)
    return ([BitConverter]::ToString($hash) -replace '-', '').Substring(0, 12).ToLowerInvariant()
}

function Get-ConvexReceiptPath([string] $RepoRoot) {
    return Join-Path ([IO.Path]::GetTempPath()) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).json"
}

function Get-ConvexEnvFilePath([string] $RepoRoot) {
    return Join-Path ([IO.Path]::GetTempPath()) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).env"
}

function Get-DefaultAnonymousDeploymentName([string] $RepoRoot) {
    $leaf = Split-Path -Leaf (Get-NormalizedRepoRoot -RepoRoot $RepoRoot)
    $slug = ($leaf -replace '[^A-Za-z0-9_-]', '-').Trim('-')
    if (-not $slug) { $slug = 'hs-buddy' }
    return "anonymous:anonymous-$slug"
}

function Read-EnvFileValues([string] $Path) {
    $values = @{}
    if (-not (Test-Path $Path)) { return $values }
    foreach ($line in [IO.File]::ReadLines($Path)) {
        $match = [regex]::Match($line, '^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=(.*)$')
        if (-not $match.Success) { continue }
        $key = $match.Groups[1].Value
        $raw = $match.Groups[2].Value.Trim()
        # Strip matching single/double quotes or trailing unquoted comments.
        if (($raw.StartsWith('"') -and $raw.EndsWith('"')) -or ($raw.StartsWith("'") -and $raw.EndsWith("'"))) {
            $raw = $raw.Substring(1, $raw.Length - 2)
        }
        else {
            $raw = ($raw -replace '\s+#.*$', '').Trim()
        }
        $values[$key] = $raw
    }
    return $values
}

function Test-LoopbackHttpUrl([string] $Value) {
    if (-not $Value) { return $false }
    $uri = $null
    if (-not [System.Uri]::TryCreate($Value.Trim(), [System.UriKind]::Absolute, [ref] $uri)) {
        return $false
    }
    return ($uri.Scheme -eq 'http') -and ($uri.Host -in @('127.0.0.1', 'localhost')) -and ($uri.Port -gt 0)
}

function Format-LocalConvexEnvContent([string] $Deployment) {
    return @(
        '# Deployment used by `npx convex dev`'
        "CONVEX_DEPLOYMENT=$Deployment"
        ''
        "VITE_CONVEX_URL=$(Get-LocalConvexUrl)"
        ''
        "VITE_CONVEX_SITE_URL=$(Get-LocalConvexSiteUrl)"
        ''
    ) -join "`n"
}

function Resolve-LocalConvexDeployment([string] $RepoRoot) {
    $envPath = Join-Path $RepoRoot '.env.local'
    if (-not (Test-Path $envPath)) {
        $deployment = Get-DefaultAnonymousDeploymentName -RepoRoot $RepoRoot
        Write-LauncherStep "Creating .env.local for local anonymous Convex backend ($deployment)..." 'Yellow'
        [IO.File]::WriteAllText($envPath, (Format-LocalConvexEnvContent -Deployment $deployment), [System.Text.UTF8Encoding]::new($false))
        return $deployment
    }

    $existing = Read-EnvFileValues -Path $envPath
    $configured = $existing['CONVEX_DEPLOYMENT']
    if (-not $configured) {
        return (Get-DefaultAnonymousDeploymentName -RepoRoot $RepoRoot)
    }

    if ($configured -match '^anonymous:[A-Za-z0-9._-]+$') {
        return $configured
    }

    throw ("This checkout's .env.local configures CONVEX_DEPLOYMENT=$configured rather than an anonymous local deployment. " +
        'Starting an anonymous local backend in the same checkout can overwrite a linked local deployment state. ' +
        'Either start that backend explicitly with `bun run convex:dev` and pass `-ConvexUrl <url>`, or move/remove .env.local to use an anonymous local backend.')
}

function Write-LocalConvexEnvFile([string] $RepoRoot, [string] $Deployment) {
    $envFile = Get-ConvexEnvFilePath -RepoRoot $RepoRoot
    [IO.File]::WriteAllText($envFile, (Format-LocalConvexEnvContent -Deployment $Deployment), [System.Text.UTF8Encoding]::new($false))
    return $envFile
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

function Format-StartProcessArgument([string[]] $Arguments) {
    if (-not $IsWindows) { return $Arguments }
    return @(foreach ($arg in $Arguments) {
        if ($arg -match '[\s"]') {
            '"' + ($arg -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"'
        }
        else {
            $arg
        }
    })
}

function Get-ProcessInfoWithCommandLine([int[]] $ProcessIds, [string] $ProcessName) {
    $results = [System.Collections.Generic.List[pscustomobject]]::new()
    if ($IsWindows) {
        $filter = if ($ProcessIds -and $ProcessIds.Count -gt 0) {
            ($ProcessIds | ForEach-Object { "ProcessId = $_" }) -join ' OR '
        }
        elseif ($ProcessName) {
            "Name = '$ProcessName.exe' OR Name = '$ProcessName'"
        }
        else {
            return $results
        }
        $procs = Get-CimInstance -ClassName Win32_Process -Filter $filter -ErrorAction SilentlyContinue
        foreach ($p in $procs) {
            $results.Add([pscustomobject]@{
                Id              = [int]$p.ProcessId
                ParentProcessId = [int]$p.ParentProcessId
                Name            = [string]$p.Name
                CommandLine     = [string]$p.CommandLine
            })
        }
        return $results
    }

    $psArgs = if ($ProcessIds -and $ProcessIds.Count -gt 0) {
        @('-ww', '-o', 'pid=,ppid=,comm=,args=', '-p', ($ProcessIds -join ','))
    }
    elseif ($ProcessName) {
        @('-ww', '-o', 'pid=,ppid=,comm=,args=', '-C', $ProcessName)
    }
    else {
        return $results
    }
    foreach ($line in (& ps @psArgs 2>$null)) {
        if ($line -match '^\s*(\d+)\s+(\d+)\s+(\S+)\s+(.*)$') {
            $results.Add([pscustomobject]@{
                Id              = [int]$Matches[1]
                ParentProcessId = [int]$Matches[2]
                Name            = $Matches[3]
                CommandLine     = $Matches[4]
            })
        }
    }
    return $results
}

function Test-CommandLineMatchesDeployment([string] $CommandLine, [string] $Deployment) {
    if (-not $CommandLine -or -not $Deployment) { return $false }
    $suffix = $Deployment -replace '^anonymous:', ''
    if (-not $suffix) { return $false }
    $escaped = [regex]::Escape($suffix)
    return ($CommandLine -match "(^|[\\/\s`"'])$escaped($|[\\/\s`"'])")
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

function Get-ReusableLocalConvexEndpoint([string] $RepoRoot, [string] $Deployment) {
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    $receiptPath = Get-ConvexReceiptPath -RepoRoot $RepoRoot
    if (Test-Path $receiptPath) {
        try {
            $receipt = Get-Content -Path $receiptPath -Raw | ConvertFrom-Json -ErrorAction Stop
            $alive = $receipt.pid -and (Get-Process -Id ([int]$receipt.pid) -ErrorAction SilentlyContinue)
            if ($alive -and $receipt.repoRoot -eq $normalizedRoot -and $receipt.deployment -eq $Deployment -and (Test-LoopbackHttpUrl -Value $receipt.apiUrl)) {
                $uri = [System.Uri]$receipt.apiUrl
                if (Test-PortOpen -Port $uri.Port -Address $uri.Host) {
                    return [pscustomobject]@{
                        ApiUrl  = [string]$receipt.apiUrl
                        SiteUrl = if (Test-LoopbackHttpUrl -Value $receipt.siteUrl) { [string]$receipt.siteUrl } else { Get-LocalConvexSiteUrl -Port ($uri.Port + 1) }
                    }
                }
            }
        }
        catch {
            Write-Verbose "Ignoring unreadable Convex receipt ${receiptPath}: $_"
        }
    }

    if (Test-PortOpen -Port $script:ConvexApiPort) {
        $ownerPids = @(Get-PortOwner -Port $script:ConvexApiPort)
        $ownerInfo = Get-ProcessInfoWithCommandLine -ProcessIds $ownerPids
        $matching = $ownerInfo | Where-Object {
            ($_.Name -match '^convex-local-backend(\.exe)?$') -and
            (Test-CommandLineMatchesDeployment -CommandLine $_.CommandLine -Deployment $Deployment)
        }
        if ($matching) {
            return [pscustomobject]@{
                ApiUrl  = Get-LocalConvexUrl -Port $script:ConvexApiPort
                SiteUrl = Get-LocalConvexSiteUrl -Port ($script:ConvexApiPort + 1)
            }
        }
    }

    return $null
}

function Stop-OwnedOrphanConvexBackend([string] $Deployment) {
    $backends = Get-ProcessInfoWithCommandLine -ProcessName 'convex-local-backend'
    $orphans = @(foreach ($proc in $backends) {
        if (-not (Test-CommandLineMatchesDeployment -CommandLine $proc.CommandLine -Deployment $Deployment)) {
            continue
        }
        $parentAlive = ($proc.ParentProcessId -gt 0) -and (Get-Process -Id $proc.ParentProcessId -ErrorAction SilentlyContinue)
        if (-not $parentAlive) {
            $proc
        }
    })
    if ($orphans.Count -gt 0) {
        $ids = $orphans | ForEach-Object { $_.Id }
        Write-LauncherStep "Stopping orphaned convex-local-backend for $Deployment (PID $($ids -join ', '))..." 'Yellow'
        foreach ($id in $ids) {
            Stop-Process -Id $id -Force -ErrorAction SilentlyContinue
        }
        Start-Sleep -Seconds 2
    }
}

function Start-ConvexServer([string] $RepoRoot, [string] $Deployment) {
    if (-not $Deployment) {
        $Deployment = Resolve-LocalConvexDeployment -RepoRoot $RepoRoot
    }

    # Clear only orphaned convex-local-backend processes owned by THIS checkout's
    # deployment; never terminate healthy backends serving other projects.
    Stop-OwnedOrphanConvexBackend -Deployment $Deployment

    if (-not (Test-PortBindable -Port $script:ConvexApiPort)) {
        $owner = Format-PortOwnerSummary -Port $script:ConvexApiPort
        throw ("Port $script:ConvexApiPort is already in use by $owner (not verified as this checkout's $Deployment backend). " +
            'Stop that process or pass `-ConvexUrl <url>` to target a specific Convex deployment.')
    }

    foreach ($file in $script:ConvexLog, $script:ConvexErrLog) {
        if (Test-Path $file) { Remove-Item $file -Force }
    }

    # Give Convex an empty stdin instead of this console. With a console it sees a TTY
    # and can stop at an interactive question (such as "link this deployment to your
    # account?") when a Convex cloud session exists in ~/.convex/config.json. Without
    # a TTY it runs non-interactively against the isolated anonymous local env file.
    Set-Content -Path $script:ConvexStdin -Value $null -NoNewline
    $envFile = Write-LocalConvexEnvFile -RepoRoot $RepoRoot -Deployment $Deployment

    Write-LauncherStep "Starting local Convex server ($Deployment; log: $script:ConvexErrLog)..."
    $bun = (Get-Command bun).Source
    $argsList = Format-StartProcessArgument -Arguments @('run', 'convex:dev', '--', '--env-file', $envFile)

    # Scrub cloud/remote Convex environment variables from the child process so a
    # local launch can never target or deploy to Convex Cloud, then restore them.
    $savedEnv = @{}
    foreach ($name in $script:ConvexBlockedEnvVars) {
        $savedEnv[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        [Environment]::SetEnvironmentVariable($name, $null, 'Process')
    }
    try {
        $proc = Start-Process -FilePath $bun -ArgumentList $argsList `
            -WorkingDirectory $RepoRoot -NoNewWindow -PassThru `
            -RedirectStandardInput $script:ConvexStdin `
            -RedirectStandardOutput $script:ConvexLog -RedirectStandardError $script:ConvexErrLog
        return [pscustomobject]@{
            Process    = $proc
            EnvFile    = $envFile
            Deployment = $Deployment
            RepoRoot   = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
        }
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

function Wait-ConvexReady($Server, [int] $TimeoutSeconds) {
    $process = if ($Server -is [System.Diagnostics.Process]) { $Server } else { $Server.Process }
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        if ($process.HasExited) {
            throw "Convex dev server exited (code $($process.ExitCode)) before it was ready.`n$(Get-ConvexLogText)"
        }
        $text = Get-ConvexLogText
        if ($text -match 'Convex functions ready') {
            $apiUrl = Get-LocalConvexUrl -Port $script:ConvexApiPort
            $siteUrl = Get-LocalConvexSiteUrl -Port ($script:ConvexApiPort + 1)
            if ($Server -isnot [System.Diagnostics.Process] -and $Server.EnvFile) {
                $actual = Read-EnvFileValues -Path $Server.EnvFile
                if ($actual['VITE_CONVEX_URL']) {
                    if (-not (Test-LoopbackHttpUrl -Value $actual['VITE_CONVEX_URL'])) {
                        throw "Convex reported a non-loopback VITE_CONVEX_URL ($($actual['VITE_CONVEX_URL'])) during local launch."
                    }
                    $apiUrl = $actual['VITE_CONVEX_URL']
                }
                if ($actual['VITE_CONVEX_SITE_URL'] -and (Test-LoopbackHttpUrl -Value $actual['VITE_CONVEX_SITE_URL'])) {
                    $siteUrl = $actual['VITE_CONVEX_SITE_URL']
                }
                else {
                    $siteUrl = Get-LocalConvexSiteUrl -Port (([System.Uri]$apiUrl).Port + 1)
                }
                $receiptPath = Get-ConvexReceiptPath -RepoRoot $Server.RepoRoot
                $receipt = [ordered]@{
                    repoRoot   = $Server.RepoRoot
                    deployment = $Server.Deployment
                    pid        = $process.Id
                    apiUrl     = $apiUrl
                    siteUrl    = $siteUrl
                } | ConvertTo-Json
                [IO.File]::WriteAllText($receiptPath, $receipt, [System.Text.UTF8Encoding]::new($false))
            }
            return [pscustomobject]@{
                ApiUrl  = $apiUrl
                SiteUrl = $siteUrl
            }
        }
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

function Stop-ConvexServer($Server) {
    $process = if ($Server -is [System.Diagnostics.Process]) { $Server } elseif ($Server) { $Server.Process } else { $null }
    if ($Server -and $Server -isnot [System.Diagnostics.Process] -and $Server.RepoRoot) {
        $receiptPath = Get-ConvexReceiptPath -RepoRoot $Server.RepoRoot
        if (Test-Path $receiptPath) { Remove-Item $receiptPath -Force -ErrorAction SilentlyContinue }
    }
    if (-not $process -or $process.HasExited) { return }
    Write-LauncherStep 'Stopping the Convex dev server this script started...'
    if ($IsWindows) {
        # Process.Kill($true) ends bun but leaves its node child and the
        # convex-local-backend running on Windows; taskkill /T ends the whole tree.
        & taskkill.exe /PID $process.Id /T /F 2>&1 | Out-Null
    }
    else {
        try { $process.Kill($true) } catch { Write-Verbose "Convex process already gone: $_" }
    }
    $process.WaitForExit(10000) | Out-Null
}

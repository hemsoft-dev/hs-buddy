# Shared local Convex dev-server lifecycle helpers for root launcher scripts.
# Dot-source from a root script: . (Join-Path $PSScriptRoot 'scripts/lib/ConvexLauncher.ps1')

. (Join-Path $PSScriptRoot 'PortUtils.ps1')

$script:ConvexApiPort = 3210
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
    # Use SHA256.Create() instead of SHA256.HashData() for PowerShell 7.0 (.NET Core 3.1) compatibility.
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $hash = $sha.ComputeHash($bytes)
    }
    finally {
        $sha.Dispose()
    }
    return ([BitConverter]::ToString($hash) -replace '-', '').Substring(0, 12).ToLowerInvariant()
}

function Get-ConvexReceiptPath([string] $RepoRoot) {
    return Join-Path ([IO.Path]::GetTempPath()) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).json"
}

function Get-ConvexLockPath([string] $RepoRoot) {
    return Join-Path ([IO.Path]::GetTempPath()) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).lock"
}

function Get-ConvexEnvFilePath([string] $RepoRoot) {
    return Join-Path ([IO.Path]::GetTempPath()) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).env"
}

function Get-ConvexLogPath([string] $RepoRoot) {
    return Join-Path ([IO.Path]::GetTempPath()) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).log"
}

function Get-ConvexErrLogPath([string] $RepoRoot) {
    return Join-Path ([IO.Path]::GetTempPath()) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).err.log"
}

function Get-ConvexStdinPath([string] $RepoRoot) {
    return Join-Path ([IO.Path]::GetTempPath()) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).stdin"
}

function Get-ConvexLeasePrefix([string] $RepoRoot) {
    return "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).client-"
}

function Get-ConvexLeasePath([string] $RepoRoot, [int] $ClientPid = $PID) {
    return Join-Path ([IO.Path]::GetTempPath()) "$(Get-ConvexLeasePrefix -RepoRoot $RepoRoot)$ClientPid"
}

function Invoke-WithConvexCheckoutLock([string] $RepoRoot, [scriptblock] $ScriptBlock, [int] $TimeoutSeconds = 30) {
    $lockPath = Get-ConvexLockPath -RepoRoot $RepoRoot
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    $stream = $null
    while ($null -eq $stream) {
        try {
            $stream = [IO.FileStream]::new(
                $lockPath,
                [IO.FileMode]::OpenOrCreate,
                [IO.FileAccess]::ReadWrite,
                [IO.FileShare]::None
            )
        }
        catch [IO.IOException] {
            if ((Get-Date) -ge $deadline) {
                throw "Timed out after $TimeoutSeconds s waiting for the Convex launcher lock ($lockPath)."
            }
            Start-Sleep -Milliseconds 100
        }
    }
    try {
        return (& $ScriptBlock)
    }
    finally {
        $stream.Dispose()
    }
}

function Register-ConvexClientLease([string] $RepoRoot, [int] $ClientPid = $PID) {
    $leasePath = Get-ConvexLeasePath -RepoRoot $RepoRoot -ClientPid $ClientPid
    [IO.File]::WriteAllText($leasePath, "$ClientPid", [System.Text.UTF8Encoding]::new($false))
    return $leasePath
}

function Unregister-ConvexClientLease([string] $RepoRoot, [int] $ClientPid = $PID) {
    $leasePath = Get-ConvexLeasePath -RepoRoot $RepoRoot -ClientPid $ClientPid
    if (Test-Path $leasePath) {
        Remove-Item -LiteralPath $leasePath -Force -ErrorAction SilentlyContinue
    }
}

function Get-ActiveConvexClientLeases([string] $RepoRoot) {
    $prefix = Get-ConvexLeasePrefix -RepoRoot $RepoRoot
    $tempDir = [IO.Path]::GetTempPath()
    $active = [System.Collections.Generic.List[int]]::new()
    foreach ($file in (Get-ChildItem -Path $tempDir -Filter "$prefix*" -File -ErrorAction SilentlyContinue)) {
        $suffix = $file.Name.Substring($prefix.Length)
        $leasePid = 0
        if ([int]::TryParse($suffix, [ref]$leasePid) -and $leasePid -gt 0 -and (Get-Process -Id $leasePid -ErrorAction SilentlyContinue)) {
            $active.Add($leasePid)
        }
        else {
            Remove-Item -LiteralPath $file.FullName -Force -ErrorAction SilentlyContinue
        }
    }
    return @($active)
}

function Get-ProcessStartTicks($Process) {
    if (-not $Process) { return [long]0 }
    try {
        return [long]$Process.StartTime.ToUniversalTime().Ticks
    }
    catch {
        return [long]0
    }
}

function Test-TrackedProcessAlive([int] $ProcessId, [long] $StartTimeTicks = 0) {
    if ($ProcessId -le 0) { return $false }
    $proc = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
    if (-not $proc) { return $false }
    try {
        if ($proc.HasExited) { return $false }
    }
    catch {
        Write-Verbose "Could not check HasExited for PID ${ProcessId}: $_"
    }
    if ($StartTimeTicks -gt 0) {
        $actualTicks = Get-ProcessStartTicks -Process $proc
        if ($actualTicks -gt 0 -and [Math]::Abs($actualTicks - $StartTimeTicks) -gt 10000000) {
            return $false
        }
    }
    return $true
}

function Get-ListeningPortOwners([int] $Port) {
    if ($IsWindows) {
        return @(Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue |
            Select-Object -ExpandProperty OwningProcess -Unique |
            Where-Object { $_ -gt 0 })
    }
    return @(Get-PortOwner -Port $Port | Where-Object { $_ -gt 0 })
}

function Get-ProcessParentMap {
    $map = @{}
    if ($IsWindows) {
        foreach ($item in (Get-CimInstance -ClassName Win32_Process -Property ProcessId, ParentProcessId -ErrorAction SilentlyContinue)) {
            $map[[int]$item.ProcessId] = [int]$item.ParentProcessId
        }
        return $map
    }
    foreach ($line in (& ps -eo pid=,ppid= 2>$null)) {
        $match = [regex]::Match($line, '^\s*(\d+)\s+(\d+)\s*$')
        if ($match.Success) {
            $map[[int]$match.Groups[1].Value] = [int]$match.Groups[2].Value
        }
    }
    return $map
}

function Test-PortOwnedByProcessTree([int] $Port, [int] $RootPid) {
    if ($Port -le 0 -or $RootPid -le 0) { return $false }
    $owners = @(Get-ListeningPortOwners -Port $Port)
    if ($owners.Count -eq 0) { return $false }
    if ($owners -contains $RootPid) { return $true }

    $parentMap = Get-ProcessParentMap
    foreach ($ownerPid in $owners) {
        $current = [int]$ownerPid
        for ($depth = 0; $depth -lt 32; $depth++) {
            if ($current -eq $RootPid) { return $true }
            if (-not $parentMap.ContainsKey($current)) { break }
            $next = [int]$parentMap[$current]
            if ($next -le 0 -or $next -eq $current) { break }
            $current = $next
        }
    }
    return $false
}

function Get-ProjectLocalConvexConfigPath([string] $RepoRoot) {
    return Join-Path (Join-Path (Join-Path (Get-NormalizedRepoRoot -RepoRoot $RepoRoot) '.convex') 'local') 'default/config.json'
}

function Read-ProjectLocalConvexConfig([string] $RepoRoot) {
    $configPath = Get-ProjectLocalConvexConfigPath -RepoRoot $RepoRoot
    if (-not (Test-Path $configPath)) { return $null }
    try {
        return (Get-Content -Path $configPath -Raw | ConvertFrom-Json -ErrorAction Stop)
    }
    catch {
        Write-Verbose "Ignoring unreadable project-local Convex config ${configPath}: $_"
        return $null
    }
}

function Get-DefaultAnonymousDeploymentName([string] $RepoRoot) {
    $leaf = Split-Path -Leaf (Get-NormalizedRepoRoot -RepoRoot $RepoRoot)
    $slug = ($leaf -replace '[^A-Za-z0-9_-]', '-').Trim('-')
    if (-not $slug) { $slug = 'hs-buddy' }
    # Include the normalized checkout hash so two checkouts with the same basename
    # never collide in Convex's user-wide legacy anonymous backend store.
    $repoHash = Get-RepoHash -RepoRoot $RepoRoot
    return "anonymous:anonymous-$slug-$repoHash"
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

function Get-LinkedDeploymentErrorMessage([string] $Description) {
    return ("This checkout has $Description rather than an anonymous local deployment. " +
        'Starting an anonymous local backend in the same checkout can overwrite linked or self-hosted deployment configuration. ' +
        'Start that backend explicitly with `bun run convex:dev`, then launch native Buddy with `./run.ps1 -ConvexUrl <url>` ' +
        'or legacy Electron with `bun dev`. To switch to an anonymous local backend instead, remove `.env.local` and `.convex/local/default`.')
}

function Assert-NoLinkedLocalState([string] $RepoRoot) {
    $localCfg = Read-ProjectLocalConvexConfig -RepoRoot $RepoRoot
    if (-not $localCfg) { return $null }

    $depName = if ($localCfg.PSObject.Properties['deploymentName']) { [string]$localCfg.deploymentName } else { '' }
    $hasCloudLink = ($localCfg.PSObject.Properties['projectSlug'] -and $localCfg.projectSlug) -or
        ($localCfg.PSObject.Properties['teamSlug'] -and $localCfg.teamSlug) -or
        ($depName -and -not ($depName -match '^anonymous-[A-Za-z0-9._-]+$'))
    if ($hasCloudLink) {
        $label = if ($depName) { "project-local linked Convex state ($depName in .convex/local/default/config.json)" } else { 'project-local linked Convex state (.convex/local/default/config.json)' }
        throw (Get-LinkedDeploymentErrorMessage -Description $label)
    }
    return $depName
}

function Resolve-LocalConvexDeployment([string] $RepoRoot) {
    # Guard against overwriting linked project-local state even when .env.local is absent.
    $existingLocalAnon = Assert-NoLinkedLocalState -RepoRoot $RepoRoot

    $envPath = Join-Path $RepoRoot '.env.local'
    if (-not (Test-Path $envPath)) {
        $deployment = if ($existingLocalAnon) { "anonymous:$existingLocalAnon" } else { Get-DefaultAnonymousDeploymentName -RepoRoot $RepoRoot }
        Write-LauncherStep "Creating .env.local for local anonymous Convex backend ($deployment)..." 'Yellow'
        [IO.File]::WriteAllText($envPath, (Format-LocalConvexEnvContent -Deployment $deployment), [System.Text.UTF8Encoding]::new($false))
        return $deployment
    }

    $existing = Read-EnvFileValues -Path $envPath

    # Preserve valid self-hosted Convex configurations (which omit CONVEX_DEPLOYMENT).
    if ($existing['CONVEX_SELF_HOSTED_URL'] -or $existing['CONVEX_SELF_HOSTED_ADMIN_KEY']) {
        throw (Get-LinkedDeploymentErrorMessage -Description 'self-hosted Convex settings (CONVEX_SELF_HOSTED_URL/CONVEX_SELF_HOSTED_ADMIN_KEY) in .env.local')
    }

    $configured = $existing['CONVEX_DEPLOYMENT']
    if (-not $configured) {
        if ($existingLocalAnon) { return "anonymous:$existingLocalAnon" }
        return (Get-DefaultAnonymousDeploymentName -RepoRoot $RepoRoot)
    }

    # Convex 1.48+ classifies a deployment as anonymous ONLY when the name after
    # `anonymous:` starts with `anonymous-`; reject any other suffix so a mislabeled
    # entry can never push to a cloud dev deployment.
    if ($configured -match '^anonymous:anonymous-[A-Za-z0-9._-]+$') {
        return $configured
    }

    throw (Get-LinkedDeploymentErrorMessage -Description "CONVEX_DEPLOYMENT=$configured in .env.local")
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

function Format-PortOwnerSummary([int] $Port) {
    $pids = @(Get-ListeningPortOwners -Port $Port)
    if ($pids.Count -eq 0) {
        $pids = @(Get-PortOwner -Port $Port)
    }
    if ($pids.Count -eq 0) {
        return 'unknown process'
    }
    $parts = foreach ($processId in $pids) {
        $proc = Get-Process -Id $processId -ErrorAction SilentlyContinue
        if ($proc) { "$($proc.ProcessName) (PID $processId)" } else { "PID $processId" }
    }
    return ($parts -join ', ')
}

function Write-ConvexReceipt(
    [string] $RepoRoot,
    [string] $Deployment,
    [int] $ServerPid,
    [long] $StartTimeTicks,
    [string] $ApiUrl,
    [string] $SiteUrl,
    [bool] $Ready = $false,
    [bool] $StopWhenIdle = $false
) {
    $receiptPath = Get-ConvexReceiptPath -RepoRoot $RepoRoot
    $receipt = [ordered]@{
        repoRoot       = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
        deployment     = $Deployment
        pid            = $ServerPid
        startTimeTicks = $StartTimeTicks
        apiUrl         = $ApiUrl
        siteUrl        = $SiteUrl
        ready          = $Ready
        stopWhenIdle   = $StopWhenIdle
    } | ConvertTo-Json
    [IO.File]::WriteAllText($receiptPath, $receipt, [System.Text.UTF8Encoding]::new($false))
}

function Read-ConvexReceipt([string] $RepoRoot) {
    $receiptPath = Get-ConvexReceiptPath -RepoRoot $RepoRoot
    if (-not (Test-Path $receiptPath)) { return $null }
    try {
        return (Get-Content -Path $receiptPath -Raw | ConvertFrom-Json -ErrorAction Stop)
    }
    catch {
        Write-Verbose "Ignoring unreadable Convex receipt ${receiptPath}: $_"
        return $null
    }
}

function Get-ReceiptStartTicks($Receipt) {
    if ($Receipt -and $Receipt.PSObject.Properties['startTimeTicks'] -and $Receipt.startTimeTicks) {
        return [long]$Receipt.startTimeTicks
    }
    return [long]0
}

function Test-ReceiptMatchesServer($Receipt, [int] $ServerPid, [long] $StartTimeTicks) {
    if (-not $Receipt -or [int]$Receipt.pid -ne $ServerPid) { return $false }
    $receiptTicks = Get-ReceiptStartTicks -Receipt $Receipt
    if ($StartTimeTicks -gt 0 -and $receiptTicks -gt 0 -and [Math]::Abs($receiptTicks - $StartTimeTicks) -gt 10000000) {
        return $false
    }
    return $true
}

function Remove-ConvexReceiptIfOwned([string] $RepoRoot, [int] $ServerPid, [long] $StartTimeTicks = 0) {
    $receipt = Read-ConvexReceipt -RepoRoot $RepoRoot
    if ($receipt -and (Test-ReceiptMatchesServer -Receipt $receipt -ServerPid $ServerPid -StartTimeTicks $StartTimeTicks)) {
        $receiptPath = Get-ConvexReceiptPath -RepoRoot $RepoRoot
        if (Test-Path $receiptPath) {
            Remove-Item -LiteralPath $receiptPath -Force -ErrorAction SilentlyContinue
        }
    }
}

function Get-ConvexLogText([string] $RepoRoot) {
    $text = foreach ($file in (Get-ConvexLogPath -RepoRoot $RepoRoot), (Get-ConvexErrLogPath -RepoRoot $RepoRoot)) {
        if (Test-Path $file) { Get-Content $file -Raw -ErrorAction SilentlyContinue }
    }
    return ($text -join "`n")
}

function Resolve-ReadyConvexEndpoint([string] $RepoRoot) {
    # Prefer the live ports Convex 1.48+ writes to .convex/local/default/config.json,
    # then fall back to the checkout's .env.local (which Convex updates on startup).
    $localCfg = Read-ProjectLocalConvexConfig -RepoRoot $RepoRoot
    if ($localCfg -and $localCfg.PSObject.Properties['ports'] -and $localCfg.ports) {
        $cloudPort = if ($localCfg.ports.PSObject.Properties['cloud']) { [int]$localCfg.ports.cloud } else { 0 }
        $sitePort = if ($localCfg.ports.PSObject.Properties['site']) { [int]$localCfg.ports.site } else { 0 }
        if ($cloudPort -gt 0) {
            return [pscustomobject]@{
                ApiUrl  = Get-LocalConvexUrl -Port $cloudPort
                SiteUrl = Get-LocalConvexSiteUrl -Port $(if ($sitePort -gt 0) { $sitePort } else { $cloudPort + 1 })
            }
        }
    }

    $dotEnvLocal = Read-EnvFileValues -Path (Join-Path $RepoRoot '.env.local')
    if ($dotEnvLocal['VITE_CONVEX_URL']) {
        if (-not (Test-LoopbackHttpUrl -Value $dotEnvLocal['VITE_CONVEX_URL'])) {
            throw "Convex wrote a non-loopback VITE_CONVEX_URL ($($dotEnvLocal['VITE_CONVEX_URL'])) to .env.local during local launch."
        }
        $apiUrl = $dotEnvLocal['VITE_CONVEX_URL']
        $siteUrl = if ($dotEnvLocal['VITE_CONVEX_SITE_URL'] -and (Test-LoopbackHttpUrl -Value $dotEnvLocal['VITE_CONVEX_SITE_URL'])) {
            $dotEnvLocal['VITE_CONVEX_SITE_URL']
        }
        else {
            Get-LocalConvexSiteUrl -Port (([System.Uri]$apiUrl).Port + 1)
        }
        return [pscustomobject]@{
            ApiUrl  = $apiUrl
            SiteUrl = $siteUrl
        }
    }

    return [pscustomobject]@{
        ApiUrl  = Get-LocalConvexUrl -Port $script:ConvexApiPort
        SiteUrl = Get-LocalConvexSiteUrl -Port ($script:ConvexApiPort + 1)
    }
}

function Get-VerifiedReusableEndpointFromReceipt([string] $RepoRoot, [string] $Deployment, $Receipt) {
    # Only reuse a backend verified by THIS checkout's per-repo receipt: exact
    # normalized repo root, matching deployment, live tracked watcher PID, AND
    # the listening API socket must belong to the watcher's process tree.
    if (-not $Receipt) { return $null }
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    $serverPid = if ($Receipt.PSObject.Properties['pid'] -and $Receipt.pid) { [int]$Receipt.pid } else { 0 }
    $startTicks = Get-ReceiptStartTicks -Receipt $Receipt

    if (-not (Test-TrackedProcessAlive -ProcessId $serverPid -StartTimeTicks $startTicks)) {
        return $null
    }
    if ($Receipt.repoRoot -ne $normalizedRoot -or $Receipt.deployment -ne $Deployment) {
        return $null
    }

    $isReady = $Receipt.PSObject.Properties['ready'] -and [bool]$Receipt.ready
    if ($isReady -and (Test-LoopbackHttpUrl -Value ([string]$Receipt.apiUrl))) {
        $uri = [System.Uri]([string]$Receipt.apiUrl)
        if (Test-PortOwnedByProcessTree -Port $uri.Port -RootPid $serverPid) {
            $siteUrl = if (Test-LoopbackHttpUrl -Value ([string]$Receipt.siteUrl)) { [string]$Receipt.siteUrl } else { Get-LocalConvexSiteUrl -Port ($uri.Port + 1) }
            return [pscustomobject]@{
                ApiUrl    = [string]$Receipt.apiUrl
                SiteUrl   = $siteUrl
                ServerPid = $serverPid
            }
        }
        return $null
    }

    # Handle a backend left running before Wait-ConvexReady ran (e.g. a failed
    # build with -KeepConvex): promote only once the log reports readiness AND
    # the resolved loopback port is owned by this watcher's process tree.
    if ((Get-ConvexLogText -RepoRoot $normalizedRoot) -match 'Convex functions ready') {
        try {
            $resolved = Resolve-ReadyConvexEndpoint -RepoRoot $normalizedRoot
        }
        catch {
            return $null
        }
        if ($resolved -and (Test-LoopbackHttpUrl -Value $resolved.ApiUrl)) {
            $liveUri = [System.Uri]$resolved.ApiUrl
            if (Test-PortOwnedByProcessTree -Port $liveUri.Port -RootPid $serverPid) {
                $stopWhenIdle = $Receipt.PSObject.Properties['stopWhenIdle'] -and [bool]$Receipt.stopWhenIdle
                Write-ConvexReceipt -RepoRoot $normalizedRoot -Deployment $Deployment -ServerPid $serverPid `
                    -StartTimeTicks $startTicks -ApiUrl $resolved.ApiUrl -SiteUrl $resolved.SiteUrl `
                    -Ready $true -StopWhenIdle $stopWhenIdle
                return [pscustomobject]@{
                    ApiUrl    = $resolved.ApiUrl
                    SiteUrl   = $resolved.SiteUrl
                    ServerPid = $serverPid
                }
            }
        }
    }

    return $null
}

function Get-ReusableLocalConvexEndpoint([string] $RepoRoot, [string] $Deployment) {
    $receipt = Read-ConvexReceipt -RepoRoot $RepoRoot
    return (Get-VerifiedReusableEndpointFromReceipt -RepoRoot $RepoRoot -Deployment $Deployment -Receipt $receipt)
}

function Start-ConvexServer([string] $RepoRoot, [string] $Deployment) {
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    if (-not $Deployment) {
        $Deployment = Resolve-LocalConvexDeployment -RepoRoot $normalizedRoot
    }

    # Never sweep or kill unrelated convex-local-backend processes across projects.
    # If our default port is already held by another process (not verified by our
    # per-checkout receipt), fail cleanly so the user decides how to handle it.
    if (-not (Test-PortBindable -Port $script:ConvexApiPort)) {
        $owner = Format-PortOwnerSummary -Port $script:ConvexApiPort
        throw ("Port $script:ConvexApiPort is already in use by $owner (not verified as a backend started for this checkout). " +
            'Stop that process, or connect directly with `./run.ps1 -ConvexUrl <url>`.')
    }

    $logPath = Get-ConvexLogPath -RepoRoot $normalizedRoot
    $errLogPath = Get-ConvexErrLogPath -RepoRoot $normalizedRoot
    $stdinPath = Get-ConvexStdinPath -RepoRoot $normalizedRoot

    foreach ($file in $logPath, $errLogPath) {
        if (Test-Path $file) { Remove-Item -LiteralPath $file -Force }
    }

    # Give Convex an empty stdin instead of this console. With a console it sees a TTY
    # and can stop at an interactive question (such as "link this deployment to your
    # account?") when a Convex cloud session exists in ~/.convex/config.json. Without
    # a TTY it runs non-interactively against the isolated anonymous local env file.
    Set-Content -Path $stdinPath -Value $null -NoNewline
    $envFile = Write-LocalConvexEnvFile -RepoRoot $normalizedRoot -Deployment $Deployment

    Write-LauncherStep "Starting local Convex server ($Deployment; log: $errLogPath)..."
    $bun = (Get-Command bun).Source
    $argsList = Format-StartProcessArgument -Arguments @('run', 'convex:dev', '--', '--env-file', $envFile)

    # Scrub cloud/remote Convex environment variables from the child process so a
    # local launch can never target or deploy to Convex Cloud, then restore them.
    $savedEnv = @{}
    foreach ($name in $script:ConvexBlockedEnvVars) {
        $savedEnv[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        [Environment]::SetEnvironmentVariable($name, $null, 'Process')
    }
    $proc = $null
    try {
        $proc = Start-Process -FilePath $bun -ArgumentList $argsList `
            -WorkingDirectory $normalizedRoot -NoNewWindow -PassThru `
            -RedirectStandardInput $stdinPath `
            -RedirectStandardOutput $logPath -RedirectStandardError $errLogPath
        $startTicks = Get-ProcessStartTicks -Process $proc
        # Write the initial receipt with ready=$false (no speculative ports) so
        # concurrent launchers wait for this watcher and -KeepConvex remains
        # discoverable without ever trusting an unverified port listener.
        Write-ConvexReceipt -RepoRoot $normalizedRoot -Deployment $Deployment -ServerPid $proc.Id `
            -StartTimeTicks $startTicks -ApiUrl '' -SiteUrl '' -Ready $false -StopWhenIdle $false
        return [pscustomobject]@{
            Process        = $proc
            StartTimeTicks = $startTicks
            EnvFile        = $envFile
            Deployment     = $Deployment
            RepoRoot       = $normalizedRoot
        }
    }
    catch {
        if ($proc) {
            Stop-ProcessTreeById -ProcessId $proc.Id
        }
        throw
    }
    finally {
        foreach ($entry in $savedEnv.GetEnumerator()) {
            [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value, 'Process')
        }
    }
}

function Enter-ManagedConvexSession(
    [string] $RepoRoot,
    [string] $Deployment,
    [int] $TimeoutSeconds = 120,
    [int] $ClientPid = $PID
) {
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    $waitedMessageShown = $false

    while ($true) {
        $attempt = Invoke-WithConvexCheckoutLock -RepoRoot $normalizedRoot -ScriptBlock {
            Register-ConvexClientLease -RepoRoot $normalizedRoot -ClientPid $ClientPid | Out-Null

            $receipt = Read-ConvexReceipt -RepoRoot $normalizedRoot
            $verified = Get-VerifiedReusableEndpointFromReceipt -RepoRoot $normalizedRoot -Deployment $Deployment -Receipt $receipt
            if ($verified) {
                return [pscustomobject]@{
                    Action        = 'Reuse'
                    Endpoint      = $verified
                    StartedServer = $null
                }
            }

            if ($receipt -and $receipt.repoRoot -eq $normalizedRoot -and $receipt.deployment -eq $Deployment) {
                $receiptPid = if ($receipt.PSObject.Properties['pid'] -and $receipt.pid) { [int]$receipt.pid } else { 0 }
                $receiptTicks = Get-ReceiptStartTicks -Receipt $receipt
                if (Test-TrackedProcessAlive -ProcessId $receiptPid -StartTimeTicks $receiptTicks) {
                    # Another launcher in this checkout is currently starting this watcher.
                    return [pscustomobject]@{
                        Action        = 'Wait'
                        ServerPid     = $receiptPid
                        Endpoint      = $null
                        StartedServer = $null
                    }
                }
            }

            # No live watcher for this checkout; start one atomically while holding the lock.
            try {
                $server = Start-ConvexServer -RepoRoot $normalizedRoot -Deployment $Deployment
            }
            catch {
                Unregister-ConvexClientLease -RepoRoot $normalizedRoot -ClientPid $ClientPid
                throw
            }
            return [pscustomobject]@{
                Action        = 'Start'
                Endpoint      = $null
                StartedServer = $server
            }
        }

        if ($attempt.Action -eq 'Reuse') {
            Write-LauncherStep "Using this checkout's running Convex server ($($attempt.Endpoint.ApiUrl))." 'Green'
            return [pscustomobject]@{
                StartedServer   = $null
                Endpoint        = $attempt.Endpoint
                LeaseRegistered = $true
            }
        }

        if ($attempt.Action -eq 'Start') {
            return [pscustomobject]@{
                StartedServer   = $attempt.StartedServer
                Endpoint        = $null
                LeaseRegistered = $true
            }
        }

        if (-not $waitedMessageShown) {
            Write-LauncherStep "Waiting for this checkout's starting Convex server (PID $($attempt.ServerPid))..." 'Yellow'
            $waitedMessageShown = $true
        }

        if ((Get-Date) -ge $deadline) {
            Invoke-WithConvexCheckoutLock -RepoRoot $normalizedRoot -ScriptBlock {
                Unregister-ConvexClientLease -RepoRoot $normalizedRoot -ClientPid $ClientPid
            }
            throw "Timed out after $TimeoutSeconds s waiting for this checkout's starting Convex server (PID $($attempt.ServerPid))."
        }

        Start-Sleep -Milliseconds 500
    }
}

function Wait-ConvexReady($Server, [int] $TimeoutSeconds) {
    $process = if ($Server -is [System.Diagnostics.Process]) { $Server } else { $Server.Process }
    $repoRoot = if ($Server -isnot [System.Diagnostics.Process] -and $Server.RepoRoot) { $Server.RepoRoot } else { (Get-Location).Path }
    $startTicks = if ($Server -isnot [System.Diagnostics.Process] -and $Server.PSObject.Properties['StartTimeTicks']) { [long]$Server.StartTimeTicks } else { Get-ProcessStartTicks -Process $process }
    $logPath = Get-ConvexLogPath -RepoRoot $repoRoot
    $errLogPath = Get-ConvexErrLogPath -RepoRoot $repoRoot
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)

    while ((Get-Date) -lt $deadline) {
        if ($process.HasExited) {
            throw "Convex dev server exited (code $($process.ExitCode)) before it was ready.`n$(Get-ConvexLogText -RepoRoot $repoRoot)"
        }
        $text = Get-ConvexLogText -RepoRoot $repoRoot
        if ($text -match 'Convex functions ready') {
            $endpoint = Resolve-ReadyConvexEndpoint -RepoRoot $repoRoot
            $uri = [System.Uri]$endpoint.ApiUrl
            if (Test-PortOwnedByProcessTree -Port $uri.Port -RootPid $process.Id) {
                if ($Server -isnot [System.Diagnostics.Process] -and $Server.RepoRoot) {
                    Invoke-WithConvexCheckoutLock -RepoRoot $repoRoot -ScriptBlock {
                        $existing = Read-ConvexReceipt -RepoRoot $repoRoot
                        $stopWhenIdle = $existing -and (Test-ReceiptMatchesServer -Receipt $existing -ServerPid $process.Id -StartTimeTicks $startTicks) -and $existing.PSObject.Properties['stopWhenIdle'] -and [bool]$existing.stopWhenIdle
                        Write-ConvexReceipt -RepoRoot $repoRoot -Deployment $Server.Deployment -ServerPid $process.Id `
                            -StartTimeTicks $startTicks -ApiUrl $endpoint.ApiUrl -SiteUrl $endpoint.SiteUrl `
                            -Ready $true -StopWhenIdle $stopWhenIdle
                    }
                }
                return $endpoint
            }
        }
        # Convex prompts start a line with "? "; nobody can answer them here.
        $question = [regex]::Match($text, '(?m)^\? .*(\r?\n(?!\s*$).*)?')
        if ($question.Success) {
            $plain = $question.Value -replace "$([char]27)\[[0-9;]*[A-Za-z]", ''
            throw ("Convex is asking a question this script can't answer:`n  $plain`n" +
                "Check $logPath and $errLogPath.")
        }
        Start-Sleep -Milliseconds 500
    }
    throw "Convex was not ready after $TimeoutSeconds s. See $logPath and $errLogPath."
}

function Stop-ProcessTreeById([int] $ProcessId) {
    $proc = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
    if (-not $proc -or $proc.HasExited) { return }
    if ($IsWindows) {
        # Process.Kill($true) ends bun but leaves its node child and the
        # convex-local-backend running on Windows; taskkill /T ends the whole tree.
        & taskkill.exe /PID $ProcessId /T /F 2>&1 | Out-Null
    }
    else {
        try { $proc.Kill($true) } catch { Write-Verbose "Convex process already gone: $_" }
    }
    try { $proc.WaitForExit(10000) | Out-Null } catch { Write-Verbose "WaitForExit skipped: $_" }
}

function Stop-ConvexServer($Server) {
    $process = if ($Server -is [System.Diagnostics.Process]) { $Server } elseif ($Server) { $Server.Process } else { $null }
    if ($Server -and $Server -isnot [System.Diagnostics.Process] -and $Server.RepoRoot -and $process) {
        $startTicks = if ($Server.PSObject.Properties['StartTimeTicks']) { [long]$Server.StartTimeTicks } else { [long]0 }
        Remove-ConvexReceiptIfOwned -RepoRoot $Server.RepoRoot -ServerPid $process.Id -StartTimeTicks $startTicks
    }
    if (-not $process -or $process.HasExited) { return }
    Write-LauncherStep 'Stopping the Convex dev server this script started...'
    Stop-ProcessTreeById -ProcessId $process.Id
}

function Exit-ManagedConvexSession([string] $RepoRoot, $StartedServer, [bool] $LeaveConvexRunning, [int] $ClientPid = $PID) {
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    Invoke-WithConvexCheckoutLock -RepoRoot $normalizedRoot -ScriptBlock {
        Unregister-ConvexClientLease -RepoRoot $normalizedRoot -ClientPid $ClientPid

        $remaining = @(Get-ActiveConvexClientLeases -RepoRoot $normalizedRoot)
        $receipt = Read-ConvexReceipt -RepoRoot $normalizedRoot

        if ($StartedServer) {
            $serverPid = $StartedServer.Process.Id
            $startTicks = if ($StartedServer.PSObject.Properties['StartTimeTicks']) { [long]$StartedServer.StartTimeTicks } else { [long]0 }
            if (-not (Test-TrackedProcessAlive -ProcessId $serverPid -StartTimeTicks $startTicks)) {
                Remove-ConvexReceiptIfOwned -RepoRoot $normalizedRoot -ServerPid $serverPid -StartTimeTicks $startTicks
                return
            }
            if ($LeaveConvexRunning) {
                Write-LauncherStep "Convex left running (PID $serverPid)." 'Yellow'
                return
            }
            if ($remaining.Count -gt 0) {
                # Another Buddy launcher in this checkout is still using this backend;
                # hand off shutdown responsibility atomically under the checkout lock.
                $apiUrl = if ($receipt -and (Test-ReceiptMatchesServer -Receipt $receipt -ServerPid $serverPid -StartTimeTicks $startTicks) -and $receipt.apiUrl) { [string]$receipt.apiUrl } else { '' }
                $siteUrl = if ($receipt -and (Test-ReceiptMatchesServer -Receipt $receipt -ServerPid $serverPid -StartTimeTicks $startTicks) -and $receipt.siteUrl) { [string]$receipt.siteUrl } else { '' }
                $isReady = $receipt -and (Test-ReceiptMatchesServer -Receipt $receipt -ServerPid $serverPid -StartTimeTicks $startTicks) -and $receipt.PSObject.Properties['ready'] -and [bool]$receipt.ready
                Write-ConvexReceipt -RepoRoot $normalizedRoot -Deployment $StartedServer.Deployment -ServerPid $serverPid `
                    -StartTimeTicks $startTicks -ApiUrl $apiUrl -SiteUrl $siteUrl -Ready $isReady -StopWhenIdle $true
                Write-LauncherStep "Keeping local Convex running while another Buddy launcher is active (PID $($remaining -join ', '))." 'Yellow'
                return
            }
            Stop-ConvexServer -Server $StartedServer
            return
        }

        # This launcher borrowed an existing backend. If its original starter already
        # exited without -KeepConvex and handed off shutdown (stopWhenIdle=true), stop
        # the backend now that no active clients remain.
        if ($remaining.Count -eq 0 -and $receipt -and $receipt.stopWhenIdle -and $receipt.pid) {
            $receiptPid = [int]$receipt.pid
            $receiptTicks = Get-ReceiptStartTicks -Receipt $receipt
            Remove-ConvexReceiptIfOwned -RepoRoot $normalizedRoot -ServerPid $receiptPid -StartTimeTicks $receiptTicks
            if (Test-TrackedProcessAlive -ProcessId $receiptPid -StartTimeTicks $receiptTicks) {
                Write-LauncherStep "Stopping shared local Convex server (PID $receiptPid) now that all Buddy launchers have exited..."
                Stop-ProcessTreeById -ProcessId $receiptPid
            }
        }
    }
}

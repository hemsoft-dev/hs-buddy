# Shared local Convex dev-server lifecycle helpers for root launcher scripts.
# Dot-source from a root script: . (Join-Path $PSScriptRoot 'scripts/lib/ConvexLauncher.ps1')

. (Join-Path $PSScriptRoot 'PortUtils.ps1')

$script:ConvexApiPort = 3210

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
    $resolved = Resolve-Path -LiteralPath $RepoRoot -ErrorAction SilentlyContinue
    if ($resolved) { return $resolved.Path }
    return [IO.Path]::GetFullPath($RepoRoot)
}

function Test-RepoRootEqual([string] $Left, [string] $Right) {
    if ($IsWindows) {
        return ($Left -ieq $Right)
    }
    return ($Left -ceq $Right)
}

function Get-RepoHash([string] $RepoRoot) {
    $normalized = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    # Preserve path case on case-sensitive filesystems so two checkouts differing
    # only in case never share receipt, lock, or lease files.
    if ($IsWindows) {
        $normalized = $normalized.ToLowerInvariant()
    }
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

function Get-ConvexLauncherStateDir {
    # Store launcher receipts, locks, env files, leases, and logs in a private
    # per-user directory instead of a shared world-writable temp directory.
    if ($IsWindows) {
        $localAppData = [Environment]::GetFolderPath('LocalApplicationData')
        $base = if ($localAppData) { Join-Path $localAppData 'hs-buddy' } else { Join-Path $HOME '.hs-buddy' }
        $dir = Join-Path $base 'launcher'
    }
    elseif ($env:XDG_RUNTIME_DIR -and (Test-Path -LiteralPath $env:XDG_RUNTIME_DIR -PathType Container)) {
        $dir = Join-Path $env:XDG_RUNTIME_DIR 'hs-buddy-launcher'
    }
    else {
        $dir = Join-Path (Join-Path $HOME '.cache') 'hs-buddy-launcher'
    }

    if (-not (Test-Path -LiteralPath $dir)) {
        [IO.Directory]::CreateDirectory($dir) | Out-Null
    }
    $item = Get-Item -LiteralPath $dir -Force
    if ($item.LinkType) {
        throw "Refusing to use symlinked Convex launcher state directory: $dir"
    }
    if (-not $IsWindows -and (Get-Command chmod -ErrorAction SilentlyContinue)) {
        & chmod 700 $dir 2>$null
    }
    return $dir
}

function Get-ConvexReceiptPath([string] $RepoRoot) {
    return Join-Path (Get-ConvexLauncherStateDir) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).json"
}

function Get-ConvexLockPath([string] $RepoRoot) {
    return Join-Path (Get-ConvexLauncherStateDir) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).lock"
}

function Get-ConvexEnvFilePath([string] $RepoRoot) {
    return Join-Path (Get-ConvexLauncherStateDir) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).env"
}

function Get-ConvexLogPath([string] $RepoRoot) {
    return Join-Path (Get-ConvexLauncherStateDir) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).log"
}

function Get-ConvexErrLogPath([string] $RepoRoot) {
    return Join-Path (Get-ConvexLauncherStateDir) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).err.log"
}

function Get-ConvexStdinPath([string] $RepoRoot) {
    return Join-Path (Get-ConvexLauncherStateDir) "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).stdin"
}

function Get-ConvexLeasePrefix([string] $RepoRoot) {
    return "hs-buddy-convex-$(Get-RepoHash -RepoRoot $RepoRoot).client-"
}

function Get-ConvexLeasePath([string] $RepoRoot, [int] $ClientPid = $PID) {
    return Join-Path (Get-ConvexLauncherStateDir) "$(Get-ConvexLeasePrefix -RepoRoot $RepoRoot)$ClientPid"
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
    $proc = Get-Process -Id $ClientPid -ErrorAction SilentlyContinue
    $startTicks = Get-ProcessStartTicks -Process $proc
    $payload = if ($startTicks -gt 0) { "$ClientPid|$startTicks" } else { "$ClientPid" }
    [IO.File]::WriteAllText($leasePath, $payload, [System.Text.UTF8Encoding]::new($false))
    return $leasePath
}

function Unregister-ConvexClientLease([string] $RepoRoot, [int] $ClientPid = $PID) {
    $leasePath = Get-ConvexLeasePath -RepoRoot $RepoRoot -ClientPid $ClientPid
    if (Test-Path -LiteralPath $leasePath) {
        Remove-Item -LiteralPath $leasePath -Force -ErrorAction SilentlyContinue
    }
}

function Get-ActiveConvexClientLeases([string] $RepoRoot) {
    $prefix = Get-ConvexLeasePrefix -RepoRoot $RepoRoot
    $stateDir = Get-ConvexLauncherStateDir
    $active = [System.Collections.Generic.List[int]]::new()
    foreach ($file in (Get-ChildItem -LiteralPath $stateDir -Filter "$prefix*" -File -ErrorAction SilentlyContinue)) {
        $suffix = $file.Name.Substring($prefix.Length)
        $leasePid = 0
        $leaseTicks = [long]0
        $raw = Get-Content -LiteralPath $file.FullName -Raw -ErrorAction SilentlyContinue
        if ($raw) {
            $parts = $raw.Trim().Split('|', 2)
            if ($parts.Count -eq 2) {
                [void][long]::TryParse($parts[1], [ref]$leaseTicks)
            }
        }
        if ([int]::TryParse($suffix, [ref]$leasePid) -and $leasePid -gt 0 -and (Test-TrackedProcessAlive -ProcessId $leasePid -StartTimeTicks $leaseTicks)) {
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

function Test-HasSocketOwnerInspectionTool {
    if ($IsWindows) { return $true }
    return [bool](
        (Get-Command lsof -ErrorAction SilentlyContinue) -or
        (Get-Command ss -ErrorAction SilentlyContinue) -or
        (Get-Command fuser -ErrorAction SilentlyContinue)
    )
}

function Get-ListeningPortOwners([int] $Port) {
    if ($IsWindows) {
        return @(Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue |
            Select-Object -ExpandProperty OwningProcess -Unique |
            Where-Object { $_ -gt 0 })
    }
    if (Get-Command lsof -ErrorAction SilentlyContinue) {
        $pids = (& lsof -nP -iTCP:${Port} -sTCP:LISTEN -t 2>$null) -split "`n" |
            Where-Object { $_ -match '^\s*\d+\s*$' } |
            ForEach-Object { [int]$_.Trim() } |
            Where-Object { $_ -gt 0 } |
            Sort-Object -Unique
        return @($pids)
    }
    if (Get-Command ss -ErrorAction SilentlyContinue) {
        $lines = & ss -H -ltnp "sport = :$Port" 2>$null
        $pids = foreach ($line in $lines) {
            foreach ($m in [regex]::Matches([string]$line, 'pid=(\d+)')) {
                [int]$m.Groups[1].Value
            }
        }
        return @($pids | Where-Object { $_ -gt 0 } | Sort-Object -Unique)
    }
    if (Get-Command fuser -ErrorAction SilentlyContinue) {
        $raw = (& fuser "$Port/tcp" 2>$null) -join ' '
        $pids = foreach ($m in [regex]::Matches($raw, '\b(\d+)\b')) {
            [int]$m.Groups[1].Value
        }
        return @($pids | Where-Object { $_ -gt 0 } | Sort-Object -Unique)
    }
    # No Unix socket-owner inspection command is installed on this host.
    return $null
}

function Get-CommandLineFlagValue([string] $CommandLine, [string] $Flag) {
    if (-not $CommandLine -or -not $Flag) { return $null }
    $escaped = [regex]::Escape($Flag)
    $quoted = [regex]::Match($CommandLine, "(?:^|\s)$escaped\s+""([^""]+)""")
    if ($quoted.Success) { return $quoted.Groups[1].Value }
    $singleQuoted = [regex]::Match($CommandLine, "(?:^|\s)$escaped\s+'([^']+)'")
    if ($singleQuoted.Success) { return $singleQuoted.Groups[1].Value }
    # On Unix `ps -o args=` flattens argv with spaces and no quotes, so capture up to
    # the next `--flag` boundary to preserve checkout paths containing spaces.
    $unquoted = [regex]::Match($CommandLine, "(?:^|\s)$escaped\s+(.+?)(?=\s+--[A-Za-z0-9-]+(?:\s|$)|$)")
    if ($unquoted.Success) { return $unquoted.Groups[1].Value.Trim() }
    return $null
}

function Get-ProcessArgv([int] $ProcessId) {
    if ($IsWindows -or $ProcessId -le 0) { return $null }
    $cmdlinePath = "/proc/$ProcessId/cmdline"
    if (-not (Test-Path -LiteralPath $cmdlinePath -PathType Leaf)) { return $null }
    try {
        $bytes = [IO.File]::ReadAllBytes($cmdlinePath)
        if ($bytes.Length -eq 0) { return $null }
        $decoded = [Text.Encoding]::UTF8.GetString($bytes).TrimEnd([char]0)
        if (-not $decoded) { return $null }
        return @($decoded.Split([char]0))
    }
    catch {
        return $null
    }
}

function Get-ProcessFlagValue([int] $ProcessId, [string] $CommandLine, [string] $Flag) {
    $argv = Get-ProcessArgv -ProcessId $ProcessId
    if ($argv -and $argv.Count -gt 1) {
        for ($i = 0; $i -lt ($argv.Count - 1); $i++) {
            if ($argv[$i] -ceq $Flag) {
                return [string]$argv[$i + 1]
            }
        }
    }
    return (Get-CommandLineFlagValue -CommandLine $CommandLine -Flag $Flag)
}

function Get-ExpectedConvexStateDir([string] $RepoRoot) {
    # Always require checkout-isolated project-local state (<repoRoot>/.convex/local/default).
    # Never treat a user-wide ~/.convex/anonymous-convex-backend-state directory as
    # checkout-owned state, since multiple checkouts can point to the same legacy name.
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    return Join-Path (Join-Path (Join-Path $normalizedRoot '.convex') 'local') 'default'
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

function Get-ProcessCommandLine([int] $ProcessId) {
    if ($ProcessId -le 0) { return '' }
    if ($IsWindows) {
        $item = Get-CimInstance -ClassName Win32_Process -Filter "ProcessId = $ProcessId" -Property Name, CommandLine -ErrorAction SilentlyContinue
        if ($item -and $item.CommandLine) { return [string]$item.CommandLine }
        return ''
    }
    $line = (& ps -o args= -p $ProcessId 2>$null) -join ' '
    return $line.Trim()
}

function Test-ProcessAncestorMatchesRepo([int] $ProcessId, [string] $RepoRoot) {
    if ($ProcessId -le 0) { return $false }
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    $repoConvexMarker = (Join-Path (Join-Path $normalizedRoot 'node_modules') 'convex') -replace '[\\/]', '/'
    $parentMap = Get-ProcessParentMap
    $current = $ProcessId
    for ($depth = 0; $depth -lt 16; $depth++) {
        $cmdLine = (Get-ProcessCommandLine -ProcessId $current) -replace '[\\/]', '/'
        if ($cmdLine) {
            $matched = if ($IsWindows) {
                $cmdLine.IndexOf($repoConvexMarker, [System.StringComparison]::OrdinalIgnoreCase) -ge 0
            }
            else {
                $cmdLine.IndexOf($repoConvexMarker, [System.StringComparison]::Ordinal) -ge 0
            }
            if ($matched) { return $true }
        }
        if (-not $parentMap.ContainsKey($current)) { break }
        $next = [int]$parentMap[$current]
        if ($next -le 0 -or $next -eq $current) { break }
        $current = $next
    }
    return $false
}

function Test-PortOwnedByProcessTree([int] $Port, [int] $RootPid) {
    if ($Port -le 0 -or $RootPid -le 0) { return $false }
    $owners = Get-ListeningPortOwners -Port $Port
    if ($null -eq $owners) { return $false }
    $owners = @($owners)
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
    if (-not (Test-Path -LiteralPath $configPath)) { return $null }
    try {
        return (Get-Content -LiteralPath $configPath -Raw | ConvertFrom-Json -ErrorAction Stop)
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
    if (-not (Test-Path -LiteralPath $Path)) { return $values }
    foreach ($line in [IO.File]::ReadLines($Path)) {
        $match = [regex]::Match($line, '^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=(.*)$')
        if (-not $match.Success) { continue }
        $key = $match.Groups[1].Value
        $raw = $match.Groups[2].Value.Trim()
        # Handle quoted values (with optional trailing inline # comment) or
        # unquoted values with trailing inline # comments stripped.
        if ($raw -match '^"((?:[^"\\]|\\.)*)"(?:\s*(?:#.*)?)?$') {
            $raw = $Matches[1]
        }
        elseif ($raw -match "^'([^']*)'(?:\s*(?:#.*)?)?$") {
            $raw = $Matches[1]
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

function Format-RedactedUrlForError([string] $Value) {
    if (-not $Value) { return '<empty URL>' }
    $uri = $null
    if (-not [System.Uri]::TryCreate($Value.Trim(), [System.UriKind]::Absolute, [ref] $uri)) {
        return '<unparseable URL>'
    }
    $portSuffix = if (-not $uri.IsDefaultPort -and $uri.Port -gt 0) { ":$($uri.Port)" } else { '' }
    # Omit userinfo, path, query, and fragment so tokens carried in reverse-proxy
    # URLs are never exposed in launcher errors or logs.
    return "$($uri.Scheme)://$($uri.Host)$portSuffix"
}

function Test-ValidBareDeploymentName([string] $Value, [string] $RequiredPrefix) {
    if (-not $Value -or -not $Value.StartsWith($RequiredPrefix, [System.StringComparison]::Ordinal)) { return $false }
    if ($Value.Length -le $RequiredPrefix.Length) { return $false }
    # Convex 1.48+ builds anonymous deployment names from `path.basename(cwd)` which
    # may contain spaces or other valid folder characters. Reject path separators,
    # colons, control characters, quotes, and leading/trailing whitespace so names
    # stay safe single path segments and single-line env values.
    if ($Value -match '[/\\:\r\n\t\x00-\x1F\x7F"''`]') { return $false }
    if ($Value.Trim() -cne $Value) { return $false }
    return $true
}

function Test-ValidAnonymousDeployment([string] $Value) {
    if (-not $Value -or -not $Value.StartsWith('anonymous:', [System.StringComparison]::Ordinal)) { return $false }
    return (Test-ValidBareDeploymentName -Value $Value.Substring('anonymous:'.Length) -RequiredPrefix 'anonymous-')
}

function Test-ValidLinkedLocalDeployment([string] $Value) {
    if (-not $Value -or -not $Value.StartsWith('local:', [System.StringComparison]::Ordinal)) { return $false }
    return (Test-ValidBareDeploymentName -Value $Value.Substring('local:'.Length) -RequiredPrefix 'local-')
}

function Test-ValidManagedLocalDeployment([string] $Value) {
    return (Test-ValidAnonymousDeployment -Value $Value) -or (Test-ValidLinkedLocalDeployment -Value $Value)
}

function Assert-NoSymlinkedProjectLocalConvexState([string] $RepoRoot) {
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    $dotConvexDir = Join-Path $normalizedRoot '.convex'
    $localDir = Join-Path $dotConvexDir 'local'
    $defaultDir = Join-Path $localDir 'default'
    $pathsToCheck = @(
        $dotConvexDir
        $localDir
        $defaultDir
        (Join-Path $defaultDir 'config.json')
        (Join-Path $defaultDir 'convex_local_storage')
        (Join-Path $defaultDir 'convex_local_backend.sqlite3')
    )
    foreach ($candidatePath in $pathsToCheck) {
        if (-not (Test-Path -LiteralPath $candidatePath)) { continue }
        $item = Get-Item -LiteralPath $candidatePath -Force
        if ($item.LinkType -or (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
            throw "Refusing to use symlinked project-local Convex state path: $candidatePath"
        }
    }
}

function Format-LocalConvexEnvContent([string] $Deployment) {
    $formattedDeployment = if ($Deployment -match '[\s#]') { "`"$Deployment`"" } else { $Deployment }
    return @(
        '# Deployment used by `npx convex dev`'
        "CONVEX_DEPLOYMENT=$formattedDeployment"
        ''
        "VITE_CONVEX_URL=$(Get-LocalConvexUrl)"
        ''
        "VITE_CONVEX_SITE_URL=$(Get-LocalConvexSiteUrl)"
        ''
    ) -join "`n"
}

function Get-LinkedDeploymentErrorMessage([string] $Description, [string] $ResetHint = 'remove `.env.local` and `.convex/local/default`') {
    return ("This checkout has $Description rather than a local Convex deployment. " +
        'Starting a local backend in the same checkout can conflict with remote cloud, deploy-key, or self-hosted deployment configuration. ' +
        'Start that backend explicitly with `bun run convex:dev`, then launch native Buddy with `./run.ps1 -ConvexUrl <url>` ' +
        'or legacy Electron with `./run-electron.ps1 -ConvexUrl <url>` or `bun dev`. To switch to an anonymous local backend instead, ' +
        "$ResetHint.")
}

function Get-ProjectLocalConvexDeployment([string] $RepoRoot) {
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    Assert-NoSymlinkedProjectLocalConvexState -RepoRoot $normalizedRoot
    $localCfg = Read-ProjectLocalConvexConfig -RepoRoot $normalizedRoot
    if (-not $localCfg) { return $null }

    $depName = if ($localCfg.PSObject.Properties['deploymentName'] -and $localCfg.deploymentName) { [string]$localCfg.deploymentName } else { '' }
    $hasCloudMetadata = ($localCfg.PSObject.Properties['projectSlug'] -and $localCfg.projectSlug) -or
        ($localCfg.PSObject.Properties['teamSlug'] -and $localCfg.teamSlug) -or
        ($localCfg.PSObject.Properties['cloudProjectId'] -and $localCfg.cloudProjectId)

    if ((Test-ValidBareDeploymentName -Value $depName -RequiredPrefix 'anonymous-') -and -not $hasCloudMetadata) {
        return "anonymous:$depName"
    }
    if (Test-ValidBareDeploymentName -Value $depName -RequiredPrefix 'local-') {
        return "local:$depName"
    }
    $label = if ($depName) { "project-local non-local Convex state ($depName in .convex/local/default/config.json)" } else { 'project-local non-local Convex state (.convex/local/default/config.json)' }
    throw (Get-LinkedDeploymentErrorMessage -Description $label -ResetHint 'remove `.convex/local/default` and any `.env.local`')
}

function Resolve-ActiveConvexDeployment([string] $RepoRoot, [string] $EnvFile = '', [string] $FallbackDeployment = '') {
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    $localCfg = Read-ProjectLocalConvexConfig -RepoRoot $normalizedRoot
    if ($localCfg -and $localCfg.PSObject.Properties['deploymentName']) {
        $depName = [string]$localCfg.deploymentName
        if (Test-ValidBareDeploymentName -Value $depName -RequiredPrefix 'anonymous-') {
            return "anonymous:$depName"
        }
        if (Test-ValidBareDeploymentName -Value $depName -RequiredPrefix 'local-') {
            return "local:$depName"
        }
    }
    if ($EnvFile -and (Test-Path -LiteralPath $EnvFile)) {
        $envFileValues = Read-EnvFileValues -Path $EnvFile
        if (Test-ValidManagedLocalDeployment -Value ([string]$envFileValues['CONVEX_DEPLOYMENT'])) {
            return [string]$envFileValues['CONVEX_DEPLOYMENT']
        }
    }
    $dotEnvValues = Read-EnvFileValues -Path (Join-Path $normalizedRoot '.env.local')
    if (Test-ValidManagedLocalDeployment -Value ([string]$dotEnvValues['CONVEX_DEPLOYMENT'])) {
        return [string]$dotEnvValues['CONVEX_DEPLOYMENT']
    }
    return $FallbackDeployment
}

function Get-LegacyConvexStateDir([string] $Deployment) {
    if (Test-ValidAnonymousDeployment -Value $Deployment) {
        $bare = $Deployment.Substring('anonymous:'.Length)
        return Join-Path (Join-Path (Join-Path $HOME '.convex') 'anonymous-convex-backend-state') $bare
    }
    if (Test-ValidLinkedLocalDeployment -Value $Deployment) {
        $bare = $Deployment.Substring('local:'.Length)
        return Join-Path (Join-Path (Join-Path $HOME '.convex') 'convex-backend-state') $bare
    }
    return $null
}

function Get-LegacyAnonymousStateDir([string] $BareDeploymentName) {
    return Join-Path (Join-Path (Join-Path $HOME '.convex') 'anonymous-convex-backend-state') $BareDeploymentName
}

function Test-LegacyStateDirInUse([string] $LegacyDir) {
    $normalizedLegacy = (Get-NormalizedRepoRoot -RepoRoot $LegacyDir) -replace '[\\/]+$', ''
    $legacyForward = ($normalizedLegacy -replace '[\\/]', '/') + '/'
    $comparison = if ($IsWindows) { [System.StringComparison]::OrdinalIgnoreCase } else { [System.StringComparison]::Ordinal }

    if ($IsWindows) {
        $cimProcs = @(Get-CimInstance -ClassName Win32_Process -Property ProcessId, Name, CommandLine -ErrorAction SilentlyContinue |
            Where-Object {
                ($_.Name -like '*convex-local-backend*') -or
                ($_.CommandLine -and $_.CommandLine -match 'convex-local-backend')
            })
        $seenPids = @{}
        foreach ($proc in $cimProcs) {
            $seenPids[[int]$proc.ProcessId] = $true
            if (-not $proc.CommandLine) { return $true }
            $cmdForward = ([string]$proc.CommandLine) -replace '[\\/]', '/'
            if ($cmdForward.IndexOf($legacyForward, $comparison) -ge 0) {
                return $true
            }
            $storageFlag = Get-CommandLineFlagValue -CommandLine ([string]$proc.CommandLine) -Flag '--local-storage'
            if ($storageFlag) {
                $storageForward = ((Get-NormalizedRepoRoot -RepoRoot $storageFlag) -replace '[\\/]', '/') + '/'
                if ($storageForward.StartsWith($legacyForward, $comparison)) {
                    return $true
                }
            }
        }
        # Fail closed if a running convex-local-backend process was not visible via CIM.
        foreach ($proc in (Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -like '*convex-local-backend*' })) {
            if (-not $seenPids.ContainsKey([int]$proc.Id)) {
                return $true
            }
        }
        return $false
    }

    $psLines = & ps -eo pid=,args= 2>$null
    if ($LASTEXITCODE -ne 0) {
        # Fail closed if running processes cannot be inspected on Unix.
        return $true
    }
    foreach ($line in $psLines) {
        $text = [string]$line
        if ($text -notmatch 'convex-local-backend') { continue }
        $cmdForward = $text -replace '[\\/]', '/'
        if ($cmdForward.IndexOf($legacyForward, $comparison) -ge 0) {
            return $true
        }
        $storageFlag = Get-CommandLineFlagValue -CommandLine $text -Flag '--local-storage'
        if ($storageFlag) {
            $storageForward = ((Get-NormalizedRepoRoot -RepoRoot $storageFlag) -replace '[\\/]', '/') + '/'
            if ($storageForward.StartsWith($legacyForward, $comparison)) {
                return $true
            }
        }
    }
    return $false
}

function Set-PrivateDirectoryPermissions([string] $Path) {
    if ($IsWindows) {
        $currentUser = [Security.Principal.WindowsIdentity]::GetCurrent().User
        if (-not $currentUser) {
            throw "Could not determine current Windows user SID to restrict permissions on $Path."
        }
        # Build a fresh DACL-only DirectorySecurity so SetAccessControl never requires
        # SeSecurityPrivilege (non-elevated users can protect DACLs on directories they own).
        $acl = [Security.AccessControl.DirectorySecurity]::new()
        $acl.SetAccessRuleProtection($true, $false)
        $rule = [Security.AccessControl.FileSystemAccessRule]::new(
            $currentUser,
            [Security.AccessControl.FileSystemRights]::FullControl,
            ([Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [Security.AccessControl.InheritanceFlags]::ObjectInherit),
            [Security.AccessControl.PropagationFlags]::None,
            [Security.AccessControl.AccessControlType]::Allow
        )
        $acl.AddAccessRule($rule)
        [IO.FileSystemAclExtensions]::SetAccessControl([IO.DirectoryInfo]::new($Path), $acl)
        return
    }
    if (-not (Get-Command chmod -ErrorAction SilentlyContinue)) {
        throw "Refusing to import legacy Convex state without chmod to enforce owner-only permissions on $Path."
    }
    & chmod 700 -- $Path 2>$null
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to set owner-only permissions (0700) on $Path."
    }
}

function Set-PrivateFilePermissions([string] $Path) {
    if ($IsWindows) {
        $currentUser = [Security.Principal.WindowsIdentity]::GetCurrent().User
        if (-not $currentUser) {
            throw "Could not determine current Windows user SID to restrict permissions on $Path."
        }
        $acl = [Security.AccessControl.FileSecurity]::new()
        $acl.SetAccessRuleProtection($true, $false)
        $rule = [Security.AccessControl.FileSystemAccessRule]::new(
            $currentUser,
            [Security.AccessControl.FileSystemRights]::FullControl,
            [Security.AccessControl.AccessControlType]::Allow
        )
        $acl.AddAccessRule($rule)
        [IO.FileSystemAclExtensions]::SetAccessControl([IO.FileInfo]::new($Path), $acl)
        return
    }
    if (-not (Get-Command chmod -ErrorAction SilentlyContinue)) {
        throw "Refusing to import legacy Convex state without chmod to enforce owner-only permissions on $Path."
    }
    & chmod 600 -- $Path 2>$null
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to set owner-only permissions (0600) on $Path."
    }
}

function Ensure-PrivateProjectLocalConvexDir([string] $RepoRoot) {
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    Assert-NoSymlinkedProjectLocalConvexState -RepoRoot $normalizedRoot

    $dotConvexDir = Join-Path $normalizedRoot '.convex'
    $localParent = Join-Path $dotConvexDir 'local'
    foreach ($dirPath in $dotConvexDir, $localParent) {
        if (Test-Path -LiteralPath $dirPath) {
            $item = Get-Item -LiteralPath $dirPath -Force
            if ($item.LinkType -or (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
                throw "Refusing to write project-local Convex state through symlinked path: $dirPath"
            }
        }
        else {
            [IO.Directory]::CreateDirectory($dirPath) | Out-Null
        }
    }

    # Enforce owner-only permissions on `.convex/local` BEFORE Convex or legacy
    # import creates `.convex/local/default/config.json` (which stores adminKey
    # and instanceSecret) so shared checkouts on Windows and Unix never expose
    # credentials or database contents to other local users.
    Set-PrivateDirectoryPermissions -Path $localParent

    $localDefaultDir = Get-ExpectedConvexStateDir -RepoRoot $normalizedRoot
    if (Test-Path -LiteralPath $localDefaultDir -PathType Container) {
        Set-PrivateDirectoryPermissions -Path $localDefaultDir
        $localConfigPath = Get-ProjectLocalConvexConfigPath -RepoRoot $normalizedRoot
        if (Test-Path -LiteralPath $localConfigPath -PathType Leaf) {
            Set-PrivateFilePermissions -Path $localConfigPath
        }
    }

    $gitignorePath = Join-Path $dotConvexDir '.gitignore'
    if (-not (Test-Path -LiteralPath $gitignorePath)) {
        [IO.File]::WriteAllText($gitignorePath, "/*`n", [System.Text.UTF8Encoding]::new($false))
    }

    return $localParent
}

function Copy-DirectoryWithoutSymlinks([string] $SourceDir, [string] $DestinationDir) {
    $srcItem = Get-Item -LiteralPath $SourceDir -Force
    if ($srcItem.LinkType -or (($srcItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
        throw "Refusing to import symlinked legacy Convex state directory: $SourceDir"
    }
    [IO.Directory]::CreateDirectory($DestinationDir) | Out-Null
    Set-PrivateDirectoryPermissions -Path $DestinationDir
    foreach ($child in (Get-ChildItem -LiteralPath $SourceDir -Force)) {
        if ($child.LinkType -or (($child.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
            throw "Refusing to import symlinked entry inside legacy Convex state: $($child.FullName)"
        }
        $target = Join-Path $DestinationDir $child.Name
        if ($child.PSIsContainer) {
            Copy-DirectoryWithoutSymlinks -SourceDir $child.FullName -DestinationDir $target
        }
        else {
            [IO.File]::Copy($child.FullName, $target, $false)
            Set-PrivateFilePermissions -Path $target
        }
    }
}

function Import-LegacyLocalStateToCheckout([string] $RepoRoot, [string] $Deployment) {
    # Non-destructively copy an existing stopped legacy local or anonymous Convex
    # database into `<repoRoot>/.convex/local/default` so this checkout preserves
    # its existing data on one-command startup while remaining completely isolated
    # from both the user-wide legacy directory and any other checkout.
    if (-not (Test-ValidManagedLocalDeployment -Value $Deployment)) { return $false }
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    $isLinkedLocal = Test-ValidLinkedLocalDeployment -Value $Deployment
    $bareName = $Deployment.Substring($Deployment.IndexOf(':') + 1)
    $legacyDir = Get-LegacyConvexStateDir -Deployment $Deployment
    if (-not $legacyDir) { return $false }
    $legacyConfigPath = Join-Path $legacyDir 'config.json'
    if (-not (Test-Path -LiteralPath $legacyConfigPath -PathType Leaf)) {
        return $false
    }

    return (Invoke-WithConvexCheckoutLock -RepoRoot $normalizedRoot -ScriptBlock {
        Assert-NoSymlinkedProjectLocalConvexState -RepoRoot $normalizedRoot
        $localConfigPath = Get-ProjectLocalConvexConfigPath -RepoRoot $normalizedRoot
        if (Test-Path -LiteralPath $localConfigPath) {
            Get-ProjectLocalConvexDeployment -RepoRoot $normalizedRoot | Out-Null
            return $true
        }

        $localDefaultDir = Get-ExpectedConvexStateDir -RepoRoot $normalizedRoot
        if (Test-Path -LiteralPath $localDefaultDir) {
            throw ('This checkout already has an incomplete `.convex/local/default` directory without `config.json`. ' +
                'Remove `.convex/local/default` or start Convex manually with `bun run convex:dev`.')
        }

        $legacyDirItem = Get-Item -LiteralPath $legacyDir -Force
        $legacyCfgItem = Get-Item -LiteralPath $legacyConfigPath -Force
        if ($legacyDirItem.LinkType -or (($legacyDirItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) -or
            $legacyCfgItem.LinkType -or (($legacyCfgItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
            throw "Refusing to import symlinked legacy Convex state at $legacyDir."
        }

        try {
            $legacyCfg = Get-Content -LiteralPath $legacyConfigPath -Raw | ConvertFrom-Json -ErrorAction Stop
        }
        catch {
            throw "Legacy Convex config at $legacyConfigPath is unreadable JSON: $_"
        }
        if ($legacyCfg -isnot [System.Management.Automation.PSCustomObject]) {
            throw "Legacy Convex config at $legacyConfigPath must be a JSON object."
        }

        $cfgDepName = if ($legacyCfg -and $legacyCfg.PSObject.Properties['deploymentName'] -and $legacyCfg.deploymentName) {
            [string]$legacyCfg.deploymentName
        }
        else {
            ''
        }
        $hasUnexpectedLink = if ($isLinkedLocal) {
            ($cfgDepName -and ($cfgDepName -cne $bareName))
        }
        else {
            ($legacyCfg.PSObject.Properties['projectSlug'] -and $legacyCfg.projectSlug) -or
                ($legacyCfg.PSObject.Properties['teamSlug'] -and $legacyCfg.teamSlug) -or
                ($legacyCfg.PSObject.Properties['cloudProjectId'] -and $legacyCfg.cloudProjectId) -or
                ($cfgDepName -and ($cfgDepName -cne $bareName))
        }
        if ($hasUnexpectedLink) {
            throw (Get-LinkedDeploymentErrorMessage -Description "legacy Convex state at $legacyDir with linked or mismatched config" -ResetHint 'remove `.env.local` and `.convex/local/default`')
        }

        if (Test-LegacyStateDirInUse -LegacyDir $legacyDir) {
            throw ("Legacy Convex database at $legacyDir is currently in use by a running convex-local-backend process. " +
                'Stop that process before letting this checkout import an isolated project-local copy, ' +
                'or connect directly with `./run.ps1 -ConvexUrl <url>` or `./run-electron.ps1 -ConvexUrl <url>`.')
        }

        $localParent = Ensure-PrivateProjectLocalConvexDir -RepoRoot $normalizedRoot

        $stagingDir = Join-Path $localParent (".default.import-$PID-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
        try {
            Copy-DirectoryWithoutSymlinks -SourceDir $legacyDir -DestinationDir $stagingDir
            $legacyCfg | Add-Member -NotePropertyName deploymentName -NotePropertyValue $bareName -Force
            $stagedConfigPath = Join-Path $stagingDir 'config.json'
            [IO.File]::WriteAllText($stagedConfigPath, ($legacyCfg | ConvertTo-Json -Depth 10), [System.Text.UTF8Encoding]::new($false))
            Set-PrivateFilePermissions -Path $stagedConfigPath
            [IO.Directory]::Move($stagingDir, $localDefaultDir)
            $stagingDir = $null
        }
        finally {
            if ($stagingDir -and (Test-Path -LiteralPath $stagingDir)) {
                Remove-Item -LiteralPath $stagingDir -Recurse -Force -ErrorAction SilentlyContinue
            }
        }

        Write-LauncherStep "Imported legacy Convex database ($bareName) into checkout-local .convex/local/default." 'Yellow'
        return $true
    })
}

function Assert-NoLegacyStateCollision([string] $RepoRoot, [string[]] $Deployments = @()) {
    # Always reject symlinked/junctioned `.convex` paths first so another checkout's
    # database can never masquerade as checkout-local state. When a checkout has no
    # project-local `.convex/local/default/config.json`, refuse if Convex 1.48+ would
    # resolve to a user-wide legacy directory under `~/.convex/*convex-backend-state/`.
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    Assert-NoSymlinkedProjectLocalConvexState -RepoRoot $normalizedRoot
    if (Test-Path -LiteralPath (Get-ProjectLocalConvexConfigPath -RepoRoot $normalizedRoot)) {
        return
    }
    $leaf = Split-Path -Leaf $normalizedRoot
    $anonNames = [System.Collections.Generic.List[string]]::new()
    $localNames = [System.Collections.Generic.List[string]]::new()
    foreach ($candidateDep in $Deployments) {
        if (Test-ValidAnonymousDeployment -Value $candidateDep) {
            $bare = $candidateDep.Substring('anonymous:'.Length)
            if ($anonNames -cnotcontains $bare) { $anonNames.Add($bare) }
        }
        elseif (Test-ValidLinkedLocalDeployment -Value $candidateDep) {
            $bare = $candidateDep.Substring('local:'.Length)
            if ($localNames -cnotcontains $bare) { $localNames.Add($bare) }
        }
    }
    $fallbackName = "anonymous-$leaf"
    if ($anonNames -cnotcontains $fallbackName) {
        $anonNames.Add($fallbackName)
    }

    $anonLegacyRoot = Join-Path (Join-Path $HOME '.convex') 'anonymous-convex-backend-state'
    foreach ($candidate in $anonNames) {
        $legacyDir = Join-Path $anonLegacyRoot $candidate
        if (Test-Path -LiteralPath $legacyDir -PathType Container) {
            throw ('This checkout has no project-local Convex state (`.convex/local/default/config.json`), ' +
                "and a legacy user-wide Convex database already exists at $legacyDir. " +
                'Managed local launch requires checkout-isolated state so separate checkouts never share or push functions to the same legacy database. ' +
                'Move or remove that legacy directory, or start that legacy backend explicitly with `bun run convex:dev` and connect with `./run.ps1 -ConvexUrl <url>` or `./run-electron.ps1 -ConvexUrl <url>`.')
        }
    }

    if ($localNames.Count -gt 0) {
        $localLegacyRoot = Join-Path (Join-Path $HOME '.convex') 'convex-backend-state'
        if (Test-Path -LiteralPath $localLegacyRoot -PathType Container) {
            foreach ($dir in (Get-ChildItem -LiteralPath $localLegacyRoot -Directory -ErrorAction SilentlyContinue)) {
                foreach ($bare in $localNames) {
                    if ($dir.Name -ceq $bare -or $dir.Name.StartsWith("$bare-", [System.StringComparison]::Ordinal) -or $bare.StartsWith("$($dir.Name)-", [System.StringComparison]::Ordinal)) {
                        throw ('This checkout has no project-local Convex state (`.convex/local/default/config.json`), ' +
                            "and a legacy user-wide local Convex database already exists at $($dir.FullName). " +
                            'Managed local launch requires checkout-isolated state so separate checkouts never share or push functions to the same legacy database. ' +
                            'Move or remove that legacy directory, or start that legacy backend explicitly with `bun run convex:dev` and connect with `./run.ps1 -ConvexUrl <url>` or `./run-electron.ps1 -ConvexUrl <url>`.')
                    }
                }
            }
        }
    }
}

function Resolve-LocalConvexDeployment([string] $RepoRoot) {
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    # Guard against symlinked `.convex` paths and remote/non-local state even when .env.local is absent.
    $existingLocalDep = Get-ProjectLocalConvexDeployment -RepoRoot $normalizedRoot

    $envLocalPath = Join-Path $normalizedRoot '.env.local'
    $dotEnvPath = Join-Path $normalizedRoot '.env'
    $hasEnvLocal = Test-Path -LiteralPath $envLocalPath
    $envLocalValues = if ($hasEnvLocal) { Read-EnvFileValues -Path $envLocalPath } else { @{} }
    $dotEnvValues = if (Test-Path -LiteralPath $dotEnvPath) { Read-EnvFileValues -Path $dotEnvPath } else { @{} }

    # Merge .env and .env.local with Convex precedence (.env.local overrides .env)
    # so a partial .env.local (with unrelated keys) never hides a linked, deploy-key,
    # or self-hosted configuration defined in .env.
    $effectiveSelfHostedUrl = if ($envLocalValues['CONVEX_SELF_HOSTED_URL']) { $envLocalValues['CONVEX_SELF_HOSTED_URL'] } else { $dotEnvValues['CONVEX_SELF_HOSTED_URL'] }
    $effectiveSelfHostedKey = if ($envLocalValues['CONVEX_SELF_HOSTED_ADMIN_KEY']) { $envLocalValues['CONVEX_SELF_HOSTED_ADMIN_KEY'] } else { $dotEnvValues['CONVEX_SELF_HOSTED_ADMIN_KEY'] }
    if ($effectiveSelfHostedUrl -or $effectiveSelfHostedKey) {
        $fromLocal = [bool]($envLocalValues['CONVEX_SELF_HOSTED_URL'] -or $envLocalValues['CONVEX_SELF_HOSTED_ADMIN_KEY'])
        $source = if ($fromLocal) { '.env.local' } else { '.env' }
        $hint = if ($fromLocal) { 'remove `.env.local` and `.convex/local/default`' } else { 'remove the Convex settings from `.env` (and any `.env.local` or `.convex/local/default`)' }
        throw (Get-LinkedDeploymentErrorMessage -Description "self-hosted Convex settings (CONVEX_SELF_HOSTED_URL/CONVEX_SELF_HOSTED_ADMIN_KEY) in $source" -ResetHint $hint)
    }

    foreach ($deployKeyName in @('CONVEX_DEPLOY_KEY', 'CONVEX_DEPLOYMENT_TOKEN')) {
        $effectiveDeployKey = if ($envLocalValues[$deployKeyName]) { $envLocalValues[$deployKeyName] } else { $dotEnvValues[$deployKeyName] }
        if ($effectiveDeployKey) {
            $fromLocal = [bool]$envLocalValues[$deployKeyName]
            $source = if ($fromLocal) { '.env.local' } else { '.env' }
            $hint = if ($fromLocal) { 'remove `.env.local` and `.convex/local/default`' } else { 'remove `' + $deployKeyName + '` from `.env` (and any `.env.local` or `.convex/local/default`)' }
            throw (Get-LinkedDeploymentErrorMessage -Description "a deploy-key Convex configuration ($deployKeyName) in $source" -ResetHint $hint)
        }
    }

    foreach ($urlKey in @('VITE_CONVEX_URL', 'VITE_CONVEX_SITE_URL')) {
        $valFromLocal = $envLocalValues[$urlKey]
        $valFromDotEnv = $dotEnvValues[$urlKey]
        $effectiveUrl = if ($valFromLocal) { $valFromLocal } else { $valFromDotEnv }
        if ($effectiveUrl -and -not (Test-LoopbackHttpUrl -Value $effectiveUrl)) {
            $fromLocal = [bool]$valFromLocal
            $source = if ($fromLocal) { '.env.local' } else { '.env' }
            $hint = if ($fromLocal) { 'remove `.env.local` and `.convex/local/default`' } else { 'remove `' + $urlKey + '` from `.env` (and any `.env.local` or `.convex/local/default`)' }
            $safeUrl = Format-RedactedUrlForError -Value $effectiveUrl
            throw (Get-LinkedDeploymentErrorMessage -Description "a non-loopback $urlKey ($safeUrl) in $source" -ResetHint $hint)
        }
    }

    $configuredFromLocal = $envLocalValues['CONVEX_DEPLOYMENT']
    $configuredFromDotEnv = $dotEnvValues['CONVEX_DEPLOYMENT']
    $configured = if ($configuredFromLocal) { $configuredFromLocal } else { $configuredFromDotEnv }
    if ($configured) {
        if (Test-ValidManagedLocalDeployment -Value $configured) {
            if ($existingLocalDep) {
                $bothAnon = (Test-ValidAnonymousDeployment -Value $configured) -and (Test-ValidAnonymousDeployment -Value $existingLocalDep)
                if ($bothAnon -or ($existingLocalDep -ceq $configured)) {
                    return $existingLocalDep
                }
                $fromLocal = [bool]$configuredFromLocal
                $source = if ($fromLocal) { '.env.local' } else { '.env' }
                throw ("Checkout Convex deployment mismatch: $source selects $configured, " +
                    "but .convex/local/default/config.json is configured for $existingLocalDep. " +
                    'Align `.env.local` and `.convex/local/default`, or start Convex manually with `bun run convex:dev`.')
            }
            # If this checkout's .env.local/.env points to an existing stopped legacy
            # local/anonymous database, copy it once into checkout-local `.convex/local/default`
            # so startup succeeds with existing data while never writing to or sharing
            # the user-wide legacy directory across checkouts.
            if (Import-LegacyLocalStateToCheckout -RepoRoot $normalizedRoot -Deployment $configured) {
                $importedDep = Get-ProjectLocalConvexDeployment -RepoRoot $normalizedRoot
                if ($importedDep) { return $importedDep }
                return $configured
            }
            Assert-NoLegacyStateCollision -RepoRoot $normalizedRoot -Deployments @($configured)
            return $configured
        }
        $fromLocal = [bool]$configuredFromLocal
        $source = if ($fromLocal) { '.env.local' } else { '.env' }
        $hint = if ($fromLocal) { 'remove `.env.local` and `.convex/local/default`' } else { 'remove `CONVEX_DEPLOYMENT` from `.env` (and any `.env.local` or `.convex/local/default`)' }
        throw (Get-LinkedDeploymentErrorMessage -Description "CONVEX_DEPLOYMENT=$configured in $source" -ResetHint $hint)
    }

    if ($existingLocalDep -and (Test-ValidLinkedLocalDeployment -Value $existingLocalDep)) {
        return $existingLocalDep
    }

    $deployment = if ($existingLocalDep) { $existingLocalDep } else { Get-DefaultAnonymousDeploymentName -RepoRoot $normalizedRoot }

    # No CONVEX_DEPLOYMENT configured in .env.local or .env. If this checkout also
    # has no project-local config yet, check BOTH the generated deployment name and
    # the checkout basename fallback against user-wide legacy state before writing
    # `.env.local` or launching Convex.
    if (-not $existingLocalDep) {
        Assert-NoLegacyStateCollision -RepoRoot $normalizedRoot -Deployments @($deployment)
    }

    if (-not $hasEnvLocal) {
        $deployment = Invoke-WithConvexCheckoutLock -RepoRoot $normalizedRoot -ScriptBlock {
            if (Test-Path -LiteralPath $envLocalPath) {
                $existingEnv = Read-EnvFileValues -Path $envLocalPath
                $existingDep = [string]$existingEnv['CONVEX_DEPLOYMENT']
                if (Test-ValidManagedLocalDeployment -Value $existingDep) {
                    return $existingDep
                }
                return $deployment
            }
            Write-LauncherStep "Creating .env.local for local anonymous Convex backend ($deployment)..." 'Yellow'
            $tmpEnvPath = "$envLocalPath.tmp.$PID"
            try {
                [IO.File]::WriteAllText($tmpEnvPath, (Format-LocalConvexEnvContent -Deployment $deployment), [System.Text.UTF8Encoding]::new($false))
                # Create-only move: if another process created .env.local concurrently,
                # keep that file instead of overwriting endpoint values Convex saved.
                [IO.File]::Move($tmpEnvPath, $envLocalPath)
                $tmpEnvPath = $null
            }
            catch [IO.IOException] {
                if (-not (Test-Path -LiteralPath $envLocalPath)) { throw }
            }
            finally {
                if ($tmpEnvPath -and (Test-Path -LiteralPath $tmpEnvPath)) {
                    Remove-Item -LiteralPath $tmpEnvPath -Force -ErrorAction SilentlyContinue
                }
            }
            return $deployment
        }
    }
    return $deployment
}

function Write-LocalConvexEnvFile([string] $RepoRoot, [string] $Deployment) {
    $envFile = Get-ConvexEnvFilePath -RepoRoot $RepoRoot
    [IO.File]::WriteAllText($envFile, (Format-LocalConvexEnvContent -Deployment $Deployment), [System.Text.UTF8Encoding]::new($false))
    return $envFile
}

function Invoke-RepoSetupIfNeeded([string] $RepoRoot, [bool] $RunSetup) {
    if ($RunSetup) {
        Write-LauncherStep 'Running bun run setup...'
        & bun run setup
        if ($LASTEXITCODE -ne 0) {
            throw "bun run setup failed with exit code $LASTEXITCODE"
        }
        return
    }
    if (-not (Test-Path -LiteralPath (Join-Path $RepoRoot 'node_modules'))) {
        # Neither run.ps1 nor run-electron.ps1 invokes Aspire; only install JS
        # dependencies on implicit first-run bootstrap so fresh checkouts without
        # Aspire installed can still start local Convex and Buddy.
        Write-LauncherStep 'Installing JS dependencies (bun install --frozen-lockfile)...'
        & bun install --frozen-lockfile
        if ($LASTEXITCODE -ne 0) {
            throw "bun install --frozen-lockfile failed with exit code $LASTEXITCODE"
        }
    }
}

function Format-StartProcessArgument([string[]] $Arguments) {
    # PowerShell Start-Process joins -ArgumentList into a single command-line string
    # on both Windows and Unix, so quote any argument containing whitespace or quotes.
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
    $rawOwners = Get-ListeningPortOwners -Port $Port
    $pids = if ($null -eq $rawOwners) { @() } else { @($rawOwners) }
    if ($pids.Count -eq 0 -and $IsWindows) {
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
    [bool] $StopWhenIdle = $false,
    [bool] $KeepRunning = $false,
    [int] $StarterPid = 0,
    [long] $StarterStartTimeTicks = 0
) {
    $receiptPath = Get-ConvexReceiptPath -RepoRoot $RepoRoot
    $receipt = [ordered]@{
        repoRoot              = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
        deployment            = $Deployment
        pid                   = $ServerPid
        startTimeTicks        = $StartTimeTicks
        apiUrl                = $ApiUrl
        siteUrl               = $SiteUrl
        ready                 = $Ready
        stopWhenIdle          = $StopWhenIdle
        keepRunning           = $KeepRunning
        starterPid            = $StarterPid
        starterStartTimeTicks = $StarterStartTimeTicks
    } | ConvertTo-Json
    # Write atomically via a temp file + overwrite move so concurrent readers
    # never observe an empty or partially written receipt.
    $tmpPath = "$receiptPath.tmp.$PID"
    [IO.File]::WriteAllText($tmpPath, $receipt, [System.Text.UTF8Encoding]::new($false))
    [IO.File]::Move($tmpPath, $receiptPath, $true)
}

function Get-ReceiptStarterPid($Receipt) {
    if ($Receipt -and $Receipt.PSObject.Properties['starterPid'] -and $Receipt.starterPid) {
        return [int]$Receipt.starterPid
    }
    return 0
}

function Get-ReceiptStarterStartTicks($Receipt) {
    if ($Receipt -and $Receipt.PSObject.Properties['starterStartTimeTicks'] -and $Receipt.starterStartTimeTicks) {
        return [long]$Receipt.starterStartTimeTicks
    }
    return [long]0
}

function Read-ConvexReceipt([string] $RepoRoot) {
    $receiptPath = Get-ConvexReceiptPath -RepoRoot $RepoRoot
    if (-not (Test-Path -LiteralPath $receiptPath)) { return $null }
    try {
        return (Get-Content -LiteralPath $receiptPath -Raw | ConvertFrom-Json -ErrorAction Stop)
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
        if (Test-Path -LiteralPath $receiptPath) {
            Remove-Item -LiteralPath $receiptPath -Force -ErrorAction SilentlyContinue
        }
    }
}

function Get-ConvexLogText([string] $RepoRoot) {
    $text = foreach ($file in (Get-ConvexLogPath -RepoRoot $RepoRoot), (Get-ConvexErrLogPath -RepoRoot $RepoRoot)) {
        if (Test-Path -LiteralPath $file) { Get-Content -LiteralPath $file -Raw -ErrorAction SilentlyContinue }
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
            $safeUrl = Format-RedactedUrlForError -Value $dotEnvLocal['VITE_CONVEX_URL']
            throw "Convex wrote a non-loopback VITE_CONVEX_URL ($safeUrl) to .env.local during local launch."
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

function Get-CheckoutLocalDeployments([string] $RepoRoot, [string] $RequestedDeployment = '') {
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    $deployments = [System.Collections.Generic.List[string]]::new()
    $addIfValid = {
        param([string] $Candidate)
        if ((Test-ValidManagedLocalDeployment -Value $Candidate) -and ($deployments -cnotcontains $Candidate)) {
            $deployments.Add($Candidate)
        }
    }

    $localCfg = Read-ProjectLocalConvexConfig -RepoRoot $normalizedRoot
    if ($localCfg -and $localCfg.PSObject.Properties['deploymentName']) {
        $depName = [string]$localCfg.deploymentName
        if (Test-ValidBareDeploymentName -Value $depName -RequiredPrefix 'anonymous-') {
            & $addIfValid "anonymous:$depName"
        }
        elseif (Test-ValidBareDeploymentName -Value $depName -RequiredPrefix 'local-') {
            & $addIfValid "local:$depName"
        }
    }

    $envFile = Get-ConvexEnvFilePath -RepoRoot $normalizedRoot
    if (Test-Path -LiteralPath $envFile) {
        $envValues = Read-EnvFileValues -Path $envFile
        & $addIfValid ([string]$envValues['CONVEX_DEPLOYMENT'])
    }

    $dotEnvValues = Read-EnvFileValues -Path (Join-Path $normalizedRoot '.env.local')
    & $addIfValid ([string]$dotEnvValues['CONVEX_DEPLOYMENT'])

    & $addIfValid $RequestedDeployment
    return @($deployments)
}

function Test-DeploymentMatchesCheckout([string] $RepoRoot, [string] $ReceiptDeployment, [string] $RequestedDeployment) {
    if (-not (Test-ValidManagedLocalDeployment -Value $ReceiptDeployment)) { return $false }
    $known = @(Get-CheckoutLocalDeployments -RepoRoot $RepoRoot -RequestedDeployment $RequestedDeployment)
    foreach ($dep in $known) {
        if ($ReceiptDeployment -ceq $dep) { return $true }
    }
    return $false
}

function Get-VerifiedReusableEndpointFromReceipt([string] $RepoRoot, [string] $Deployment, $Receipt) {
    # Only reuse a managed backend verified by THIS checkout's per-repo receipt:
    # exact normalized repo root (case-sensitive on case-sensitive filesystems),
    # matching deployment (accounting for Convex 1.48+ renaming a fresh checkout),
    # live tracked watcher PID, AND the listening API socket must belong to the
    # watcher's process tree.
    if (-not $Receipt) { return $null }
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    $serverPid = if ($Receipt.PSObject.Properties['pid'] -and $Receipt.pid) { [int]$Receipt.pid } else { 0 }
    $startTicks = Get-ReceiptStartTicks -Receipt $Receipt

    if (-not (Test-TrackedProcessAlive -ProcessId $serverPid -StartTimeTicks $startTicks)) {
        return $null
    }
    if (-not (Test-RepoRootEqual -Left ([string]$Receipt.repoRoot) -Right $normalizedRoot)) {
        return $null
    }

    $activeDeployment = Resolve-ActiveConvexDeployment -RepoRoot $normalizedRoot -EnvFile (Get-ConvexEnvFilePath -RepoRoot $normalizedRoot) -FallbackDeployment $Deployment
    $isReady = $Receipt.PSObject.Properties['ready'] -and [bool]$Receipt.ready
    if (-not (Test-DeploymentMatchesCheckout -RepoRoot $normalizedRoot -ReceiptDeployment ([string]$Receipt.deployment) -RequestedDeployment $Deployment)) {
        return $null
    }

    if ($isReady -and (Test-LoopbackHttpUrl -Value ([string]$Receipt.apiUrl))) {
        $uri = [System.Uri]([string]$Receipt.apiUrl)
        $portVerified = Test-PortOwnedByProcessTree -Port $uri.Port -RootPid $serverPid
        if (-not $portVerified -and -not $IsWindows -and -not (Test-HasSocketOwnerInspectionTool)) {
            $portVerified = Test-PortOwnedByWatcherChildOnUnix -Port $uri.Port -RootPid $serverPid `
                -RepoRoot $normalizedRoot -ApiUrl ([string]$Receipt.apiUrl) -ExpectedDeployment $activeDeployment
        }
        if ($portVerified) {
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
            $liveVerified = Test-PortOwnedByProcessTree -Port $liveUri.Port -RootPid $serverPid
            if (-not $liveVerified -and -not $IsWindows -and -not (Test-HasSocketOwnerInspectionTool)) {
                $liveVerified = Test-PortOwnedByWatcherChildOnUnix -Port $liveUri.Port -RootPid $serverPid `
                    -RepoRoot $normalizedRoot -ApiUrl $resolved.ApiUrl -ExpectedDeployment $activeDeployment
            }
            if ($liveVerified) {
                $stopWhenIdle = $Receipt.PSObject.Properties['stopWhenIdle'] -and [bool]$Receipt.stopWhenIdle
                $keepRunning = $Receipt.PSObject.Properties['keepRunning'] -and [bool]$Receipt.keepRunning
                $starterPid = Get-ReceiptStarterPid -Receipt $Receipt
                $starterTicks = Get-ReceiptStarterStartTicks -Receipt $Receipt
                Write-ConvexReceipt -RepoRoot $normalizedRoot -Deployment $activeDeployment -ServerPid $serverPid `
                    -StartTimeTicks $startTicks -ApiUrl $resolved.ApiUrl -SiteUrl $resolved.SiteUrl `
                    -Ready $true -StopWhenIdle $stopWhenIdle -KeepRunning $keepRunning `
                    -StarterPid $starterPid -StarterStartTimeTicks $starterTicks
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

function Find-ExternalCheckoutConvexEndpoint([string] $RepoRoot, [string] $Deployment) {
    # Reuse a healthy local/anonymous convex-local-backend started through the documented
    # workflow (such as `scripts/runServer.ps1` or `bun run convex:dev`) ONLY when
    # the listening process is verified as `convex-local-backend` running with THIS
    # checkout's exact `--instance-name`. Never accept arbitrary services or another
    # checkout's backend.
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    try {
        Assert-NoSymlinkedProjectLocalConvexState -RepoRoot $normalizedRoot
    }
    catch {
        return $null
    }
    $candidateDeployments = @(Get-CheckoutLocalDeployments -RepoRoot $normalizedRoot -RequestedDeployment $Deployment)
    if ($candidateDeployments.Count -eq 0) { return $null }

    try {
        $endpoint = Resolve-ReadyConvexEndpoint -RepoRoot $normalizedRoot
    }
    catch {
        return $null
    }
    if (-not $endpoint -or -not (Test-LoopbackHttpUrl -Value $endpoint.ApiUrl)) { return $null }
    $uri = [System.Uri]$endpoint.ApiUrl
    $rawOwners = Get-ListeningPortOwners -Port $uri.Port
    if ($null -eq $rawOwners) { return $null }
    $owners = @($rawOwners)
    if ($owners.Count -eq 0) { return $null }

    foreach ($ownerPid in $owners) {
        $cmdLine = Get-ProcessCommandLine -ProcessId ([int]$ownerPid)
        if (-not $cmdLine) { continue }
        $proc = Get-Process -Id ([int]$ownerPid) -ErrorAction SilentlyContinue
        $isConvexBackend = ($proc -and $proc.ProcessName -like '*convex-local-backend*') -or
            ($cmdLine -match 'convex-local-backend')
        if (-not $isConvexBackend) { continue }

        $actualInstance = Get-ProcessFlagValue -ProcessId ([int]$ownerPid) -CommandLine $cmdLine -Flag '--instance-name'
        $actualStorage = Get-ProcessFlagValue -ProcessId ([int]$ownerPid) -CommandLine $cmdLine -Flag '--local-storage'
        if (-not $actualInstance -or -not $actualStorage) { continue }
        $normalizedActualStorage = Get-NormalizedRepoRoot -RepoRoot $actualStorage

        foreach ($dep in $candidateDeployments) {
            $instanceName = $dep.Substring($dep.IndexOf(':') + 1)
            if ($actualInstance -cne $instanceName) { continue }
            # Prefer strict checkout-local storage verification (<repoRoot>/.convex/local/default).
            $expectedStateDir = Get-ExpectedConvexStateDir -RepoRoot $normalizedRoot
            $expectedStorage = Get-NormalizedRepoRoot -RepoRoot (Join-Path $expectedStateDir 'convex_local_storage')
            if (Test-RepoRootEqual -Left $normalizedActualStorage -Right $expectedStorage) {
                return [pscustomobject]@{
                    ApiUrl    = $endpoint.ApiUrl
                    SiteUrl   = $endpoint.SiteUrl
                    ServerPid = [int]$ownerPid
                }
            }
            # For an already-running legacy local/anonymous backend started through this
            # checkout's documented workflow (e.g. `scripts/runServer.ps1`), accept it
            # ONLY when the backend's parent process chain proves it was spawned from
            # THIS checkout's `node_modules/convex` AND its `--local-storage` matches
            # that exact legacy directory.
            $legacyDir = Get-LegacyConvexStateDir -Deployment $dep
            if ($legacyDir) {
                $legacyStorage = Get-NormalizedRepoRoot -RepoRoot (Join-Path $legacyDir 'convex_local_storage')
                if ((Test-RepoRootEqual -Left $normalizedActualStorage -Right $legacyStorage) -and (Test-ProcessAncestorMatchesRepo -ProcessId ([int]$ownerPid) -RepoRoot $normalizedRoot)) {
                    return [pscustomobject]@{
                        ApiUrl    = $endpoint.ApiUrl
                        SiteUrl   = $endpoint.SiteUrl
                        ServerPid = [int]$ownerPid
                    }
                }
            }
        }
    }

    return $null
}

function Get-ConvexInstanceName([string] $ApiUrl) {
    if (-not (Test-LoopbackHttpUrl -Value $ApiUrl)) { return $null }
    try {
        $resp = Invoke-WebRequest -Method Get -Uri ($ApiUrl.TrimEnd('/') + '/instance_name') -TimeoutSec 2 -ErrorAction Stop
        if ($resp.StatusCode -eq 200 -and $resp.Content) {
            return ([string]$resp.Content).Trim()
        }
    }
    catch {
        Write-Verbose "Could not query Convex instance name at ${ApiUrl}: $_"
    }
    return $null
}

function Test-PortOwnedByWatcherChildOnUnix([int] $Port, [int] $RootPid, [string] $RepoRoot, [string] $ApiUrl, [string] $ExpectedDeployment = '') {
    # Fallback ONLY for Unix hosts without lsof/ss/fuser: require BOTH a live
    # `convex-local-backend` descendant of $RootPid running with this checkout's
    # exact `--port` and `--local-storage` under `.convex/local/default` AND the
    # live loopback listener answering `/instance_name` with that exact child's
    # `--instance-name` plus a passing `bookmarks:listCategories` readiness query.
    if ($Port -le 0 -or $RootPid -le 0 -or -not (Test-LoopbackHttpUrl -Value $ApiUrl)) { return $false }
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    $parentMap = Get-ProcessParentMap
    if ($parentMap.Count -eq 0) { return $false }

    $childrenByParent = @{}
    foreach ($entry in $parentMap.GetEnumerator()) {
        $childPid = [int]$entry.Key
        $parentPid = [int]$entry.Value
        if (-not $childrenByParent.ContainsKey($parentPid)) {
            $childrenByParent[$parentPid] = [System.Collections.Generic.List[int]]::new()
        }
        $childrenByParent[$parentPid].Add($childPid)
    }

    $queue = [System.Collections.Generic.Queue[int]]::new()
    $visited = [System.Collections.Generic.HashSet[int]]::new()
    $queue.Enqueue($RootPid)
    [void]$visited.Add($RootPid)

    $expectedStorage = Get-NormalizedRepoRoot -RepoRoot (Join-Path (Get-ExpectedConvexStateDir -RepoRoot $normalizedRoot) 'convex_local_storage')
    $matchedInstance = $null

    while ($queue.Count -gt 0) {
        $current = $queue.Dequeue()
        if ($childrenByParent.ContainsKey($current)) {
            foreach ($child in $childrenByParent[$current]) {
                if (-not $visited.Add($child)) { continue }
                $queue.Enqueue($child)
                $cmdLine = Get-ProcessCommandLine -ProcessId $child
                if (-not $cmdLine -or $cmdLine -notmatch 'convex-local-backend') { continue }
                $actualPort = Get-ProcessFlagValue -ProcessId $child -CommandLine $cmdLine -Flag '--port'
                $parsedPort = 0
                if (-not $actualPort -or -not [int]::TryParse($actualPort, [ref]$parsedPort) -or $parsedPort -ne $Port) { continue }
                $actualStorage = Get-ProcessFlagValue -ProcessId $child -CommandLine $cmdLine -Flag '--local-storage'
                $actualInstance = Get-ProcessFlagValue -ProcessId $child -CommandLine $cmdLine -Flag '--instance-name'
                if (-not $actualStorage -or -not $actualInstance) { continue }
                if (Test-RepoRootEqual -Left (Get-NormalizedRepoRoot -RepoRoot $actualStorage) -Right $expectedStorage) {
                    $matchedInstance = $actualInstance
                    break
                }
            }
            if ($matchedInstance) { break }
        }
    }

    if (-not $matchedInstance) { return $false }
    $liveInstance = Get-ConvexInstanceName -ApiUrl $ApiUrl
    if (-not $liveInstance -or $liveInstance -cne $matchedInstance) { return $false }
    $matchedDep = if ($matchedInstance.StartsWith('anonymous-', [System.StringComparison]::Ordinal)) {
        "anonymous:$matchedInstance"
    }
    elseif ($matchedInstance.StartsWith('local-', [System.StringComparison]::Ordinal)) {
        "local:$matchedInstance"
    }
    else {
        return $false
    }
    if (-not (Test-DeploymentMatchesCheckout -RepoRoot $normalizedRoot -ReceiptDeployment $matchedDep -RequestedDeployment $ExpectedDeployment)) {
        return $false
    }
    return (Test-ConvexFunctionsReady -ApiUrl $ApiUrl)
}

function Test-ConvexFunctionsReady([string] $ApiUrl) {
    if (-not (Test-LoopbackHttpUrl -Value $ApiUrl)) { return $false }
    try {
        $body = '{"path":"bookmarks:listCategories","args":{},"format":"json"}'
        $response = Invoke-RestMethod -Method Post -Uri ($ApiUrl.TrimEnd('/') + '/api/query') `
            -ContentType 'application/json' -Body $body -TimeoutSec 2 -ErrorAction Stop
        return ($null -ne $response -and $response.PSObject.Properties['status'] -and $response.status -eq 'success')
    }
    catch {
        return $false
    }
}

function Test-HasLiveManagedConvexReceipt([string] $NormalizedRoot) {
    $receipt = Read-ConvexReceipt -RepoRoot $NormalizedRoot
    if ($receipt -and (Test-RepoRootEqual -Left ([string]$receipt.repoRoot) -Right $NormalizedRoot)) {
        $receiptPid = if ($receipt.PSObject.Properties['pid'] -and $receipt.pid) { [int]$receipt.pid } else { 0 }
        $receiptTicks = Get-ReceiptStartTicks -Receipt $receipt
        if (Test-TrackedProcessAlive -ProcessId $receiptPid -StartTimeTicks $receiptTicks) {
            return $true
        }
    }
    return $false
}

function Find-RunningCheckoutConvexEndpoint([string] $RepoRoot) {
    # Detect an already-running UNMANAGED local Convex backend (linked local OR
    # anonymous) belonging strictly to THIS checkout — verified by convex-local-backend
    # identity, checkout-local storage or checkout `node_modules/convex` ancestor,
    # and live function readiness — before refusing linked state for managed startup.
    # Never override a checkout whose .env.local/.env selects a cloud/remote deployment,
    # and if a live managed launcher receipt exists for this checkout, return $null so
    # callers go through Enter-ManagedConvexSession and register a client lease.
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    try {
        Assert-NoSymlinkedProjectLocalConvexState -RepoRoot $normalizedRoot
    }
    catch {
        return $null
    }

    $envLocalPath = Join-Path $normalizedRoot '.env.local'
    $dotEnvPath = Join-Path $normalizedRoot '.env'
    $envLocalValues = if (Test-Path -LiteralPath $envLocalPath) { Read-EnvFileValues -Path $envLocalPath } else { @{} }
    $dotEnvValues = if (Test-Path -LiteralPath $dotEnvPath) { Read-EnvFileValues -Path $dotEnvPath } else { @{} }

    foreach ($deployKeyName in @('CONVEX_DEPLOY_KEY', 'CONVEX_DEPLOYMENT_TOKEN')) {
        $effectiveDeployKey = if ($envLocalValues[$deployKeyName]) { $envLocalValues[$deployKeyName] } else { $dotEnvValues[$deployKeyName] }
        if ($effectiveDeployKey) { return $null }
    }

    $effectiveViteUrl = if ($envLocalValues['VITE_CONVEX_URL']) { $envLocalValues['VITE_CONVEX_URL'] } else { $dotEnvValues['VITE_CONVEX_URL'] }
    if ($effectiveViteUrl -and -not (Test-LoopbackHttpUrl -Value $effectiveViteUrl)) { return $null }

    $effectiveSelfHostedUrl = if ($envLocalValues['CONVEX_SELF_HOSTED_URL']) { $envLocalValues['CONVEX_SELF_HOSTED_URL'] } else { $dotEnvValues['CONVEX_SELF_HOSTED_URL'] }
    if ($effectiveSelfHostedUrl -and -not (Test-LoopbackHttpUrl -Value $effectiveSelfHostedUrl)) { return $null }

    $effectiveDeployment = if ($envLocalValues['CONVEX_DEPLOYMENT']) { $envLocalValues['CONVEX_DEPLOYMENT'] } else { $dotEnvValues['CONVEX_DEPLOYMENT'] }
    if ($effectiveDeployment -and -not ($effectiveDeployment -cmatch '^(?:anonymous|local):')) {
        return $null
    }

    $hasManagedReceipt = Invoke-WithConvexCheckoutLock -RepoRoot $normalizedRoot -ScriptBlock {
        return (Test-HasLiveManagedConvexReceipt -NormalizedRoot $normalizedRoot)
    }
    if ($hasManagedReceipt) { return $null }
    try {
        $endpoint = Resolve-ReadyConvexEndpoint -RepoRoot $normalizedRoot
    }
    catch {
        return $null
    }
    if (-not $endpoint -or -not (Test-LoopbackHttpUrl -Value $endpoint.ApiUrl)) { return $null }
    $uri = [System.Uri]$endpoint.ApiUrl
    $rawOwners = Get-ListeningPortOwners -Port $uri.Port
    if ($null -eq $rawOwners) { return $null }
    $owners = @($rawOwners)
    if ($owners.Count -eq 0) { return $null }

    $expectedStorage = Get-NormalizedRepoRoot -RepoRoot (Join-Path (Get-ExpectedConvexStateDir -RepoRoot $normalizedRoot) 'convex_local_storage')
    $localCfg = Read-ProjectLocalConvexConfig -RepoRoot $normalizedRoot
    $localCfgDepName = if ($localCfg -and $localCfg.PSObject.Properties['deploymentName'] -and $localCfg.deploymentName) {
        [string]$localCfg.deploymentName
    }
    else {
        ''
    }

    foreach ($ownerPid in $owners) {
        $cmdLine = Get-ProcessCommandLine -ProcessId ([int]$ownerPid)
        if (-not $cmdLine) { continue }
        $proc = Get-Process -Id ([int]$ownerPid) -ErrorAction SilentlyContinue
        $ownerTicks = Get-ProcessStartTicks -Process $proc
        $isConvexBackend = ($proc -and $proc.ProcessName -like '*convex-local-backend*') -or
            ($cmdLine -match 'convex-local-backend')
        if (-not $isConvexBackend) { continue }

        $actualStorage = Get-ProcessFlagValue -ProcessId ([int]$ownerPid) -CommandLine $cmdLine -Flag '--local-storage'
        $actualInstance = Get-ProcessFlagValue -ProcessId ([int]$ownerPid) -CommandLine $cmdLine -Flag '--instance-name'
        $storageMatchesCheckout = $actualStorage -and (Test-RepoRootEqual -Left (Get-NormalizedRepoRoot -RepoRoot $actualStorage) -Right $expectedStorage)
        $ancestorMatchesCheckout = Test-ProcessAncestorMatchesRepo -ProcessId ([int]$ownerPid) -RepoRoot $normalizedRoot
        if (-not ($storageMatchesCheckout -or $ancestorMatchesCheckout)) { continue }

        # Never let a stale manually started backend override a different local
        # deployment now selected by .env.local/.env or .convex/local/default.
        if ($effectiveDeployment) {
            if (-not $actualInstance) { continue }
            $expectedBare = $effectiveDeployment.Substring($effectiveDeployment.IndexOf(':') + 1)
            if (Test-ValidLinkedLocalDeployment -Value $effectiveDeployment) {
                if ($actualInstance -cne $expectedBare) { continue }
            }
            elseif (Test-ValidAnonymousDeployment -Value $effectiveDeployment) {
                $renamedLocalAnon = $storageMatchesCheckout -and
                    (Test-ValidBareDeploymentName -Value $actualInstance -RequiredPrefix 'anonymous-') -and
                    $localCfgDepName -and ($localCfgDepName -ceq $actualInstance)
                if (($actualInstance -cne $expectedBare) -and -not $renamedLocalAnon) { continue }
            }
            else {
                continue
            }
        }
        elseif ($localCfgDepName) {
            if (-not $actualInstance -or ($actualInstance -cne $localCfgDepName)) { continue }
        }

        if (Test-ConvexFunctionsReady -ApiUrl $endpoint.ApiUrl) {
            # Re-verify under the checkout lock after probing readiness: Start-ConvexServer
            # spawns its watcher and writes the receipt atomically under this lock, so any
            # managed backend started in the gap will have a live receipt here and we return
            # $null so the caller enters Enter-ManagedConvexSession and registers its lease.
            $stillUnmanaged = Invoke-WithConvexCheckoutLock -RepoRoot $normalizedRoot -ScriptBlock {
                if (Test-HasLiveManagedConvexReceipt -NormalizedRoot $normalizedRoot) {
                    return $false
                }
                return (Test-TrackedProcessAlive -ProcessId ([int]$ownerPid) -StartTimeTicks $ownerTicks)
            }
            if (-not $stillUnmanaged) { return $null }
            return [pscustomobject]@{
                ApiUrl    = $endpoint.ApiUrl
                SiteUrl   = $endpoint.SiteUrl
                ServerPid = [int]$ownerPid
            }
        }
    }

    return $null
}

function Get-ReusableLocalConvexEndpoint([string] $RepoRoot, [string] $Deployment) {
    $receipt = Read-ConvexReceipt -RepoRoot $RepoRoot
    $managed = Get-VerifiedReusableEndpointFromReceipt -RepoRoot $RepoRoot -Deployment $Deployment -Receipt $receipt
    if ($managed) { return $managed }
    $external = Find-ExternalCheckoutConvexEndpoint -RepoRoot $RepoRoot -Deployment $Deployment
    if ($external -and (Test-ConvexFunctionsReady -ApiUrl $external.ApiUrl)) { return $external }
    return $null
}

function Start-ConvexServer([string] $RepoRoot, [string] $Deployment, [int] $StarterPid = $PID) {
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    if (-not $Deployment) {
        $Deployment = Resolve-LocalConvexDeployment -RepoRoot $normalizedRoot
    }
    # Final defense-in-depth: reject symlinked `.convex` paths, refuse user-wide
    # legacy collisions, and ensure `.convex/local` is created with owner-only
    # permissions BEFORE Convex writes admin credentials into `config.json`.
    Assert-NoLegacyStateCollision -RepoRoot $normalizedRoot -Deployments @($Deployment)
    Ensure-PrivateProjectLocalConvexDir -RepoRoot $normalizedRoot | Out-Null

    # Never sweep or kill unrelated convex-local-backend processes across projects.
    # If our default port is already held by another process (not verified as this
    # checkout's backend), fail cleanly so the user decides how to handle it.
    if (-not (Test-PortBindable -Port $script:ConvexApiPort)) {
        $owner = Format-PortOwnerSummary -Port $script:ConvexApiPort
        throw ("Port $script:ConvexApiPort is already in use by $owner (not verified as a backend started for this checkout). " +
            'Stop that process, or connect directly with `./run.ps1 -ConvexUrl <url>` or `./run-electron.ps1 -ConvexUrl <url>`.')
    }

    $logPath = Get-ConvexLogPath -RepoRoot $normalizedRoot
    $errLogPath = Get-ConvexErrLogPath -RepoRoot $normalizedRoot
    $stdinPath = Get-ConvexStdinPath -RepoRoot $normalizedRoot

    foreach ($file in $logPath, $errLogPath) {
        if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file -Force }
    }

    # Give Convex an empty stdin instead of this console. With a console it sees a TTY
    # and can stop at an interactive question (such as "link this deployment to your
    # account?") when a Convex cloud session exists in ~/.convex/config.json. Without
    # a TTY it runs non-interactively against the isolated anonymous local env file.
    Set-Content -LiteralPath $stdinPath -Value $null -NoNewline
    $envFile = Write-LocalConvexEnvFile -RepoRoot $normalizedRoot -Deployment $Deployment

    Write-LauncherStep "Starting local Convex server ($Deployment; log: $errLogPath)..."
    $bun = (Get-Command bun).Source
    $argsList = Format-StartProcessArgument -Arguments @('run', 'convex:dev', '--', '--env-file', $envFile)

    # Scrub ALL inherited CONVEX_* environment variables (including CONVEX_AGENT_MODE,
    # CONVEX_DEPLOY_KEY, CONVEX_DEPLOYMENT, CONVEX_URL, CONVEX_SELF_HOSTED_*) from the
    # child process so an inherited mode or credential can never redirect a local launch
    # to Convex Cloud or to another checkout's legacy database, then restore them.
    $savedEnv = @{}
    foreach ($entry in [Environment]::GetEnvironmentVariables('Process').GetEnumerator()) {
        $name = [string]$entry.Key
        if ($name -match '^CONVEX_') {
            $savedEnv[$name] = [string]$entry.Value
            [Environment]::SetEnvironmentVariable($name, $null, 'Process')
        }
    }
    $proc = $null
    try {
        $proc = Start-Process -FilePath $bun -ArgumentList $argsList `
            -WorkingDirectory $normalizedRoot -NoNewWindow -PassThru `
            -RedirectStandardInput $stdinPath `
            -RedirectStandardOutput $logPath -RedirectStandardError $errLogPath
        $startTicks = Get-ProcessStartTicks -Process $proc
        $starterProc = Get-Process -Id $StarterPid -ErrorAction SilentlyContinue
        $starterTicks = Get-ProcessStartTicks -Process $starterProc
        # Write the initial receipt with ready=$false (no speculative ports) so
        # concurrent launchers wait for this watcher and -KeepConvex remains
        # discoverable without ever trusting an unverified port listener.
        Write-ConvexReceipt -RepoRoot $normalizedRoot -Deployment $Deployment -ServerPid $proc.Id `
            -StartTimeTicks $startTicks -ApiUrl '' -SiteUrl '' -Ready $false -StopWhenIdle $false `
            -StarterPid $StarterPid -StarterStartTimeTicks $starterTicks
        return [pscustomobject]@{
            Process               = $proc
            StartTimeTicks        = $startTicks
            StarterPid            = $StarterPid
            StarterStartTimeTicks = $starterTicks
            EnvFile               = $envFile
            Deployment            = $Deployment
            RepoRoot              = $normalizedRoot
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
    $leaseAcquired = $false
    $sessionReturned = $false
    $startedServer = $null

    try {
        while ($true) {
            $attempt = Invoke-WithConvexCheckoutLock -RepoRoot $normalizedRoot -ScriptBlock {
                Register-ConvexClientLease -RepoRoot $normalizedRoot -ClientPid $ClientPid | Out-Null
                try {
                    $receipt = Read-ConvexReceipt -RepoRoot $normalizedRoot
                    $verified = Get-VerifiedReusableEndpointFromReceipt -RepoRoot $normalizedRoot -Deployment $Deployment -Receipt $receipt
                    if ($verified) {
                        return [pscustomobject]@{
                            Action        = 'Reuse'
                            Endpoint      = $verified
                            StartedServer = $null
                        }
                    }

                    if ($receipt -and (Test-RepoRootEqual -Left ([string]$receipt.repoRoot) -Right $normalizedRoot)) {
                        $receiptPid = if ($receipt.PSObject.Properties['pid'] -and $receipt.pid) { [int]$receipt.pid } else { 0 }
                        $receiptTicks = Get-ReceiptStartTicks -Receipt $receipt
                        $receiptReady = $receipt.PSObject.Properties['ready'] -and [bool]$receipt.ready
                        $matchesDeployment = Test-DeploymentMatchesCheckout -RepoRoot $normalizedRoot -ReceiptDeployment ([string]$receipt.deployment) -RequestedDeployment $Deployment
                        if ((Test-TrackedProcessAlive -ProcessId $receiptPid -StartTimeTicks $receiptTicks) -and ($matchesDeployment -or -not $receiptReady)) {
                            # Another launcher in this checkout is currently starting this watcher.
                            return [pscustomobject]@{
                                Action        = 'Wait'
                                ServerPid     = $receiptPid
                                Endpoint      = $null
                                StartedServer = $null
                            }
                        }
                    }

                    # Reuse a healthy anonymous/local backend already started in this checkout
                    # (for example via `scripts/runServer.ps1` or `bun run convex:dev`),
                    # verifying function readiness outside the checkout lock before returning.
                    $external = Find-ExternalCheckoutConvexEndpoint -RepoRoot $normalizedRoot -Deployment $Deployment
                    if ($external) {
                        return [pscustomobject]@{
                            Action        = 'VerifyExternal'
                            ServerPid     = $external.ServerPid
                            Endpoint      = $external
                            StartedServer = $null
                        }
                    }

                    # No live watcher for this checkout; start one atomically while holding the lock.
                    $server = Start-ConvexServer -RepoRoot $normalizedRoot -Deployment $Deployment -StarterPid $ClientPid
                    return [pscustomobject]@{
                        Action        = 'Start'
                        Endpoint      = $null
                        StartedServer = $server
                    }
                }
                catch {
                    # Unregister immediately on any lookup or startup error so a failed
                    # first attempt never leaves a live client lease behind.
                    Unregister-ConvexClientLease -RepoRoot $normalizedRoot -ClientPid $ClientPid
                    throw
                }
            }

            $leaseAcquired = $true

            if ($attempt.Action -eq 'Reuse') {
                Write-LauncherStep "Using this checkout's running Convex server ($($attempt.Endpoint.ApiUrl))." 'Green'
                $sessionReturned = $true
                return [pscustomobject]@{
                    StartedServer   = $null
                    Endpoint        = $attempt.Endpoint
                    LeaseRegistered = $true
                }
            }

            if ($attempt.Action -eq 'VerifyExternal') {
                if (Test-ConvexFunctionsReady -ApiUrl $attempt.Endpoint.ApiUrl) {
                    Write-LauncherStep "Using this checkout's running Convex server ($($attempt.Endpoint.ApiUrl))." 'Green'
                    $sessionReturned = $true
                    return [pscustomobject]@{
                        StartedServer   = $null
                        Endpoint        = $attempt.Endpoint
                        LeaseRegistered = $true
                    }
                }
            }

            if ($attempt.Action -eq 'Start') {
                $startedServer = $attempt.StartedServer
                $sessionReturned = $true
                return [pscustomobject]@{
                    StartedServer   = $startedServer
                    Endpoint        = $null
                    LeaseRegistered = $true
                }
            }

            if (-not $waitedMessageShown) {
                Write-LauncherStep "Waiting for this checkout's starting Convex server (PID $($attempt.ServerPid))..." 'Yellow'
                $waitedMessageShown = $true
            }

            if ((Get-Date) -ge $deadline) {
                throw "Timed out after $TimeoutSeconds s waiting for this checkout's starting Convex server (PID $($attempt.ServerPid))."
            }

            Start-Sleep -Milliseconds 500
        }
    }
    finally {
        # Release the lease (and stop any stopWhenIdle backend if we were the last
        # client) on timeout, error, or interactive Ctrl+C before session handback.
        if ($leaseAcquired -and -not $sessionReturned) {
            Exit-ManagedConvexSession -RepoRoot $normalizedRoot -StartedServer $startedServer -LeaveConvexRunning $false -ClientPid $ClientPid
        }
    }
}

function Wait-ConvexReady($Server, [int] $TimeoutSeconds) {
    $process = if ($Server -is [System.Diagnostics.Process]) { $Server } else { $Server.Process }
    $repoRoot = if ($Server -isnot [System.Diagnostics.Process] -and $Server.RepoRoot) { $Server.RepoRoot } else { (Get-Location).Path }
    $envFile = if ($Server -isnot [System.Diagnostics.Process] -and $Server.PSObject.Properties['EnvFile']) { [string]$Server.EnvFile } else { Get-ConvexEnvFilePath -RepoRoot $repoRoot }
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
            $portOwned = Test-PortOwnedByProcessTree -Port $uri.Port -RootPid $process.Id
            if (-not $portOwned -and -not $IsWindows -and -not (Test-HasSocketOwnerInspectionTool)) {
                $expectedDep = if ($Server -isnot [System.Diagnostics.Process] -and $Server.PSObject.Properties['Deployment']) { [string]$Server.Deployment } else { '' }
                $portOwned = Test-PortOwnedByWatcherChildOnUnix -Port $uri.Port -RootPid $process.Id `
                    -RepoRoot $repoRoot -ApiUrl $endpoint.ApiUrl -ExpectedDeployment $expectedDep
            }
            if ($portOwned) {
                if ($Server -isnot [System.Diagnostics.Process] -and $Server.RepoRoot) {
                    $actualDeployment = Resolve-ActiveConvexDeployment -RepoRoot $repoRoot -EnvFile $envFile -FallbackDeployment $Server.Deployment
                    $Server.Deployment = $actualDeployment
                    Invoke-WithConvexCheckoutLock -RepoRoot $repoRoot -ScriptBlock {
                        $existing = Read-ConvexReceipt -RepoRoot $repoRoot
                        $sameServer = $existing -and (Test-ReceiptMatchesServer -Receipt $existing -ServerPid $process.Id -StartTimeTicks $startTicks)
                        $stopWhenIdle = $sameServer -and $existing.PSObject.Properties['stopWhenIdle'] -and [bool]$existing.stopWhenIdle
                        $keepRunning = $sameServer -and $existing.PSObject.Properties['keepRunning'] -and [bool]$existing.keepRunning
                        $starterPid = if ($sameServer) { Get-ReceiptStarterPid -Receipt $existing } elseif ($Server.PSObject.Properties['StarterPid']) { [int]$Server.StarterPid } else { 0 }
                        $starterTicks = if ($sameServer) { Get-ReceiptStarterStartTicks -Receipt $existing } elseif ($Server.PSObject.Properties['StarterStartTimeTicks']) { [long]$Server.StarterStartTimeTicks } else { [long]0 }
                        Write-ConvexReceipt -RepoRoot $repoRoot -Deployment $actualDeployment -ServerPid $process.Id `
                            -StartTimeTicks $startTicks -ApiUrl $endpoint.ApiUrl -SiteUrl $endpoint.SiteUrl `
                            -Ready $true -StopWhenIdle $stopWhenIdle -KeepRunning $keepRunning `
                            -StarterPid $starterPid -StarterStartTimeTicks $starterTicks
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

function Stop-OrphanedCheckoutConvexBackend([string] $RepoRoot) {
    # When a managed Bun watcher exits before its convex-local-backend child, stop
    # ONLY a surviving backend whose `--local-storage` strictly matches THIS
    # checkout's `.convex/local/default/convex_local_storage` directory.
    $normalizedRoot = Get-NormalizedRepoRoot -RepoRoot $RepoRoot
    try {
        Assert-NoSymlinkedProjectLocalConvexState -RepoRoot $normalizedRoot
    }
    catch {
        return
    }
    $expectedStorage = Get-NormalizedRepoRoot -RepoRoot (Join-Path (Get-ExpectedConvexStateDir -RepoRoot $normalizedRoot) 'convex_local_storage')

    if ($IsWindows) {
        $procs = @(Get-CimInstance -ClassName Win32_Process -Property ProcessId, Name, CommandLine -ErrorAction SilentlyContinue |
            Where-Object {
                ($_.Name -like '*convex-local-backend*') -or
                ($_.CommandLine -and $_.CommandLine -match 'convex-local-backend')
            })
        foreach ($proc in $procs) {
            if (-not $proc.CommandLine) { continue }
            $actualStorage = Get-ProcessFlagValue -ProcessId ([int]$proc.ProcessId) -CommandLine ([string]$proc.CommandLine) -Flag '--local-storage'
            if ($actualStorage -and (Test-RepoRootEqual -Left (Get-NormalizedRepoRoot -RepoRoot $actualStorage) -Right $expectedStorage)) {
                Write-LauncherStep "Stopping orphaned local Convex backend for this checkout (PID $($proc.ProcessId))..."
                Stop-ProcessTreeById -ProcessId ([int]$proc.ProcessId)
            }
        }
        return
    }

    foreach ($line in (& ps -eo pid=,args= 2>$null)) {
        $match = [regex]::Match([string]$line, '^\s*(\d+)\s+(.*)$')
        if (-not $match.Success) { continue }
        $candidatePid = [int]$match.Groups[1].Value
        $cmdLine = $match.Groups[2].Value
        if ($cmdLine -notmatch 'convex-local-backend') { continue }
        $actualStorage = Get-ProcessFlagValue -ProcessId $candidatePid -CommandLine $cmdLine -Flag '--local-storage'
        if ($actualStorage -and (Test-RepoRootEqual -Left (Get-NormalizedRepoRoot -RepoRoot $actualStorage) -Right $expectedStorage)) {
            Write-LauncherStep "Stopping orphaned local Convex backend for this checkout (PID $candidatePid)..."
            Stop-ProcessTreeById -ProcessId $candidatePid
        }
    }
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
            $sameReceipt = $receipt -and (Test-ReceiptMatchesServer -Receipt $receipt -ServerPid $serverPid -StartTimeTicks $startTicks)
            $alreadyKept = $sameReceipt -and $receipt.PSObject.Properties['keepRunning'] -and [bool]$receipt.keepRunning
            if (-not (Test-TrackedProcessAlive -ProcessId $serverPid -StartTimeTicks $startTicks)) {
                if ($remaining.Count -eq 0) {
                    Remove-ConvexReceiptIfOwned -RepoRoot $normalizedRoot -ServerPid $serverPid -StartTimeTicks $startTicks
                    if (-not $LeaveConvexRunning -and -not $alreadyKept) {
                        Stop-OrphanedCheckoutConvexBackend -RepoRoot $normalizedRoot
                    }
                    return
                }
                # Watcher exited while another launcher still holds a lease; preserve the
                # receipt with stopWhenIdle/keepRunning so the last borrower cleans up any
                # surviving convex-local-backend child when all launchers exit.
                $apiUrl = if ($sameReceipt -and $receipt.apiUrl) { [string]$receipt.apiUrl } else { '' }
                $siteUrl = if ($sameReceipt -and $receipt.siteUrl) { [string]$receipt.siteUrl } else { '' }
                $isReady = $sameReceipt -and $receipt.PSObject.Properties['ready'] -and [bool]$receipt.ready
                $actualDeployment = Resolve-ActiveConvexDeployment -RepoRoot $normalizedRoot -EnvFile (Get-ConvexEnvFilePath -RepoRoot $normalizedRoot) -FallbackDeployment $StartedServer.Deployment
                $starterPid = if ($sameReceipt) { Get-ReceiptStarterPid -Receipt $receipt } elseif ($StartedServer.PSObject.Properties['StarterPid']) { [int]$StartedServer.StarterPid } else { $ClientPid }
                $starterTicks = if ($sameReceipt) { Get-ReceiptStarterStartTicks -Receipt $receipt } elseif ($StartedServer.PSObject.Properties['StarterStartTimeTicks']) { [long]$StartedServer.StarterStartTimeTicks } else { [long]0 }
                $keepFlag = [bool]($LeaveConvexRunning -or $alreadyKept)
                Write-ConvexReceipt -RepoRoot $normalizedRoot -Deployment $actualDeployment -ServerPid $serverPid `
                    -StartTimeTicks $startTicks -ApiUrl $apiUrl -SiteUrl $siteUrl -Ready $isReady `
                    -StopWhenIdle (-not $keepFlag) -KeepRunning $keepFlag `
                    -StarterPid $starterPid -StarterStartTimeTicks $starterTicks
                return
            }
            $starterPid = if ($sameReceipt) { Get-ReceiptStarterPid -Receipt $receipt } elseif ($StartedServer.PSObject.Properties['StarterPid']) { [int]$StartedServer.StarterPid } else { $ClientPid }
            $starterTicks = if ($sameReceipt) { Get-ReceiptStarterStartTicks -Receipt $receipt } elseif ($StartedServer.PSObject.Properties['StarterStartTimeTicks']) { [long]$StartedServer.StarterStartTimeTicks } else { [long]0 }
            if ($LeaveConvexRunning -or $alreadyKept) {
                $apiUrl = if ($sameReceipt -and $receipt.apiUrl) { [string]$receipt.apiUrl } else { '' }
                $siteUrl = if ($sameReceipt -and $receipt.siteUrl) { [string]$receipt.siteUrl } else { '' }
                $isReady = $sameReceipt -and $receipt.PSObject.Properties['ready'] -and [bool]$receipt.ready
                $actualDeployment = Resolve-ActiveConvexDeployment -RepoRoot $normalizedRoot -EnvFile (Get-ConvexEnvFilePath -RepoRoot $normalizedRoot) -FallbackDeployment $StartedServer.Deployment
                Write-ConvexReceipt -RepoRoot $normalizedRoot -Deployment $actualDeployment -ServerPid $serverPid `
                    -StartTimeTicks $startTicks -ApiUrl $apiUrl -SiteUrl $siteUrl -Ready $isReady -StopWhenIdle $false -KeepRunning $true `
                    -StarterPid $starterPid -StarterStartTimeTicks $starterTicks
                Write-LauncherStep "Convex left running (PID $serverPid)." 'Yellow'
                return
            }
            if ($remaining.Count -gt 0) {
                # Another Buddy launcher in this checkout is still using this backend;
                # hand off shutdown responsibility atomically under the checkout lock.
                $apiUrl = if ($sameReceipt -and $receipt.apiUrl) { [string]$receipt.apiUrl } else { '' }
                $siteUrl = if ($sameReceipt -and $receipt.siteUrl) { [string]$receipt.siteUrl } else { '' }
                $isReady = $sameReceipt -and $receipt.PSObject.Properties['ready'] -and [bool]$receipt.ready
                $actualDeployment = Resolve-ActiveConvexDeployment -RepoRoot $normalizedRoot -EnvFile (Get-ConvexEnvFilePath -RepoRoot $normalizedRoot) -FallbackDeployment $StartedServer.Deployment
                Write-ConvexReceipt -RepoRoot $normalizedRoot -Deployment $actualDeployment -ServerPid $serverPid `
                    -StartTimeTicks $startTicks -ApiUrl $apiUrl -SiteUrl $siteUrl -Ready $isReady -StopWhenIdle $true -KeepRunning $false `
                    -StarterPid $starterPid -StarterStartTimeTicks $starterTicks
                Write-LauncherStep "Keeping local Convex running while another Buddy launcher is active (PID $($remaining -join ', '))." 'Yellow'
                return
            }
            Stop-ConvexServer -Server $StartedServer
            return
        }

        # This launcher borrowed an existing backend. If this client passed
        # -KeepConvex, persist keepRunning=true (regardless of exit order) so neither
        # the starter nor any later exiting borrower stops the shared backend.
        if ($receipt -and $receipt.pid) {
            $receiptPid = [int]$receipt.pid
            $receiptTicks = Get-ReceiptStartTicks -Receipt $receipt
            $starterPid = Get-ReceiptStarterPid -Receipt $receipt
            $starterTicks = Get-ReceiptStarterStartTicks -Receipt $receipt
            if ($LeaveConvexRunning) {
                if (Test-TrackedProcessAlive -ProcessId $receiptPid -StartTimeTicks $receiptTicks) {
                    $apiUrl = if ($receipt.apiUrl) { [string]$receipt.apiUrl } else { '' }
                    $siteUrl = if ($receipt.siteUrl) { [string]$receipt.siteUrl } else { '' }
                    $isReady = $receipt.PSObject.Properties['ready'] -and [bool]$receipt.ready
                    Write-ConvexReceipt -RepoRoot $normalizedRoot -Deployment ([string]$receipt.deployment) -ServerPid $receiptPid `
                        -StartTimeTicks $receiptTicks -ApiUrl $apiUrl -SiteUrl $siteUrl -Ready $isReady -StopWhenIdle $false -KeepRunning $true `
                        -StarterPid $starterPid -StarterStartTimeTicks $starterTicks
                    Write-LauncherStep "Convex left running (PID $receiptPid)." 'Yellow'
                }
                return
            }
            $keepRunning = $receipt.PSObject.Properties['keepRunning'] -and [bool]$receipt.keepRunning
            $starterOrphaned = ($starterPid -gt 0) -and (-not (Test-TrackedProcessAlive -ProcessId $starterPid -StartTimeTicks $starterTicks))
            if ($remaining.Count -eq 0 -and -not $keepRunning -and ($receipt.stopWhenIdle -or $starterOrphaned)) {
                Remove-ConvexReceiptIfOwned -RepoRoot $normalizedRoot -ServerPid $receiptPid -StartTimeTicks $receiptTicks
                if (Test-TrackedProcessAlive -ProcessId $receiptPid -StartTimeTicks $receiptTicks) {
                    Write-LauncherStep "Stopping shared local Convex server (PID $receiptPid) now that all Buddy launchers have exited..."
                    Stop-ProcessTreeById -ProcessId $receiptPid
                }
                else {
                    Stop-OrphanedCheckoutConvexBackend -RepoRoot $normalizedRoot
                }
            }
        }
    }
}

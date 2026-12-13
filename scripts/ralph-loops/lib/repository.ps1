# lib/repository.ps1 — Shared GitHub origin and worktree checks for ralph-loops scripts.
# Version: 1.1.0
# Dot-source from any ralph script:  . "$PSScriptRoot/lib/repository.ps1"
#
# Exports:
#   Test-RalphBoundMode                            → $true when running in Buddy's bound GitHub mode
#   Get-RalphEmptyHooksPath                        → absolute empty hooks path (never relative 'NUL' on Unix)
#   Get-RalphBoundRepo                             → @{ Slug; Id; Bound = $true } verified by immutable ID with deadline, else @{ Error }
#   ConvertFrom-RalphRemoteUrl -Url <url>          → @{ Host; Slug; Ssh } for an HTTP(S), SSH or scp-like URL, else $null
#   Test-RalphGitHubHost       -HostName <host>    → $true for github.com and its subdomains
#   Resolve-RalphSshHost       -HostName <alias>   → the HostName `ssh -G` reports, or $null
#   Get-RalphOriginRemote      [-ResolveSshHost]   → @{ Slug } when origin names a GitHub repository (or bound ID), else @{ Error }
#   Confirm-RalphGitHubRepo    -Slug <owner/repo>  → the repository's name as gh resolves it, or $null
#   Sync-RalphBoundOrigin      -Slug <owner/repo>  → keeps Buddy's isolated origin synced to canonical slug after renames
#   Test-RalphReusedWorktree   -Path -Branch       → $null when the worktree is ready, else why it is not
#   Invoke-RalphRebaseOnto     -Base <branch>      → $null when the branch was rebased onto origin's Base, else why not

function Test-RalphBoundMode {
    return $env:RALPH_BOUND_MODE -eq '1'
}

function Test-RalphRepoSlug {
    param([string]$Slug)
    $value = "$Slug".Trim()
    if ($value -cnotmatch '^([A-Za-z0-9_.-]{1,100})/([A-Za-z0-9_.-]{1,100})$') { return $false }
    if ($Matches[1] -in @('.', '..') -or $Matches[2] -in @('.', '..')) { return $false }
    return $true
}

function Get-RalphEmptyHooksPath {
    if ($env:RALPH_GIT_HOOKS_PATH) { return $env:RALPH_GIT_HOOKS_PATH }
    if ($IsWindows) { return 'NUL' }
    return '/dev/null'
}

# Resolves the bound repository strictly by its immutable numeric GitHub ID within a
# bounded deadline and process-tree kill on timeout. Never reads git remote config,
# never calls ssh -G, and never echoes URLs or credentials.
function Get-RalphBoundRepo {
    $expectedId = "$env:RALPH_GITHUB_REPOSITORY_ID".Trim()
    if ($expectedId -notmatch '^[1-9][0-9]*$') {
        return @{ Error = "This bound loop is missing its GitHub repository identity." }
    }
    $gh = Get-Command gh -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $gh) {
        return @{ Error = "GitHub could not verify the bound repository for this loop." }
    }
    $timeoutMs = 15000
    $parsedTimeout = 0
    if ($env:RALPH_LOOKUP_TIMEOUT_MS -and [int]::TryParse($env:RALPH_LOOKUP_TIMEOUT_MS, [ref]$parsedTimeout)) {
        if ($parsedTimeout -ge 100 -and $parsedTimeout -le 60000) {
            $timeoutMs = $parsedTimeout
        }
    }
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $apiArgs = @('api', '--hostname', 'github.com', "repositories/$expectedId")
    if ($IsWindows -and ($gh.Source -match '\.(cmd|bat)$')) {
        $psi.FileName = 'cmd.exe'
        $psi.Arguments = "/d /s /c `"`"$($gh.Source)`" api --hostname github.com repositories/$expectedId`""
    }
    else {
        $psi.FileName = $gh.Source
        foreach ($arg in $apiArgs) { $psi.ArgumentList.Add($arg) }
    }
    $proc = $null
    try {
        $proc = [System.Diagnostics.Process]::Start($psi)
        if (-not $proc) {
            return @{ Error = "GitHub could not verify the bound repository for this loop." }
        }
        $outTask = $proc.StandardOutput.ReadToEndAsync()
        $errTask = $proc.StandardError.ReadToEndAsync()
        if (-not $proc.WaitForExit($timeoutMs)) {
            try { $proc.Kill($true) } catch {}
            try { $proc.WaitForExit(1000) | Out-Null } catch {}
            return @{ Error = "GitHub repository verification timed out." }
        }
        $null = $outTask.Wait(1000)
        $null = $errTask.Wait(1000)
        $exitCode = $proc.ExitCode
        $raw = if ($outTask.IsCompletedSuccessfully) { $outTask.Result } else { "" }
    }
    catch {
        return @{ Error = "GitHub could not verify the bound repository for this loop." }
    }
    finally {
        if ($proc) { $proc.Dispose() }
    }
    if ($exitCode -ne 0 -or -not "$raw".Trim()) {
        return @{ Error = "GitHub could not verify the bound repository for this loop." }
    }
    try {
        $parsed = $raw | ConvertFrom-Json -ErrorAction Stop
    }
    catch {
        return @{ Error = "GitHub returned an unexpected repository identity for this loop." }
    }
    $resolvedId = if ($null -ne $parsed -and $null -ne $parsed.id) { "$($parsed.id)".Trim() } else { "" }
    $resolvedSlug = if ($null -ne $parsed -and $null -ne $parsed.full_name) { "$($parsed.full_name)".Trim() } else { "" }
    if ($resolvedId -ne $expectedId -or -not (Test-RalphRepoSlug -Slug $resolvedSlug)) {
        return @{ Error = "GitHub returned an unexpected repository identity for this loop." }
    }
    return @{ Slug = $resolvedSlug; Id = $expectedId; Bound = $true }
}

# Keeps the Buddy-owned isolated clone's origin aligned with the canonical slug resolved
# from the immutable repository ID (e.g. if the repository was renamed during the loop).
function Sync-RalphBoundOrigin {
    param(
        [Parameter(Mandatory)][string]$Slug,
        [string]$RepoPath = ""
    )
    if (-not (Test-RalphBoundMode)) { return $true }
    if (-not (Test-RalphRepoSlug -Slug $Slug)) { return $false }
    $env:RALPH_GITHUB_REPOSITORY = $Slug
    $canonicalUrl = "https://github.com/$Slug.git"
    if ($RepoPath) {
        git -C $RepoPath remote set-url origin $canonicalUrl 2>$null | Out-Null
    }
    else {
        git remote set-url origin $canonicalUrl 2>$null | Out-Null
    }
    return $LASTEXITCODE -eq 0
}

# Reads a remote URL the way Buddy Native's crew::project::parse_remote does. A local path
# or file:// URL is no remote of any host, so it never yields a slug.
function ConvertFrom-RalphRemoteUrl {
    param([string]$Url)
    $Url = "$Url".Trim()
    $ssh = $false
    if ($Url -match '^(https?|ssh)://([^/]*)/(.*)$') {
        $scheme = $Matches[1].ToLowerInvariant()
        $hostName = ($Matches[2] -split '@')[-1]
        $path = $Matches[3]
        if ($scheme -eq 'ssh') {
            $hostName = ($hostName -split ':')[0]
            $ssh = $true
        }
    }
    elseif ($Url -match '^([^/:]+):(.+)$' -and -not $Matches[2].StartsWith('/')) {
        # scp-like: [user@]host:owner/repo
        $hostName = ($Matches[1] -split '@')[-1]
        $path = $Matches[2]
        $ssh = $true
    }
    else {
        return $null
    }
    $path = $path.TrimEnd('/')
    if ($path.EndsWith('.git')) { $path = $path.Substring(0, $path.Length - 4) }
    if (-not $hostName -or -not (Test-RalphRepoSlug -Slug $path)) { return $null }
    return [pscustomobject]@{ Host = $hostName.ToLowerInvariant(); Slug = $path; Ssh = $ssh }
}

function Test-RalphGitHubHost {
    param([string]$HostName)
    $name = "$HostName".Trim().ToLowerInvariant()
    return $name -eq 'github.com' -or $name.EndsWith('.github.com')
}

# The real host behind an SSH alias such as `github-work`, as gh resolves it.
function Resolve-RalphSshHost {
    param([string]$HostName)
    if (-not $HostName -or $HostName.StartsWith('-')) { return $null }
    $ssh = Get-Command ssh -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $ssh) { return $null }
    $config = & $ssh.Source -G $HostName 2>$null
    if ($LASTEXITCODE -ne 0) { return $null }
    foreach ($line in $config) {
        if ($line -match '^hostname\s+(\S+)') { return $Matches[1] }
    }
    return $null
}

# The GitHub repository origin names, read from its URL alone. Anything else (no origin, a
# local path, another host) is refused, so a loop never acts on a same-named GitHub
# repository. The URL is not echoed: it can hold a token.
# In bound mode, resolves strictly from the immutable numeric repository ID instead.
function Get-RalphOriginRemote {
    param([scriptblock]$ResolveSshHost = { param($HostName) Resolve-RalphSshHost -HostName $HostName })
    if (Test-RalphBoundMode) {
        return Get-RalphBoundRepo
    }
    $url = git --no-pager remote get-url origin 2>$null
    if ($LASTEXITCODE -ne 0 -or -not "$url".Trim()) {
        return @{ Error = "This repository has no origin remote. Ralph works on the GitHub repository origin names." }
    }
    $remote = ConvertFrom-RalphRemoteUrl -Url "$url"
    $github = $remote -and ((Test-RalphGitHubHost -HostName $remote.Host) -or
        ($remote.Ssh -and (Test-RalphGitHubHost -HostName (& $ResolveSshHost $remote.Host))))
    if (-not $github) {
        return @{ Error = "origin is not a GitHub repository (git remote get-url origin). Ralph only works on GitHub repositories." }
    }
    return @{ Slug = $remote.Slug }
}

# Asks gh for the repository on github.com; it also confirms the active (or matched)
# account can read it. Returns the name gh reports (it follows renames), or $null.
# In bound mode, always verifies by immutable repository ID rather than by slug.
function Confirm-RalphGitHubRepo {
    param([Parameter(Mandatory)][string]$Slug)
    if (Test-RalphBoundMode) {
        $bound = Get-RalphBoundRepo
        if ($bound.Error) { return $null }
        return $bound.Slug
    }
    $name = gh repo view "github.com/$Slug" --json nameWithOwner -q '.nameWithOwner' 2>$null
    if ($LASTEXITCODE -ne 0 -or -not "$name".Trim()) { return $null }
    return "$name".Trim()
}

# A worktree left by an earlier run is used only when it is clean, tracks origin's Branch
# and fast-forwards to it, so the agent never works on a stale or diverged head.
function Test-RalphReusedWorktree {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Branch
    )
    $status = git -C $Path status --porcelain 2>$null
    if ($LASTEXITCODE -ne 0) {
        return "git status failed there."
    }
    if ($status) {
        return "it has uncommitted changes. Commit, stash or discard them first."
    }
    $upstream = git -C $Path rev-parse --abbrev-ref --symbolic-full-name '@{upstream}' 2>$null
    if ($LASTEXITCODE -ne 0 -or -not "$upstream".Trim()) {
        return "branch '$Branch' has no upstream. Set it with: git -C '$Path' branch --set-upstream-to origin/$Branch"
    }
    if ("$upstream".Trim() -ne "origin/$Branch") {
        if (Test-RalphBoundMode) {
            return "branch '$Branch' tracks an unexpected upstream."
        }
        return "branch '$Branch' tracks $("$upstream".Trim()), not origin/$Branch."
    }
    $pull = git -C $Path pull --ff-only 2>&1
    if ($LASTEXITCODE -ne 0) {
        if (Test-RalphBoundMode) {
            return "it could not fast-forward to origin/$Branch."
        }
        return "it could not fast-forward to origin/$Branch (git pull --ff-only): $(($pull | Out-String).Trim())"
    }
    return $null
}

# Fetches Base from origin into origin/Base (whatever the clone's fetch refspec) and
# rebases the checked-out branch onto it without hooks. A failed rebase is aborted.
function Invoke-RalphRebaseOnto {
    param([Parameter(Mandatory)][string]$Base)
    $fetch = git fetch origin "+refs/heads/${Base}:refs/remotes/origin/${Base}" 2>&1
    if ($LASTEXITCODE -ne 0) {
        if (Test-RalphBoundMode) {
            return "Could not fetch base branch '$Base' from the bound repository."
        }
        return "git fetch origin $Base failed: $(($fetch | Out-String).Trim())"
    }
    $hooksPath = Get-RalphEmptyHooksPath
    $rebase = git -c "core.hooksPath=$hooksPath" rebase "origin/$Base" 2>&1
    if ($LASTEXITCODE -ne 0) {
        git rebase --abort 2>&1 | Out-Null
        if (Test-RalphBoundMode) {
            return "Could not rebase onto origin/$Base."
        }
        return "git rebase origin/$Base failed: $(($rebase | Out-String).Trim())"
    }
    return $null
}

# Records that a bound run holds local commits that failed to publish so Buddy's run
# retention keeps the isolated repository available for manual recovery.
function Set-RalphUnpublishedMarker {
    if (-not (Test-RalphBoundMode)) { return }
    $marker = $env:RALPH_UNPUBLISHED_MARKER
    if (-not $marker) { return }
    try {
        [System.IO.File]::WriteAllText($marker, "1`n")
    }
    catch {
    }
}

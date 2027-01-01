# ralph-improve-react-doctor-score.ps1 — React Doctor score improver.
# Version: 1.3.1
param(
    [switch]$Autopilot,
    [switch]$NoAudio,
    [switch]$SkipReview,
    [switch]$MergeWhenClean,
    [string]$Model,
    [string]$Provider,
    [string]$ReviewProduct,
    [string]$ReviewMode,
    [string[]]$Agents,
    [string]$WorkUntil,
    [int]$Max,
    [string]$Branch,
    [string]$Prompt,
    [switch]$Once,
    [switch]$Help
)
$ErrorActionPreference = 'Stop'

if ($Help) {
    Write-Host ""
    Write-Host "ralph-improve-react-doctor-score.ps1 - React Doctor Score Improver" -ForegroundColor Cyan
    Write-Host "Runs ralph to improve react-doctor results on a dedicated feature branch."
    Write-Host ""
    Write-Host "PARAMETERS" -ForegroundColor Yellow
    Write-Host "  -Model <name>          Model to use (validated by ralph.ps1)"
    Write-Host "  -Provider <name>       CLI provider to pass through (validated downstream against config)"
    Write-Host "  -ReviewProduct <name>  Automated PR review product for ralph-pr handoff"
    Write-Host "  -ReviewMode <name>     Review request mode when the product supports multiple modes"
    Write-Host "  -Agents <specs>        Agent specs: role or role@model (validated by ralph.ps1)"
    Write-Host "                         Dev agents control the work loop; review agents run PR reviews"
    Write-Host "  -WorkUntil <HH:mm>     Stop after this local time"
    Write-Host "  -Autopilot             Enable autopilot mode (auto-merge PRs)"
    Write-Host "  -NoAudio               Suppress audio feedback"
    Write-Host "  -SkipReview            Skip automated PR review requests"
    Write-Host "  -Once                  Run only one work iteration"
    Write-Host "  -Help                  Show this help message"
    Write-Host ""
    Write-Host "EXAMPLES" -ForegroundColor Yellow
    Write-Host "  ralph-improve-react-doctor-score -Autopilot"
    Write-Host "  ralph-improve-react-doctor-score -Model sonnet -WorkUntil 08:00"
    Write-Host "  ralph-improve-react-doctor-score -Agents pr-review-quality"
    Write-Host "  ralph-improve-react-doctor-score -Agents pr-review-quality@opus47,pr-review-security"
    Write-Host ""
    exit 0
}

# Resolve ralph.ps1 — prefer Buddy's launcher env var, then ralph command
$_ralph = if ($env:RALPH_SCRIPT_PATH -and (Test-Path $env:RALPH_SCRIPT_PATH)) {
    $env:RALPH_SCRIPT_PATH
} else {
    $_ralphCmd = Get-Command ralph -ErrorAction SilentlyContinue
    if ($_ralphCmd.CommandType -eq 'Function' -and $_ralphCmd.ScriptBlock -match "'((?:[^']|'')+\.ps1)'") {
        $matches[1] -replace "''", "'"
    } elseif ($_ralphCmd.Source) { $_ralphCmd.Source } else { $null }
}
if (-not $_ralph -or -not (Test-Path $_ralph)) { throw "Cannot resolve ralph.ps1 from 'ralph' command" }

$passThru = @{}
if ($Autopilot) { $passThru['Autopilot'] = $true }
if ($NoAudio) { $passThru['NoAudio'] = $true }
if ($SkipReview) { $passThru['SkipReview'] = $true }
if ($MergeWhenClean) { $passThru['MergeWhenClean'] = $true }
if ($Model) { $passThru['Model'] = $Model }
if ($Provider) { $passThru['Provider'] = $Provider }
if ($ReviewProduct) { $passThru['ReviewProduct'] = $ReviewProduct }
if ($ReviewMode) { $passThru['ReviewMode'] = $ReviewMode }
if ($Agents) { $passThru['Agents'] = $Agents }
if ($WorkUntil) { $passThru['WorkUntil'] = $WorkUntil }
if ($Once) { $passThru['Once'] = $true }
$effectivePrompt = if ($Prompt) { $Prompt } else { "Improve the react-doctor results to return 100" }
$effectiveBranch = if ($Branch) { $Branch } else { "feature/improve-react-doctor" }
$effectiveMax = if ($Max -gt 0) { $Max } else { 10 }
& $_ralph -Prompt $effectivePrompt -Branch $effectiveBranch -CleanupWorktree -Max $effectiveMax @passThru
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

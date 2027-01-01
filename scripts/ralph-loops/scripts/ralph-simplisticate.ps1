# ralph-simplisticate.ps1 — Complexity and CRAP score reducer.
# Version: 1.2.0
param(
    [switch]$Autopilot,
    [switch]$NoAudio,
    [switch]$SkipReview,
    [switch]$MergeWhenClean,
    [string]$Model,
    [string]$Provider,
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
    Write-Host "ralph-simplisticate.ps1 - Complexity Reducer" -ForegroundColor Cyan
    Write-Host "Runs ralph to reduce CRAP scores, complexity, and code smells on a dedicated feature branch."
    Write-Host ""
    Write-Host "PARAMETERS" -ForegroundColor Yellow
    Write-Host "  -Model <name>          Model to use (validated by ralph.ps1)"
    Write-Host "  -Provider <name>       CLI provider: copilot, opencode (validated by ralph.ps1)"
    Write-Host "  -Agents <specs>        Agent specs: role or role@model (validated by ralph.ps1)"
    Write-Host "                         Dev agents control the work loop; review agents run PR reviews"
    Write-Host "  -WorkUntil <HH:mm>     Stop after this local time"
    Write-Host "  -Max <int>             Override max iterations (default: 10)"
    Write-Host "  -Branch <name>         Override branch name (default: feature/simplisticate)"
    Write-Host "  -Prompt <text>         Override the default prompt"
    Write-Host "  -Autopilot             Enable autopilot mode (auto-merge PRs)"
    Write-Host "  -NoAudio               Suppress audio feedback"
    Write-Host "  -SkipReview            Skip Copilot PR review requests"
    Write-Host "  -MergeWhenClean        Merge the PR when checks and reviews are clean"
    Write-Host "  -Once                  Run only one work iteration"
    Write-Host "  -Help                  Show this help message"
    Write-Host ""
    Write-Host "EXAMPLES" -ForegroundColor Yellow
    Write-Host "  ralph-simplisticate -Autopilot"
    Write-Host "  ralph-simplisticate -Model sonnet -WorkUntil 08:00"
    Write-Host "  ralph-simplisticate -Agents auditor-crap-score"
    Write-Host "  ralph-simplisticate -Agents pr-review-quality@opus47,auditor-crap-score"
    Write-Host ""
    exit 0
}

# Resolve ralph.ps1 — relative path first (works in -NoProfile), fallback to alias
$_ralph = Join-Path $PSScriptRoot '..' 'ralph.ps1'
if (-not (Test-Path $_ralph)) {
    $_ralphCmd = Get-Command ralph -ErrorAction SilentlyContinue
    $_ralph = if ($_ralphCmd.CommandType -eq 'Function' -and $_ralphCmd.ScriptBlock -match "'([^']+\.ps1)'") {
        $matches[1]
    } elseif ($_ralphCmd.Source) { $_ralphCmd.Source } else { $null }
}
if (-not $_ralph -or -not (Test-Path $_ralph)) { throw "Cannot resolve ralph.ps1 from '$PSScriptRoot' or 'ralph' command" }
$_ralph = (Resolve-Path $_ralph).Path

$passThru = @{}
if ($Autopilot) { $passThru['Autopilot'] = $true }
if ($NoAudio) { $passThru['NoAudio'] = $true }
if ($SkipReview) { $passThru['SkipReview'] = $true }
if ($MergeWhenClean) { $passThru['MergeWhenClean'] = $true }
if ($Model) { $passThru['Model'] = $Model }
if ($Provider) { $passThru['Provider'] = $Provider }
if ($Agents) { $passThru['Agents'] = $Agents }
if ($WorkUntil) { $passThru['WorkUntil'] = $WorkUntil }
if ($Once) { $passThru['Once'] = $true }
$simplisticatePrompt = @'
Your goal is to reduce CRAP scores across the codebase. CRAP (Change Risk Anti-Patterns) combines cyclomatic complexity with test coverage:

  CRAP(m) = complexity(m)^2 × (1 - coverage(m)/100)^3 + complexity(m)

TARGET: CRAP < 6 for every function/method. Functions at or above 6 are high-risk — prioritize the worst scores first. Achieving CRAP < 6 requires keeping functions small AND well-tested.

As a secondary guide, prefer cyclomatic complexity ≤ 5 per function. But CRAP is the primary metric — a complexity-5 function at 95% coverage (CRAP ≈ 5) is acceptable, while a complexity-3 function at 0% coverage (CRAP = 12) is not.

WORKFLOW:
1. Detect the project stack. Look for package.json/tsconfig.json (Node/TypeScript), *.csproj/*.sln (.NET/C#), pyproject.toml/setup.py (Python), go.mod (Go), Cargo.toml (Rust), or other build manifests.
2. Run the stack-appropriate coverage tool:
   - Node/TypeScript: Run the project's test:coverage script (e.g. 'npm run test:coverage' or 'bun run test:coverage').
   - .NET/C#: Run 'dotnet test --collect:"XPlat Code Coverage"' with coverlet or equivalent.
   - Python: Run 'pytest --cov' or the project's configured coverage command.
   - Other: Use the project's documented test + coverage workflow.
3. Run the stack-appropriate complexity analysis:
   - Node/TypeScript: 'npx eslint . --rule "complexity: [warn, 5]"' or the project's linter.
   - .NET/C#: Use built-in analyzers (CA1502 cyclomatic complexity) or 'dotnet format analyzers'.
   - Python: 'radon cc -s -n C .' or 'flake8 --max-complexity 5'.
   - Other: Use the project's configured complexity linter.
4. For each function, estimate its CRAP score from complexity + coverage. Sort by CRAP descending and work from the top.
5. Two levers reduce CRAP — use both:
   a. REDUCE COMPLEXITY: extract helpers, simplify conditionals, reduce nesting.
   b. INCREASE COVERAGE: add or update tests for every function you touch.
6. After changes, re-run both commands to verify CRAP scores dropped below 6.

CRITICAL: Never split a function without adding tests for the new pieces. Every iteration must move CRAP scores downward. After addressing high-CRAP functions, also fix any other code smells, code repetition, or unnecessary complexity you find.
'@
$effectivePrompt = if ($Prompt) { $Prompt } else { $simplisticatePrompt }
$effectiveBranch = if ($Branch) { $Branch } else { 'feature/simplisticate' }
$effectiveMax = if ($Max -gt 0) { $Max } else { 10 }
& $_ralph -Prompt $effectivePrompt -Branch $effectiveBranch -CleanupWorktree -Max $effectiveMax @passThru
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

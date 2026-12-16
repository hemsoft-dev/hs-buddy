# Start hs-buddy desktop app (defaults to native GPUI on Windows; pass -Electron for legacy Electron rollback)
[CmdletBinding()]
param(
    [switch]$Electron
)

. "$PSScriptRoot/lib/PortUtils.ps1"

# Check port 3210 (Convex API) -- this is the port the app actually connects to.
# Port 6790 (dashboard) can stay alive from an orphaned backend, giving a false positive.
$InformationPreference = 'Continue'
$esc = [char]27
$Green = "${esc}[32m"
$Red = "${esc}[31m"
$Yellow = "${esc}[33m"
$Reset = "${esc}[0m"

$apiPort = 3210
$dashPort = 6790

$apiUp = Test-PortOpen -Port $apiPort
$dashUp = Test-PortOpen -Port $dashPort

if (-not $apiUp) {
    Write-Information ""
    Write-Information "${Red}ERROR: Convex dev server is not running on port $apiPort${Reset}"
    if ($dashUp) {
        Write-Information "${Yellow}(Dashboard on $dashPort is up but the dev watcher is not -- orphaned backend?)${Reset}"
    }
    Write-Information ""
    Write-Information "Start the server first with: ${Yellow}./scripts/runServer.ps1${Reset}"
    Write-Information ""
    exit 1
}

Write-Information "${Green}Convex dev server detected on port $apiPort${Reset}"
$isWindowsHost = $IsWindows -or ($env:OS -eq 'Windows_NT')
if ($Electron -or -not $isWindowsHost) {
    if ($Electron) {
        Write-Information "${Yellow}Launching legacy Electron desktop app (-Electron rollback mode)${Reset}"
    } else {
        Write-Information "${Green}Launching Electron desktop app (non-Windows default)${Reset}"
    }
    bun dev
} else {
    Write-Information "${Green}Launching native GPUI Buddy desktop app (pass -Electron for legacy Electron)${Reset}"
    bun run native:dev
}

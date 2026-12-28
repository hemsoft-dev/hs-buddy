#requires -Version 7
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $NativePackageDirectory,
    [Parameter(Mandatory)] [string] $ElectronInstaller,
    [Parameter(Mandatory)] [string] $Output
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'cleanup.ps1')
. (Join-Path $PSScriptRoot 'windows-assertions.ps1')

if ($env:GITHUB_ACTIONS -ne 'true' -or -not $env:RUNNER_TEMP) {
    throw 'Windows upgrade and rollback qualification requires an ephemeral GitHub Actions runner'
}

$metadata = Get-Content (Join-Path $NativePackageDirectory 'build.json') -Raw | ConvertFrom-Json
if ($metadata.sourceDirty -or $metadata.profile -ne 'release' -or $metadata.target -ne 'x86_64-pc-windows-msvc') {
    throw 'Expected a committed Windows MSVC release package'
}
$nativeInstaller = Join-Path $NativePackageDirectory $metadata.package.file
if (-not (Test-Path -LiteralPath $nativeInstaller)) {
    throw "Missing native installer at $nativeInstaller"
}
if (-not (Test-Path -LiteralPath $ElectronInstaller)) {
    throw "Missing Electron rollback installer at $ElectronInstaller"
}

$guid = '8d4d6fe5-2f57-5f1d-9122-867c38dc84ea'
$registration = "HKCU:/Software/Microsoft/Windows/CurrentVersion/Uninstall/$guid"
$installKey = "HKCU:/Software/$guid"
$startMenuPrograms = Join-Path ([Environment]::GetFolderPath('StartMenu')) 'Programs'
$expectedShortcut = Join-Path $startMenuPrograms 'Buddy.lnk'
$appDataBuddy = Join-Path $env:APPDATA 'Buddy'
$configPath = Join-Path $appDataBuddy 'config.json'
$windowStatePath = Join-Path $appDataBuddy 'window-state.json'
$zoomLevelPath = Join-Path $appDataBuddy 'zoom-level.json'

if ((Test-Path $registration) -or (Test-Path $installKey)) {
    throw 'Preserve existing Buddy installation before upgrade/rollback qualification'
}

$backupAppData = $null
$installDir = Join-Path $env:RUNNER_TEMP ('buddy-cutover-' + [Guid]::NewGuid().ToString('N'))
$seededSha256 = $null
$seededWindowStateSha256 = $null
$seededZoomSha256 = $null

function Assert-ProfilePreserved([string] $Stage) {
    foreach ($entry in @(
        @{ Path = $configPath; Expected = $seededSha256; Name = 'config.json' },
        @{ Path = $windowStatePath; Expected = $seededWindowStateSha256; Name = 'window-state.json' },
        @{ Path = $zoomLevelPath; Expected = $seededZoomSha256; Name = 'zoom-level.json' }
    )) {
        if (-not (Test-Path -LiteralPath $entry.Path)) {
            throw "User $($entry.Name) was deleted during $Stage"
        }
        $currentSha = (Get-FileHash -LiteralPath $entry.Path -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($currentSha -ne $entry.Expected) {
            throw "User $($entry.Name) changed during $Stage"
        }
    }
}

function Assert-ConfigPreserved([string] $Stage) {
    Assert-ProfilePreserved $Stage
}

function Assert-SingleStartMenuShortcut([string] $ExpectedExe, [string] $Stage) {
    if (-not (Test-Path -LiteralPath $expectedShortcut)) {
        throw "Missing top-level Start Menu shortcut Buddy.lnk after $Stage"
    }
    $shortcuts = @(Get-ChildItem ([Environment]::GetFolderPath('StartMenu')) -Filter 'Buddy.lnk' -Recurse)
    if ($shortcuts.Count -ne 1) {
        throw "Expected exactly one Buddy.lnk Start Menu shortcut after $Stage, found $($shortcuts.Count)"
    }
    $target = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcuts[0].FullName).TargetPath
    if ($target -ne $ExpectedExe) {
        throw "Start Menu shortcut after $Stage targets '$target' instead of '$ExpectedExe'"
    }
}

function Wait-ForUninstall([string] $Stage) {
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    while (((Test-Path $registration) -or (Test-Path $installKey) -or (Test-Path -LiteralPath $expectedShortcut)) -and [DateTime]::UtcNow -lt $deadline) {
        Start-Sleep -Milliseconds 200
    }
    if ((Test-Path $registration) -or (Test-Path $installKey) -or (Test-Path -LiteralPath $expectedShortcut)) {
        throw "Uninstaller left registry keys or Start Menu shortcut behind after $Stage"
    }
}

function Invoke-GuiProcessVersion([string] $Executable) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $Executable
    $psi.Arguments = '--version'
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $proc = [System.Diagnostics.Process]::Start($psi)
    $stdout = $proc.StandardOutput.ReadToEnd()
    $stderr = $proc.StandardError.ReadToEnd()
    if (-not $proc.WaitForExit(15000)) {
        $proc.Kill()
        throw "Timed out waiting for '$Executable --version'"
    }
    if ($proc.ExitCode -ne 0) {
        throw "'$Executable --version' exited with $($proc.ExitCode): $stderr"
    }
    return $stdout.Trim()
}

$primaryError = $null
try {
    if (Test-Path -LiteralPath $appDataBuddy) {
        # Prior steps in the same ephemeral CI job may create %APPDATA%\Buddy;
        # rename it on the same volume and restore it in finally.
        $backupAppData = Join-Path $env:APPDATA ('Buddy-backup-' + [Guid]::NewGuid().ToString('N'))
        Move-Item -LiteralPath $appDataBuddy -Destination $backupAppData
    }
    New-Item -ItemType Directory -Force -Path $Output | Out-Null
    New-Item -ItemType Directory -Force -Path $appDataBuddy | Out-Null

    $seededConfig = @{
        github = @{
            accounts = @(@{ username = 'cutover-fixture'; org = 'fixture-org' })
        }
        ui = @{
            theme = 'dark'
        }
        electronRollbackSentinel = @{
            keep = $true
        }
    } | ConvertTo-Json -Depth 5
    [IO.File]::WriteAllText($configPath, $seededConfig, [Text.UTF8Encoding]::new($false))
    $seededSha256 = (Get-FileHash -LiteralPath $configPath -Algorithm SHA256).Hash.ToLowerInvariant()

    $seededWindowState = @{
        x = 110
        y = 70
        width = 1020
        height = 740
        isMaximized = $false
        isFullScreen = $false
    } | ConvertTo-Json -Depth 3
    [IO.File]::WriteAllText($windowStatePath, $seededWindowState, [Text.UTF8Encoding]::new($false))
    $seededWindowStateSha256 = (Get-FileHash -LiteralPath $windowStatePath -Algorithm SHA256).Hash.ToLowerInvariant()

    $seededZoom = @{ zoomFactor = 1.0 } | ConvertTo-Json -Depth 2
    [IO.File]::WriteAllText($zoomLevelPath, $seededZoom, [Text.UTF8Encoding]::new($false))
    $seededZoomSha256 = (Get-FileHash -LiteralPath $zoomLevelPath -Algorithm SHA256).Hash.ToLowerInvariant()

    # 1. Install Electron Buddy into $installDir
    $electronProc = Start-Process -FilePath $ElectronInstaller -ArgumentList @('/S', "/D=$installDir") -WindowStyle Hidden -PassThru
    if (-not $electronProc.WaitForExit(180000) -or $electronProc.ExitCode -ne 0) {
        throw "Electron installer failed with exit code $($electronProc.ExitCode)"
    }
    $exe = Join-Path $installDir 'Buddy.exe'
    $electronAsar = Join-Path $installDir 'resources\app.asar'
    $electronUninstaller = Join-Path $installDir 'Uninstall Buddy.exe'
    if (-not (Test-Path -LiteralPath $exe) -or -not (Test-Path -LiteralPath $electronAsar) -or -not (Test-Path -LiteralPath $electronUninstaller)) {
        throw 'Electron installation is missing Buddy.exe, resources\app.asar, or Uninstall Buddy.exe'
    }
    if (-not (Test-Path $registration) -or -not (Test-Path $installKey)) {
        throw 'Electron installation did not write expected shared GUID registry keys'
    }
    Assert-SingleStartMenuShortcut $exe 'Electron install'
    Assert-ConfigPreserved 'Electron install'

    # 2. In-place upgrade from Electron to Native GPUI Buddy
    $nativeProc = Start-Process -FilePath $nativeInstaller -ArgumentList @('/S', "/D=$installDir") -WindowStyle Hidden -PassThru
    if (-not $nativeProc.WaitForExit(180000) -or $nativeProc.ExitCode -ne 0) {
        throw "Native GPUI upgrade installer failed with exit code $($nativeProc.ExitCode)"
    }
    if ((Test-Path -LiteralPath $electronAsar) -or (Test-Path -LiteralPath $electronUninstaller)) {
        throw 'Native GPUI upgrade left Electron runtime files (app.asar or Uninstall Buddy.exe) behind'
    }
    if (-not (Test-Path -LiteralPath $exe) -or -not (Test-Path -LiteralPath (Join-Path $installDir 'uninstall.exe'))) {
        throw 'Native GPUI upgrade did not install Buddy.exe and uninstall.exe'
    }
    $nativeExeSha = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($nativeExeSha -ne $metadata.binarySha256) {
        throw 'Upgraded Buddy.exe SHA-256 does not match qualified native build'
    }
    $observedVersion = Invoke-GuiProcessVersion $exe
    if ($observedVersion -ne "Buddy $($metadata.version)") {
        throw "Upgraded Buddy.exe --version returned '$observedVersion', expected 'Buddy $($metadata.version)'"
    }
    $uninstallMatches = @(Get-ChildItem 'HKCU:/Software/Microsoft/Windows/CurrentVersion/Uninstall' | Where-Object {
        $props = Get-ItemProperty $_.PSPath
        $props.DisplayName -like 'Buddy*'
    })
    if ($uninstallMatches.Count -ne 1 -or $uninstallMatches[0].PSChildName -ne $guid) {
        throw "Expected exactly one Buddy Uninstall entry ($guid) after native upgrade, found $($uninstallMatches.Count)"
    }
    Assert-SingleStartMenuShortcut $exe 'Native GPUI upgrade'
    Assert-ConfigPreserved 'Native GPUI upgrade'

    # 2b. In-place Native-to-Native upgrade over the existing native installation
    $nativeReinstallProc = Start-Process -FilePath $nativeInstaller -ArgumentList @('/S', "/D=$installDir") -WindowStyle Hidden -PassThru
    if (-not $nativeReinstallProc.WaitForExit(180000) -or $nativeReinstallProc.ExitCode -ne 0) {
        throw "Native-to-native upgrade installer failed with exit code $($nativeReinstallProc.ExitCode)"
    }
    $reinstalledExeSha = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($reinstalledExeSha -ne $metadata.binarySha256) {
        throw 'Native-to-native upgraded Buddy.exe SHA-256 does not match qualified native build'
    }
    $reinstalledVersion = Invoke-GuiProcessVersion $exe
    if ($reinstalledVersion -ne "Buddy $($metadata.version)") {
        throw "Native-to-native Buddy.exe --version returned '$reinstalledVersion', expected 'Buddy $($metadata.version)'"
    }
    $reinstalledMatches = @(Get-ChildItem 'HKCU:/Software/Microsoft/Windows/CurrentVersion/Uninstall' | Where-Object {
        $props = Get-ItemProperty $_.PSPath
        $props.DisplayName -like 'Buddy*'
    })
    if ($reinstalledMatches.Count -ne 1 -or $reinstalledMatches[0].PSChildName -ne $guid) {
        throw "Expected exactly one Buddy Uninstall entry ($guid) after native-to-native upgrade, found $($reinstalledMatches.Count)"
    }
    Assert-SingleStartMenuShortcut $exe 'Native-to-native upgrade'
    Assert-ConfigPreserved 'Native-to-native upgrade'

    # 2c. Launch upgraded Native GPUI GUI on a hidden desktop against %APPDATA%\Buddy
    $guiOutDir = Join-Path $Output 'native-upgrade-gui'
    & (Join-Path $PSScriptRoot 'windows-window.ps1') `
        -Exe $exe `
        -OutDir $guiOutDir `
        -ConfigPath $configPath `
        -Actions 'geometry,resize:80:80:980:700,geometry,ctrlkey:81' `
        -ConvexUrl 'http://127.0.0.1:9'
    $guiProcess = Get-Content (Join-Path $guiOutDir 'process.json') -Raw | ConvertFrom-Json
    if ($guiProcess.exitCode -ne 0) {
        throw "Upgraded native GUI exited with code $($guiProcess.exitCode)"
    }
    $guiResize = Get-Content (Join-Path $guiOutDir 'resize.json') -Raw | ConvertFrom-Json
    if ([Math]::Abs($guiResize.width - 980) -gt 2 -or [Math]::Abs($guiResize.height - 700) -gt 2) {
        throw "Upgraded native GUI resize did not apply 980x700: $($guiResize | ConvertTo-Json -Compress)"
    }
    $postGuiConfig = Get-Content $configPath -Raw | ConvertFrom-Json
    if (-not $postGuiConfig.electronRollbackSentinel.keep -or $postGuiConfig.github.accounts[0].username -ne 'cutover-fixture') {
        throw 'Upgraded native GUI launch lost seeded config.json fields or sentinel'
    }
    $postGuiWindow = Get-Content $windowStatePath -Raw | ConvertFrom-Json
    # Allow Windows outer-frame/client-area inset delta (<=24 px) while strictly rejecting unresized 1020x740.
    if ([Math]::Abs($postGuiWindow.width - 980) -gt 24 -or [Math]::Abs($postGuiWindow.height - 700) -gt 24) {
        throw "Upgraded native GUI did not persist resized 980x700 window-state.json bounds: $($postGuiWindow | ConvertTo-Json -Compress)"
    }
    $postGuiZoom = Get-Content $zoomLevelPath -Raw | ConvertFrom-Json
    if ([Math]::Abs([double]$postGuiZoom.zoomFactor - 1.0) -gt 0.001) {
        throw "Upgraded native GUI altered zoom-level.json unexpectedly: $($postGuiZoom | ConvertTo-Json -Compress)"
    }
    # Refresh baselines after native GUI persistence so rollback and uninstall prove zero further mutations.
    $seededSha256 = (Get-FileHash -LiteralPath $configPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $seededWindowStateSha256 = (Get-FileHash -LiteralPath $windowStatePath -Algorithm SHA256).Hash.ToLowerInvariant()
    $seededZoomSha256 = (Get-FileHash -LiteralPath $zoomLevelPath -Algorithm SHA256).Hash.ToLowerInvariant()

    # 3. In-place rollback from Native GPUI back to Electron Buddy
    $rollbackProc = Start-Process -FilePath $ElectronInstaller -ArgumentList @('/S', "/D=$installDir") -WindowStyle Hidden -PassThru
    if (-not $rollbackProc.WaitForExit(180000) -or $rollbackProc.ExitCode -ne 0) {
        throw "Electron rollback installer failed with exit code $($rollbackProc.ExitCode)"
    }
    if (Test-Path -LiteralPath (Join-Path $installDir 'uninstall.exe')) {
        throw 'Electron rollback left native uninstall.exe behind'
    }
    if (-not (Test-Path -LiteralPath $exe) -or -not (Test-Path -LiteralPath $electronAsar) -or -not (Test-Path -LiteralPath $electronUninstaller)) {
        throw 'Electron rollback did not restore Buddy.exe, resources\app.asar, and Uninstall Buddy.exe'
    }
    $expectedHostedConvexUrl = 'https://balanced-trout-451.convex.cloud'
    $asarVerification = Assert-ElectronRollbackAsar `
        -AsarPath $electronAsar `
        -ExpectedConvexUrl $expectedHostedConvexUrl `
        -ExpectedVersion $metadata.version
    $rollbackMatches = @(Get-ChildItem 'HKCU:/Software/Microsoft/Windows/CurrentVersion/Uninstall' | Where-Object {
        $props = Get-ItemProperty $_.PSPath
        $props.DisplayName -like 'Buddy*'
    })
    if ($rollbackMatches.Count -ne 1 -or $rollbackMatches[0].PSChildName -ne $guid) {
        throw "Expected exactly one Buddy Uninstall entry ($guid) after Electron rollback, found $($rollbackMatches.Count)"
    }
    Assert-SingleStartMenuShortcut $exe 'Electron rollback'
    Assert-ConfigPreserved 'Electron rollback'

    # 4. Final clean uninstall of rolled-back Electron
    $cleanProc = Start-Process -FilePath $electronUninstaller -ArgumentList @('/S', '/currentuser') -WindowStyle Hidden -PassThru
    if (-not $cleanProc.WaitForExit(120000) -or $cleanProc.ExitCode -ne 0) {
        throw "Final Electron uninstall failed with exit code $($cleanProc.ExitCode)"
    }
    Wait-ForUninstall 'final Electron uninstall'
    Assert-ConfigPreserved 'final Electron uninstall'

    $electronSha256 = (Get-FileHash -LiteralPath $ElectronInstaller -Algorithm SHA256).Hash.ToLowerInvariant()
    $receipt = [ordered]@{
        result = 'passed'
        version = $metadata.version
        sourceSha = $metadata.sourceSha
        nsisGuid = $guid
        electronInstallerFile = "Buddy-$($metadata.version)-Electron-Setup.exe"
        electronInstallerSha256 = $electronSha256
        electronRollbackConvexUrl = $asarVerification.convexUrl
        electronRollbackConvexUrlVerified = $asarVerification.verified
        electronUpgradeRemovedElectronFiles = $true
        nativeVersionVerified = $observedVersion
        electronRollbackRemovedNativeFiles = $true
        singleUninstallRegistrationVerified = $true
        singleStartMenuShortcutVerified = $true
        configPreservedSha256 = $seededSha256
        windowStatePreserved = $true
        zoomLevelPreserved = $true
        nativeToNativeUpgradeVerified = $true
        upgradedNativeGuiLaunchVerified = $true
    }
    $receipt | ConvertTo-Json -Depth 4 | Set-Content (Join-Path $Output 'upgrade-rollback.json') -Encoding utf8
}
catch { $primaryError = $_; throw }
finally {
    Invoke-NativeCleanup -PrimaryError $primaryError -Cleanup {
        if (Test-Path -LiteralPath (Join-Path $installDir 'Uninstall Buddy.exe')) {
            Start-Process -FilePath (Join-Path $installDir 'Uninstall Buddy.exe') -ArgumentList @('/S', '/currentuser') -WindowStyle Hidden -Wait | Out-Null
        } elseif (Test-Path -LiteralPath (Join-Path $installDir 'uninstall.exe')) {
            Start-Process -FilePath (Join-Path $installDir 'uninstall.exe') -ArgumentList @('/S') -WindowStyle Hidden -Wait | Out-Null
        }
        if (Test-Path -LiteralPath $installDir) {
            Remove-Item -LiteralPath $installDir -Recurse -Force -ErrorAction SilentlyContinue
        }
        if (Test-Path -LiteralPath $appDataBuddy) {
            Remove-Item -LiteralPath $appDataBuddy -Recurse -Force -ErrorAction SilentlyContinue
        }
        if ($backupAppData -and (Test-Path -LiteralPath $backupAppData)) {
            Move-Item -LiteralPath $backupAppData -Destination $appDataBuddy
        }
    }
}

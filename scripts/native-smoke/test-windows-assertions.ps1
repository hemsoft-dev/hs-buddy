#requires -Version 7
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
. (Join-Path $PSScriptRoot 'windows-assertions.ps1')
$source = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../public/icon.ico'))
$icon = [System.Drawing.Icon]::new($source, [System.Drawing.Size]::new(32, 32))
try {
    $valid = Assert-NativeIcon -Handle $icon.Handle -ExpectedIconPath $source
    if (-not $valid.verified -or $valid.width -ne 32) { throw 'Bundled Buddy icon did not qualify' }
    foreach ($invalid in @([IntPtr]::Zero, [System.Drawing.SystemIcons]::Warning.Handle)) {
        $rejected = $false
        try { Assert-NativeIcon -Handle $invalid -ExpectedIconPath $source | Out-Null }
        catch { $rejected = $true }
        if (-not $rejected) { throw 'A missing or unrelated icon qualified' }
    }
    Write-Output 'Native icon guards accept Buddy and reject missing or unrelated icons'
}
finally { $icon.Dispose() }

function Write-TestAsar {
    param(
        [Parameter(Mandatory)] [string] $Path,
        [Parameter(Mandatory)] [string] $Version,
        [Parameter(Mandatory)] [string] $RendererJs,
        [Parameter(Mandatory)] [string] $MainJs
    )
    $pkgBytes = [Text.Encoding]::UTF8.GetBytes((@{ version = $Version } | ConvertTo-Json -Compress))
    $rendererBytes = [Text.Encoding]::UTF8.GetBytes($RendererJs)
    $mainBytes = [Text.Encoding]::UTF8.GetBytes($MainJs)

    $offsetPkg = 0
    $offsetRenderer = $pkgBytes.Length
    $offsetMain = $offsetRenderer + $rendererBytes.Length

    $headerJson = @{
        files = @{
            'package.json' = @{ size = $pkgBytes.Length; offset = "$offsetPkg" }
            dist = @{
                files = @{
                    assets = @{
                        files = @{
                            'app-test.js' = @{ size = $rendererBytes.Length; offset = "$offsetRenderer" }
                        }
                    }
                }
            }
            'dist-electron' = @{
                files = @{
                    'main.js' = @{ size = $mainBytes.Length; offset = "$offsetMain" }
                }
            }
        }
    } | ConvertTo-Json -Depth 10 -Compress
    $headerJsonBytes = [Text.Encoding]::UTF8.GetBytes($headerJson)
    $padLen = (4 - ($headerJsonBytes.Length % 4)) % 4
    $headerPicklePayloadSize = 4 + $headerJsonBytes.Length + $padLen
    $headerSize = 4 + $headerPicklePayloadSize

    $fs = [IO.File]::Create($Path)
    try {
        $bw = [IO.BinaryWriter]::new($fs)
        $bw.Write([uint32]4)
        $bw.Write([uint32]$headerSize)
        $bw.Write([uint32]$headerPicklePayloadSize)
        $bw.Write([uint32]$headerJsonBytes.Length)
        $bw.Write($headerJsonBytes)
        if ($padLen -gt 0) { $bw.Write([byte[]]::new($padLen)) }
        $bw.Write($pkgBytes)
        $bw.Write($rendererBytes)
        $bw.Write($mainBytes)
        $bw.Flush()
    }
    finally { $fs.Dispose() }
}

$asarTestDir = Join-Path ([IO.Path]::GetTempPath()) ('buddy-asar-test-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $asarTestDir | Out-Null
try {
    $expectedUrl = 'https://balanced-trout-451.convex.cloud'
    $goodAsar = Join-Path $asarTestDir 'good.asar'
    Write-TestAsar -Path $goodAsar -Version '0.1.1699' `
        -RendererJs "console.log('Connecting to $expectedUrl')" `
        -MainJs "const u = '$expectedUrl'"
    $ok = Assert-ElectronRollbackAsar -AsarPath $goodAsar -ExpectedConvexUrl $expectedUrl -ExpectedVersion '0.1.1699'
    if (-not $ok.verified -or $ok.rendererBundlesScanned -ne 1) {
        throw 'Valid Electron rollback ASAR failed qualification'
    }

    $cases = @(
        @{ Name = 'loopback 127 renderer'; Version = '0.1.1699'; Renderer = "$expectedUrl http://127.0.0.1:8080"; Main = $expectedUrl },
        @{ Name = 'localhost renderer'; Version = '0.1.1699'; Renderer = "$expectedUrl http://localhost:3000"; Main = $expectedUrl },
        @{ Name = 'ipv6 loopback renderer'; Version = '0.1.1699'; Renderer = "$expectedUrl http://[::1]:3210"; Main = $expectedUrl },
        @{ Name = 'loopback main'; Version = '0.1.1699'; Renderer = $expectedUrl; Main = 'http://127.0.0.1:9' },
        @{ Name = 'localhost main'; Version = '0.1.1699'; Renderer = $expectedUrl; Main = 'http://localhost:3210' },
        @{ Name = 'placeholder subdomain renderer'; Version = '0.1.1699'; Renderer = "$expectedUrl https://ci-placeholder.example.com"; Main = $expectedUrl },
        @{ Name = 'missing hosted renderer'; Version = '0.1.1699'; Renderer = 'console.log("no url")'; Main = $expectedUrl },
        @{ Name = 'wrong version'; Version = '0.1.1698'; Renderer = $expectedUrl; Main = $expectedUrl }
    )
    foreach ($case in $cases) {
        $badPath = Join-Path $asarTestDir ($case.Name.Replace(' ', '-') + '.asar')
        Write-TestAsar -Path $badPath -Version $case.Version -RendererJs $case.Renderer -MainJs $case.Main
        $rejected = $false
        try {
            Assert-ElectronRollbackAsar -AsarPath $badPath -ExpectedConvexUrl $expectedUrl -ExpectedVersion '0.1.1699' | Out-Null
        }
        catch { $rejected = $true }
        if (-not $rejected) {
            throw "Invalid Electron rollback ASAR ($($case.Name)) unexpectedly qualified"
        }
    }
    Write-Output 'Electron rollback ASAR guards accept production Convex bundle and reject loopback, placeholder, missing, and mismatched versions'
}
finally {
    if (Test-Path -LiteralPath $asarTestDir) {
        Remove-Item -LiteralPath $asarTestDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

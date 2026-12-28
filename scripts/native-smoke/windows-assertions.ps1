function Assert-NativeIcon {
    param([IntPtr] $Handle, [Parameter(Mandatory)] [string] $ExpectedIconPath)
    if ($Handle -eq [IntPtr]::Zero) { throw 'Registered Buddy window icon is missing' }
    $actual = [System.Drawing.Icon]::FromHandle($Handle)
    $expected = [System.Drawing.Icon]::new($ExpectedIconPath, $actual.Size)
    $actualPixels = $actual.ToBitmap()
    $expectedPixels = $expected.ToBitmap()
    try {
        for ($y = 0; $y -lt $actualPixels.Height; $y++) {
            for ($x = 0; $x -lt $actualPixels.Width; $x++) {
                $left = $actualPixels.GetPixel($x, $y)
                $right = $expectedPixels.GetPixel($x, $y)
                if ($left.A -eq 0 -and $right.A -eq 0) { continue }
                if ($left.ToArgb() -ne $right.ToArgb()) { throw 'Registered window icon differs from the bundled Buddy icon' }
            }
        }
        return @{ width = $actualPixels.Width; height = $actualPixels.Height; verified = $true }
    }
    finally { $actualPixels.Dispose(); $expectedPixels.Dispose(); $expected.Dispose() }
}

function Assert-ElectronRollbackAsar {
    param(
        [Parameter(Mandatory)] [string] $AsarPath,
        [Parameter(Mandatory)] [string] $ExpectedConvexUrl,
        [Parameter(Mandatory)] [string] $ExpectedVersion
    )
    if (-not (Test-Path -LiteralPath $AsarPath)) {
        throw "Missing Electron app archive at $AsarPath"
    }
    $stream = [IO.File]::OpenRead($AsarPath)
    try {
        $reader = [IO.BinaryReader]::new($stream)
        if ($stream.Length -lt 16) {
            throw "Electron app archive is truncated: $AsarPath"
        }
        $sizePicklePayload = $reader.ReadUInt32()
        $headerSize = $reader.ReadUInt32()
        if ($sizePicklePayload -ne 4 -or $headerSize -lt 8 -or (8L + $headerSize) -gt $stream.Length) {
            throw "Invalid ASAR header size ($headerSize) in $AsarPath"
        }
        $null = $reader.ReadUInt32()
        $headerStringLength = $reader.ReadUInt32()
        if ($headerStringLength -le 0 -or (16L + $headerStringLength) -gt (8L + $headerSize)) {
            throw "Invalid ASAR header JSON length ($headerStringLength) in $AsarPath"
        }
        $headerBytes = $reader.ReadBytes([int]$headerStringLength)
        $header = [Text.Encoding]::UTF8.GetString($headerBytes) | ConvertFrom-Json -Depth 100
        $dataBaseOffset = 8L + [int64]$headerSize

        $readEntry = {
            param($Entry, [string] $Label)
            if ($null -eq $Entry -or $Entry.unpacked -eq $true) {
                throw "Expected packed ASAR file at $Label"
            }
            $entryOffset = [int64]$Entry.offset
            $entrySize = [int64]$Entry.size
            if ($entrySize -lt 0 -or ($dataBaseOffset + $entryOffset + $entrySize) -gt $stream.Length) {
                throw "ASAR entry $Label points outside archive bounds"
            }
            $stream.Seek($dataBaseOffset + $entryOffset, [IO.SeekOrigin]::Begin) | Out-Null
            $bytes = [byte[]]::new($entrySize)
            $readTotal = 0
            while ($readTotal -lt $entrySize) {
                $chunk = $stream.Read($bytes, $readTotal, [int]($entrySize - $readTotal))
                if ($chunk -le 0) { throw "Unexpected EOF reading ASAR entry $Label" }
                $readTotal += $chunk
            }
            return [Text.Encoding]::UTF8.GetString($bytes)
        }

        $rootFiles = $header.files
        $pkgEntry = if ($rootFiles) { $rootFiles.PSObject.Properties['package.json']?.Value } else { $null }
        if ($null -eq $pkgEntry) { throw 'Electron app.asar is missing package.json' }
        $asarPkg = (& $readEntry $pkgEntry 'package.json') | ConvertFrom-Json
        if ($asarPkg.version -ne $ExpectedVersion) {
            throw "Electron app.asar version '$($asarPkg.version)' does not match expected '$ExpectedVersion'"
        }

        $distNode = if ($rootFiles) { $rootFiles.PSObject.Properties['dist']?.Value } else { $null }
        $assetsNode = if ($distNode -and $distNode.files) { $distNode.files.PSObject.Properties['assets']?.Value } else { $null }
        $rendererAssets = if ($assetsNode) { $assetsNode.files } else { $null }
        if ($null -eq $rendererAssets) {
            throw 'Electron app.asar is missing dist/assets'
        }
        $forbiddenPattern = '(?i)(?:https?|wss?)://(?:127\.\d{1,3}\.\d{1,3}\.\d{1,3}|localhost|\[::1\]|0\.0\.0\.0|[a-z0-9.-]*placeholder[a-z0-9.-]*)(?::\d+)?'
        $rendererJsCount = 0
        $rendererHasExpected = $false
        foreach ($prop in $rendererAssets.PSObject.Properties) {
            if (-not $prop.Name.EndsWith('.js')) { continue }
            $rendererJsCount += 1
            $content = & $readEntry $prop.Value "dist/assets/$($prop.Name)"
            if ($content.Contains($ExpectedConvexUrl)) {
                $rendererHasExpected = $true
            }
            $badMatch = [regex]::Match($content, $forbiddenPattern)
            if ($badMatch.Success) {
                throw "Electron rollback renderer bundle dist/assets/$($prop.Name) embeds forbidden URL '$($badMatch.Value)'"
            }
        }
        if ($rendererJsCount -eq 0) {
            throw 'Electron app.asar dist/assets contains no JavaScript bundles'
        }
        if (-not $rendererHasExpected) {
            throw "Electron rollback renderer bundles under dist/assets do not embed expected Convex URL '$ExpectedConvexUrl'"
        }

        $mainNode = if ($rootFiles) { $rootFiles.PSObject.Properties['dist-electron']?.Value } else { $null }
        $mainFiles = if ($mainNode) { $mainNode.files } else { $null }
        if ($null -eq $mainFiles) {
            throw 'Electron app.asar is missing dist-electron'
        }
        foreach ($prop in $mainFiles.PSObject.Properties) {
            if (-not ($prop.Name.EndsWith('.js') -or $prop.Name.EndsWith('.mjs'))) { continue }
            $content = & $readEntry $prop.Value "dist-electron/$($prop.Name)"
            $badMatch = [regex]::Match($content, $forbiddenPattern)
            if ($badMatch.Success) {
                throw "Electron rollback main bundle dist-electron/$($prop.Name) embeds forbidden URL '$($badMatch.Value)'"
            }
        }

        return @{
            verified = $true
            version = $asarPkg.version
            convexUrl = $ExpectedConvexUrl
            rendererBundlesScanned = $rendererJsCount
        }
    }
    finally {
        $stream.Dispose()
    }
}

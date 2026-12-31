#requires -Version 7.2
# Static inspection only. Never execute or load the candidate as a module.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $ExecutablePath,
    [Parameter(Mandatory)][ValidatePattern('^[a-fA-F0-9]{40}$')][string] $CommitSha,
    [Parameter(Mandatory)][ValidateRange(1,65535)][int] $ReleaseNumber,
    [string] $ManifestPath,
    [switch] $ExpectUpdater
)

$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath $ExecutablePath).Path
$commit = $CommitSha.ToLowerInvariant()
$version = "$ReleaseNumber.0.0.0"
$product = "1.0.$ReleaseNumber+$commit"
$item = Get-Item -LiteralPath $exe
if ($item.PSIsContainer -or $item.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint) -or
    $item.Name -cne 'LANMinecraft.exe' -or $item.Length -gt 128MB) {
    throw 'Expected one ordinary LANMinecraft.exe'
}

function Get-ResourceEntries([int] $Offset) {
    $named = [BitConverter]::ToUInt16($resources, $Offset + 12)
    $ids = [BitConverter]::ToUInt16($resources, $Offset + 14)
    $entries = @{}
    for ($i = 0; $i -lt $ids; $i++) {
        $pos = $Offset + 16 + 8 * ($named + $i)
        $key = [BitConverter]::ToInt32($resources, $pos)
        $entry = [BitConverter]::ToInt32($resources, $pos + 4)
        $entries.Add($key, ($entry -band 0x7fffffff))
    }
    return $entries
}

function Read-ResourceBytes([int] $Type, [int] $Id) {
    $ids = Get-ResourceEntries $types[$Type]
    if (!$ids.ContainsKey($Id)) { throw "Missing resource $Type/$Id" }
    $languages = Get-ResourceEntries $ids[$Id]
    if ($languages.Count -ne 1) { throw "Ambiguous resource $Type/$Id" }
    $offset = @($languages.Values)[0]
    $rva = [BitConverter]::ToInt32($resources, $offset)
    $size = [BitConverter]::ToInt32($resources, $offset + 4)
    $bytes = $reader.GetSectionData($rva).GetReader().ReadBytes($size)
    return ,$bytes
}

$stream = [IO.File]::Open($exe, 'Open','Read','Read')
try {
    $info = [Diagnostics.FileVersionInfo]::GetVersionInfo($exe)
    if ($info.OriginalFilename -cne 'LANMinecraft.exe' -or $info.FileVersion -cne $version -or
        $info.FileVersionRaw -ne [version]$version -or $info.ProductVersion -cne $product -or
        $info.ProductVersionRaw -ne [version]"1.0.$ReleaseNumber.0") {
        throw 'PE versions or original filename differ from the release identity'
    }
    $hash = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ManifestPath) {
        $pointer = Get-Content -LiteralPath $ManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($pointer.schemaVersion -ne 2 -or $pointer.assetName -cne 'LANMinecraft.exe' -or
            $pointer.commitSha -cne $commit -or $pointer.releaseNumber -ne $ReleaseNumber -or
            [string]$pointer.version -cne [string]$ReleaseNumber -or !$pointer.publishedAtUtc -or
            $pointer.sha256 -cne $hash -or $pointer.sizeBytes -ne $stream.Length) {
            throw 'update.json does not match the exact PE bytes'
        }
    }
    $reader = [Reflection.PortableExecutable.PEReader]::new($stream)
    $header = $reader.PEHeaders.PEHeader
    if ($reader.PEHeaders.CoffHeader.Machine -ne 'Amd64' -or $header.Magic -ne 'PE32Plus' -or
        $header.Subsystem -ne 'WindowsGui' -or $header.CorHeaderTableDirectory.Size -or
        !$header.ImportTableDirectory.Size) {
        throw 'Expected x64 native Windows GUI without a CLR header'
    }
    $imports = $reader.GetSectionData($header.ImportTableDirectory.RelativeVirtualAddress).GetReader().ReadBytes($header.ImportTableDirectory.Size)
    $dlls = @(for ($pos = 12; $pos -lt $imports.Length; $pos += 20) {
        $address = [BitConverter]::ToInt32($imports, $pos)
        if (!$address) { break }
        $entry = $reader.GetSectionData($address).GetReader()
        $name = $entry.ReadUTF8([Math]::Min(260,$entry.RemainingBytes)).Split([char]0)[0].ToLowerInvariant()
        if ($name -notmatch '^[a-z0-9_.-]+\.dll$' -or
            $name -match '^(?:api-ms-win-crt-|vcruntime|msvc[pr]|concrt|ucrtbase|hostfxr|coreclr|mscoree|clr\.|wpfgfx|presentation|webview|libcef|chrome|steam_api)' -or
            ($name -notlike 'api-ms-win-*' -and !(Test-Path -LiteralPath (Join-Path ([Environment]::SystemDirectory) $name) -PathType Leaf))) {
            throw "Unexpected portable import $name"
        }
        $name
    })
    foreach ($name in 'kernel32.dll','user32.dll') {
        if ($name -notin $dlls) { throw "Missing Windows dependency $name" }
    }
    # Only these desktop dependencies may be deferred. A delay descriptor
    # consists of eight DWORDs, with the name RVA in the second DWORD.
    $expected = @('d2d1.dll','dwrite.dll','dxgi.dll','uiautomationcore.dll','shell32.dll','dwmapi.dll')
    $table = $header.DelayImportTableDirectory
    if ($table.Size -ne 32 * ($expected.Count + 1) -or !$table.RelativeVirtualAddress) {
        throw 'Unexpected delay import directory'
    }
    $bytes = $reader.GetSectionData($table.RelativeVirtualAddress).GetReader().ReadBytes($table.Size)
    $delayed = @(for ($pos = 0; $pos -lt $bytes.Length - 32; $pos += 32) {
        $address = [BitConverter]::ToInt32($bytes, $pos + 4)
        if ([BitConverter]::ToInt32($bytes, $pos) -ne 1 -or $address -le 0) {
            throw 'Invalid delay import descriptor'
        }
        $entry = $reader.GetSectionData($address).GetReader()
        $name = $entry.ReadUTF8([Math]::Min(260,$entry.RemainingBytes)).Split([char]0)[0].ToLowerInvariant()
        if ($name -cnotin $expected -or $name -in $dlls -or
            !(Test-Path -LiteralPath (Join-Path ([Environment]::SystemDirectory) $name) -PathType Leaf)) {
            throw "Unexpected delay import $name"
        }
        $name
    })
    if (($bytes[-32..-1] -ne 0) -or (Compare-Object $expected $delayed)) {
        throw 'Missing or duplicate desktop dependency or invalid terminator'
    }

    $resources = $reader.GetSectionData($header.ResourceTableDirectory.RelativeVirtualAddress).GetReader().ReadBytes($header.ResourceTableDirectory.Size)
    $types = Get-ResourceEntries 0
    foreach ($type in 3,10,14,16,24) {
        if (!$types.ContainsKey($type)) { throw "Missing PE resource type $type" }
    }
    $rc = Get-ResourceEntries $types[10]
    if ($rc.Count -ne 2 -or !$rc.ContainsKey(301) -or !$rc.ContainsKey(302)) { throw 'Unexpected payload in RCDATA' }
    $notices = Read-ResourceBytes 10 302
    $noticesHash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($notices))
    if ($noticesHash -ne (Get-FileHash -LiteralPath "$PSScriptRoot/../Rust/build/third-party.zip").Hash) {
        throw 'Dependency license notices are missing or changed'
    }
    $ofl = Read-ResourceBytes 10 301
    $oflHash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($ofl))
    if ($oflHash -ne (Get-FileHash -LiteralPath "$PSScriptRoot/../Program/Assets/Fonts/OFL.txt").Hash) {
        throw 'Roboto license is missing or changed'
    }
    $icons = Get-ResourceEntries $types[14]
    if ($icons.Count -ne 1) { throw 'Expected exactly one icon group' }
    $icon = Read-ResourceBytes 14 @($icons.Keys)[0]
    $hasLarge = $false
    for ($i = 0; $i -lt [BitConverter]::ToUInt16($icon,4); $i++) {
        $pos = 6 + 14*$i
        $id = [BitConverter]::ToUInt16($icon,$pos + 12)
        $image = Read-ResourceBytes 3 $id
        if ($image.Length -ne [BitConverter]::ToInt32($icon,$pos + 8)) { throw 'Invalid icon size' }
        if (!$icon[$pos] -and !$icon[$pos + 1]) { $hasLarge = $true }
    }
    if (!$hasLarge) { throw 'Missing 256 x 256 icon' }
    $manifest = [xml][Text.Encoding]::UTF8.GetString((Read-ResourceBytes 24 1)).TrimStart([char]0xfeff)
    $requested = $manifest.SelectSingleNode("//*[local-name()='requestedExecutionLevel']")
    $dpi = $manifest.SelectSingleNode("//*[local-name()='dpiAwareness']")
    if ($requested.level -cne 'asInvoker' -or $requested.uiAccess -cne 'false' -or $dpi.InnerText -cne 'PerMonitorV2') {
        throw 'Invalid privilege level or DPI policy'
    }
    $image = [IO.File]::ReadAllBytes($exe)
    $ascii = [Text.Encoding]::ASCII.GetString($image)
    # The old WinHTTP bootstrap is gone. Require the two actual offline
    # payloads in the final artifact, not just their names or pin strings.
    $lock = Get-Content -LiteralPath "$PSScriptRoot/desktop-components.lock.json" -Raw | ConvertFrom-Json
    $offsets = [regex]::Matches($ascii, 'LMHOST01')
    foreach ($kind in 'assets','steam-native') {
        $pins = @($lock.components | Where-Object kind -CEQ $kind)
        if ($pins.Count -ne 1) { throw "Missing or duplicate desktop pin $kind" }
        $pin = $pins[0]
        $found = 0
        $sha = [Security.Cryptography.SHA256]::Create()
        try {
            foreach ($match in $offsets) {
                if ($match.Index + $pin.sizeBytes -gt $image.Length) { continue }
                $digest = $sha.ComputeHash($image, $match.Index, $pin.sizeBytes)
                if ([Convert]::ToHexString($digest).ToLowerInvariant() -ceq $pin.sha256) { $found++ }
            }
        } finally { $sha.Dispose() }
        if ($found -ne 1) { throw "Expected exactly one verified embedded packet for $kind, found $found" }
    }
    if ($ascii.Contains("## 558`r`n- ") -or $ascii.Contains("## 558`n- ")) {
        throw 'The release history must be fetched on demand, not embedded'
    }
    foreach ($marker in '--track-playtime','--prune-playtime','LMHOST01','LMDESK01') {
        if (!$ascii.Contains($marker)) { throw "Missing launcher marker $marker" }
    }
    foreach ($marker in '--apply-rust-update','/releases/download/latest/') {
        if ($ascii.Contains($marker) -ne $ExpectUpdater.IsPresent) { throw 'Unexpected update feature configuration' }
    }
    foreach ($marker in 'powershell.exe','LANMINECRAFT_BOOTSTRAP_TEST','hostfxr.dll','WebView2Loader.dll') {
        if ($ascii.Contains($marker,[StringComparison]::OrdinalIgnoreCase)) { throw "Unexpected runtime marker $marker" }
    }
    [pscustomobject]@{
        ProductVersion = $product
        SizeBytes = $stream.Length
        Sha256 = $hash
        SelfUpdate = $ExpectUpdater.IsPresent
        Imports = @($dlls | Sort-Object -Unique)
        DelayedImports = $delayed
    }
} finally {
    if ($reader) { $reader.Dispose() }
    $stream.Dispose()
}

# Managed installations only. Recompute the expected compatibility hash
# from published digests, independently of Rust and without staging packs.
# The Rust side must already have checked each file against that manifest.
#requires -Version 7.5
param(
    [Parameter(Mandatory)][string]$PublishedDll,
    [Parameter(Mandatory)][string]$LibraryDir,
    [string]$Observed
)
$ErrorActionPreference = 'Stop'
$expected = '12C95A99774A32B86B987EB42DDB6CA5A425F3D472E1857C46BE10288C8D8C15'
if ((Get-FileHash -LiteralPath $PublishedDll).Hash -ne $expected) { throw 'Expected published DLL 558' }
$assembly = [Reflection.Assembly]::LoadFrom((Resolve-Path -LiteralPath $PublishedDll).Path)
$type = $assembly.GetType('Minecraft.PackHashService', $true)
$flags = [Reflection.BindingFlags]'Static, NonPublic'
$comparer = [StringComparer]::OrdinalIgnoreCase
$roots = [Collections.Generic.HashSet[string]]::new(
    [string[]]$type.GetField('IncludedRoots', $flags).GetValue($null), $comparer)
$files = [Collections.Generic.HashSet[string]]::new(
    [string[]]$type.GetField('IncludedFiles', $flags).GetValue($null), $comparer)
$skip = $type.GetMethod('ShouldSkip', $flags)
$hash = $type.GetMethod('HashBytes', $flags)
function Get-ReferenceHash([string]$Text) {
    $hash.Invoke($null, (, [Text.Encoding]::UTF8.GetBytes($Text)))
}
$index = Get-Content (Join-Path $LibraryDir 'catalog.json') -Raw -Encoding utf8 |
    ConvertFrom-Json -AsHashtable -DateKind String
if ($Observed) {
    $observedRows = Get-Content -LiteralPath $Observed -Raw -Encoding utf8 |
        ConvertFrom-Json -AsHashtable -DateKind String
    if ($observedRows.Count -ne $index.packs.Count) { throw 'Catalog membership changed' }
}
foreach ($entry in $index.packs) {
    $source = $entry.source
    $key = Get-ReferenceHash "$($source.owner)/$($source.repo)/$($source.tag)"
    $snapshot = Get-Content -LiteralPath (Join-Path $LibraryDir "Launch/$key.json") -Raw -Encoding utf8 |
        ConvertFrom-Json -AsHashtable -DateKind String
    foreach ($prop in 'owner','repo','tag') {
        if ($snapshot.source[$prop] -cne $source[$prop]) { throw 'Wrong snapshot source' }
    }
    $manifest = $snapshot.manifest | ConvertFrom-Json -AsHashtable -DateKind String
    $records = [Collections.Generic.List[string]]::new()
    $seen = [Collections.Generic.HashSet[string]]::new($comparer)
    foreach ($file in $manifest.files) {
        $path = $file.path.Replace('\','/')
        if (!$seen.Add($path) -or $file.sha256 -notmatch '^[A-Fa-f0-9]{64}$') {
            throw "Bad inventory row in $($entry.id)"
        }
        $slash = $path.IndexOf('/')
        $included = if ($slash -lt 0) { $files.Contains($path) } else { $roots.Contains($path.Substring(0,$slash)) }
        if ($included -and !$skip.Invoke($null, (, $path))) {
            $records.Add($path.ToLowerInvariant() + '|' + $file.sha256.ToLowerInvariant())
        }
    }
    $records.Sort($comparer)
    $actual = Get-ReferenceHash ($records -join "`n")
    $manifestHash = Get-ReferenceHash $snapshot.manifest
    if ($Observed) {
        $row = $observedRows[$entry.id]
        if ($row.manifest -cne $manifestHash -or $row.hash -cne $actual -or
            $row.revision -cne $manifest.revision -or $row.files -ne $manifest.files.Count) {
            throw "Different manifest or compatibility hash for $($entry.id)"
        }
    }
    "$($entry.id) $manifestHash $actual $($records.Count)"
}

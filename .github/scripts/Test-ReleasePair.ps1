#requires -Version 7.2
# Entirely local, including every failure path. This file never imports GhRetry.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'ReleasePair.ps1')

function Add-FakeFile([string]$Name, [byte[]]$Bytes) {
    if ($script:db.assets.Values.name -icontains $Name) { throw "Asset exists: $Name" }
    $id = [long]$script:db.next
    $script:db.next++
    $script:db.assets[$id] = [pscustomobject]@{
        id = $id; name = $Name; size = $Bytes.Length; state = 'uploaded'
        created_at = [DateTimeOffset]::UtcNow.ToString('o')
        digest = 'sha256:' + [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($Bytes)).ToLowerInvariant()
    }
    $script:db.bytes[$id] = $Bytes
}

function Test-Cut([string]$Point) {
    if ($script:db.fault -eq $Point) {
        $script:db.tripped = $true
        $script:db.offline = $script:db.crash
        throw "Fault: $Point"
    }
}

function Assert-PublicationHead {
    $script:db.headChecks++
    Test-Cut "head-$($script:db.headChecks)"
}

function Invoke-Gh {
    $script:LASTEXITCODE = 0
    if ($script:db.offline) { throw 'Simulated runner termination' }
    if ($args[0] -ceq 'release' -and $args[1] -ceq 'upload' -and $args[2] -ceq 'latest' -and
        $args[-2] -ceq '--repo' -and $args[-1] -ceq 'local/fixture' -and $args -notcontains '--clobber') {
        for ($j = 3; $j -lt $args.Count - 2; $j++) {
            $script:db.uploads++
            Test-Cut "before-upload-$($script:db.uploads)"
            $path = $args[$j]
            Add-FakeFile ([IO.Path]::GetFileName($path)) ([IO.File]::ReadAllBytes($path))
            if ($script:db.fault -eq "starter-$($script:db.uploads)") {
                $asset = $script:db.assets[[long]($script:db.next - 1)]
                $asset.state = 'starter'
                $asset.digest = $null
                $asset.size = 0
                Test-Cut "starter-$($script:db.uploads)"
            }
            Test-Cut "after-upload-$($script:db.uploads)"
        }
        return
    }
    if ($args[0] -cne 'api') { throw 'Unexpected fixture command' }
    if ($args[1] -ceq 'repos/local/fixture/releases/tags/latest') {
        return @{id=67; tag_name='latest'; draft=$false; prerelease=$false; assets=@($script:db.assets.Values)} |
            ConvertTo-Json -Depth 6 -Compress
    }
    if ($args[1] -cmatch '^repos/local/fixture/releases/assets/([0-9]+)$' -and
        $args[3] -ceq 'Accept: application/octet-stream') {
        return [Text.Encoding]::UTF8.GetString($script:db.bytes[[long]$Matches[1]])
    }
    if ($args[1] -cne '--method' -or $args[3] -cnotmatch '^repos/local/fixture/releases/assets/([0-9]+)$') {
        throw 'Unexpected fixture API route'
    }
    $id = [long]$Matches[1]
    $asset = $script:db.assets[$id]
    if (!$asset) { throw 'Asset does not exist' }
    if ($args[2] -ceq 'DELETE') {
        $script:db.deletes++
        Test-Cut "before-delete-$($script:db.deletes)"
        $script:db.assets.Remove($id)
        $script:db.bytes.Remove($id)
        Test-Cut "after-delete-$($script:db.deletes)"
        return
    }
    if ($args[2] -cne 'PATCH' -or $args[4] -cne '-f' -or $args[5] -cnotmatch '^name=(.+)$') {
        throw 'Expected a rename'
    }
    $newName = $Matches[1]
    $script:db.moves++
    Test-Cut "before-move-$($script:db.moves)"
    if ($script:db.assets.Values.name -icontains $newName) { throw "Destination exists: $newName" }
    $asset.name = $newName
    Test-Cut "after-move-$($script:db.moves)"
    return $asset | ConvertTo-Json -Compress
}

function New-Pointer([string]$Text, [int]$Release) {
    $bytes = [Text.Encoding]::UTF8.GetBytes($Text)
    return @{schemaVersion=2; assetName='LANMinecraft.exe'; releaseNumber=$Release; commitSha=('c' * 40)
        sha256=[Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
        sizeBytes=$bytes.Length} | ConvertTo-Json -Compress
}

function Reset-Fixture([string]$Cut, [bool]$Terminate) {
    $script:db = @{assets=@{};bytes=@{};next=103;uploads=0;moves=0;deletes=0;headChecks=0
        tripped=$false;offline=$false;crash=$Terminate;fault=$Cut}
    Add-FakeFile 'LANMinecraft.exe' ([Text.Encoding]::UTF8.GetBytes('baseline'))
    Add-FakeFile 'update.json' ([Text.Encoding]::UTF8.GetBytes((New-Pointer 'baseline' 558)))
    Add-FakeFile 'independent.zip' ([byte[]]@(2,4,6))
    return Get-PairIdentity (Get-PairRelease 'local/fixture')
}

function Assert-Fixture([string]$Expected) {
    $r = Get-PairRelease 'local/fixture'
    Assert-PairManifest 'local/fixture' $r
    $id = (Get-PairAsset $r 'LANMinecraft.exe').id
    if ([Text.Encoding]::UTF8.GetString($script:db.bytes[$id]) -cne $Expected -or
        $r.assets.Count -ne 3 -or (Get-PairAsset $r 'independent.zip').id -ne 105) {
        throw "Wrong pair, unrelated file modified or residual staging. Expected $Expected"
    }
    $script:passed++
}

function Invoke-Fixture([string]$Point, [bool]$Terminate) {
    $identity = Reset-Fixture $Point $Terminate
    $problem = $null
    try { Publish-ReleasePair 'local/fixture' $identity $source }
    catch { $problem = $_ }
    if ($Point -and !$script:db.tripped) { throw "Did not reach $Point. $problem" }
    if (!$Point -and $problem) { throw $problem }
    $script:db.offline = $false
    $script:db.fault = ''
    $lock = Get-PairAsset (Get-PairRelease 'local/fixture') $pairLockName
    if ($lock) {
        # Prevent hosted context of a real workflow running this local fixture
        # from being mistaken for a different writer.
        $blocked = $false
        try { Repair-PendingReleasePair 'local/fixture' } catch { $blocked = $true }
        if (!$blocked) { throw 'Stole an active transaction' }
        $script:db.assets[$lock.id].created_at = [DateTimeOffset]::UtcNow.AddHours(-1).ToString('o')
        Repair-PendingReleasePair 'local/fixture'
    }
    $committed = !$Point -or $Point -eq 'after-move-4' -or $Point -like '*-delete-*'
    if (!$committed -and !$problem) { throw 'Reported success for reverted publication' }
    if ($committed) { Assert-Fixture 'candidate' } else { Assert-Fixture 'baseline' }
}

$source = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot ("../../artifacts/agent-runs/pair-test-" + [guid]::NewGuid().ToString('N'))))
$script:passed = 0
foreach ($dir in (Split-Path (Split-Path $source -Parent) -Parent), (Split-Path $source -Parent), $source) {
    if (([IO.Directory]::CreateDirectory($dir)).Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
        throw 'Unexpected local fixture path'
    }
}
try {
    @{owner='Test-ReleasePair'; purpose='Local release pair fixture'; createdAt=[DateTimeOffset]::UtcNow
        expectedSizeGiB=0.001; deleteBy=[DateTimeOffset]::UtcNow.AddHours(1); requiredResults=@('Console assertions')} |
        ConvertTo-Json | Set-Content -LiteralPath "$source/RUN.json"
    [IO.File]::WriteAllText("$source/LANMinecraft.exe", 'candidate')
    [IO.File]::WriteAllText("$source/update.json", (New-Pointer 'candidate' 559))
    Invoke-Fixture '' $false
    foreach ($terminate in $false, $true) {
        foreach ($n in 1..3) { Invoke-Fixture "starter-$n" $terminate }
        foreach ($point in 'head-1','head-2') { Invoke-Fixture $point $terminate }
        foreach ($side in 'before','after') {
            foreach ($n in 1..4) { Invoke-Fixture "$side-move-$n" $terminate }
            foreach ($n in 1..3) {
                Invoke-Fixture "$side-upload-$n" $terminate
                Invoke-Fixture "$side-delete-$n" $terminate
            }
        }
    }
    $identity = Reset-Fixture '' $false
    $failed = $false
    try { Publish-ReleasePair 'local/fixture' "$identity-changed" $source } catch { $failed = $true }
    if (!$failed -or $script:db.uploads) { throw 'Published with a stale latest identity' }
    Assert-Fixture 'baseline'
    [void](Reset-Fixture '' $false)
    $script:db.assets[[long]103].digest = 'sha256:' + ('e' * 64)
    $identity = Get-PairIdentity (Get-PairRelease 'local/fixture')
    $failed = $false
    try { Publish-ReleasePair 'local/fixture' $identity $source } catch { $failed = $true }
    if (!$failed -or $script:db.uploads) { throw 'Published over inconsistent metadata' }
    $script:passed++
    # Simulate a hosted job stopping between the two canonical names.
    $identity = Reset-Fixture 'after-move-2' $true
    try { Publish-ReleasePair 'local/fixture' $identity $source } catch { if (!$script:db.offline) { throw } }
    $script:db.offline = $false
    $script:db.fault = ''
    $marker = Get-PairAsset (Get-PairRelease 'local/fixture') $pairLockName
    $record = Read-PairJson 'local/fixture' $marker
    $record | Add-Member hostedRun '999' -Force
    $record | Add-Member attempt '4' -Force
    $raw = [Text.Encoding]::UTF8.GetBytes(($record | ConvertTo-Json -Depth 5))
    $script:db.bytes[$marker.id] = $raw
    $script:db.assets[$marker.id].size = $raw.Length
    $script:db.assets[$marker.id].digest = 'sha256:' + [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($raw)).ToLowerInvariant()
    foreach ($owner in @(@('998','4'), @('999','3'))) {
        $refused = $false
        try { Repair-OwnedReleasePair 'local/fixture' $owner[0] $owner[1] } catch { $refused = $true }
        if (!$refused -or $script:db.deletes -or $script:db.moves -ne 2) { throw 'Recovered another publisher prematurely' }
        $script:passed++
    }
    $other = Get-PairAsset (Get-PairRelease 'local/fixture') 'LANMinecraft.exe'
    $digest = $other.digest
    $script:db.assets[$other.id].digest = 'sha256:' + ('0' * 64)
    $refused = $false
    try { Repair-OwnedReleasePair 'local/fixture' '999' '4' } catch { $refused = $true }
    if (!$refused -or $script:db.deletes -or $script:db.moves -ne 2) { throw 'Replaced an unknown asset' }
    $script:passed++
    $script:db.assets[$other.id].digest = $digest
    Repair-OwnedReleasePair 'local/fixture' '999' '4'
    Assert-Fixture 'baseline'
    Write-Host "Release pair: $script:passed local scenarios passed"
} finally {
    foreach ($name in 'LANMinecraft.exe','update.json','RUN.json') {
        $path = Join-Path $source $name
        if (Test-Path -LiteralPath $path -PathType Leaf) { Remove-Item -LiteralPath $path }
    }
    [IO.Directory]::Delete($source, $false)
}

#requires -Version 7.2
# Read-only except for Preserve and RecoverOwned in the hosted main publisher.
[CmdletBinding()]
param(
    [ValidateSet('Inspect','Preserve','RecoverOwned','BeforePublish','AfterPublish','Archive','ManualCheck','ManualReadback')][string] $Mode = 'Inspect',
    [string] $PreviousIdentity,
    [string] $CandidateDirectory
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '../scripts/GhRetry.ps1')
. (Join-Path $PSScriptRoot '../scripts/ReleasePair.ps1')
$repository = 'MarkZamore/LANMinecraft'
$archive = 'launcher-558'
$reference = '372cbd9d089d06115a3a694cadefa9b008fc080b'
$expected558 = @{
    'LANMinecraft.exe' = @{ length = 9476096; digest = '169a48dc12274c3fcb29dd6d9d9e89c6feb6d7ccba11826979e9d9913e95b1c4' }
    'update.json' = @{ length = 329; digest = 'ed2d2946dbfb9be9794c694a224df69b87c98be92eb608492881100049d7cc5e' }
}
$workspace = (Resolve-Path "$PSScriptRoot/../..").Path

function Invoke-CheckedReleaseRequest {
    $data = Invoke-Gh @args
    if ($LASTEXITCODE) { throw 'Release query failed. No absence or success inferred.' }
    return $data
}

function Assert-MainHead {
    $head = Invoke-CheckedReleaseRequest api "repos/$repository/git/ref/heads/main" --jq '.object.sha'
    if ($head -cne $env:GITHUB_SHA) { throw 'Main advanced during publication' }
}

function Get-ReleaseIdentity([string] $Tag) {
    $release = Invoke-CheckedReleaseRequest api "repos/$repository/releases/tags/$Tag" | ConvertFrom-Json
    if ($release.draft -or $release.tag_name -cne $Tag -or
        [bool]$release.prerelease -ne ($Tag -ceq $archive)) { throw "Invalid release flags for $Tag" }
    $identity = @($release.id)
    foreach ($name in 'LANMinecraft.exe','update.json') {
        $assets = @($release.assets | Where-Object name -IEQ $name)
        if ($assets.Count -ne 1 -or $assets[0].state -cne 'uploaded' -or
            $assets[0].name -cne $name -or $assets[0].digest -cnotmatch '^sha256:[0-9a-f]{64}$' -or
            $assets[0].size -lt 1 -or $assets[0].size -gt 128MB) {
            throw "Missing, ambiguous or invalid asset $Tag/$name"
        }
        $identity += @($assets[0].id, $assets[0].digest, $assets[0].size)
    }
    return $identity -join '|'
}

function Assert-LatestTag {
    $actual = Invoke-CheckedReleaseRequest api "repos/$repository/releases/latest" --jq '.tag_name'
    if ($actual -cne 'latest') { throw 'GitHub Latest is not pointing to the launcher channel' }
}

function Get-VerifiedPair([string] $Tag, [hashtable] $Expected) {
    $identity = Get-ReleaseIdentity $Tag
    $target = Join-Path $scratch $Tag
    [void][IO.Directory]::CreateDirectory($target)
    foreach ($name in 'LANMinecraft.exe','update.json') {
        $pin = $Expected[$name]
        if (!$identity.Contains("|sha256:$($pin.digest)|$($pin.length)")) {
            throw "Digest did not match expected $Tag/$name"
        }
        [void](Invoke-CheckedReleaseRequest release download $Tag --repo $repository --pattern $name --dir $target --clobber)
        $file = Join-Path $target $name
        if ((Get-Item -LiteralPath $file).Length -ne $pin.length -or
            (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $pin.digest) {
            throw "Downloaded bytes differ for $Tag/$name"
        }
    }
    if ($identity -cne (Get-ReleaseIdentity $Tag)) { throw "Assets changed during verification of $Tag" }
    return $target
}

function Assert-Archived558 {
    $tagCommit = Invoke-CheckedReleaseRequest api "repos/$repository/git/ref/tags/$archive" --jq '.object.sha'
    if ($tagCommit -cne $reference) { throw 'Unexpected recovery tag commit' }
    [void](Get-VerifiedPair $archive $expected558)
    Assert-LatestTag
}

if ($Mode -in 'Preserve','RecoverOwned','BeforePublish','AfterPublish') {
    if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
        $env:GITHUB_EVENT_NAME -cne 'push' -or $env:GITHUB_REF -cne 'refs/heads/main' -or
        $env:GITHUB_REPOSITORY -cne $repository -or $env:GITHUB_JOB -cne 'publish' -or
        $env:GITHUB_WORKFLOW_REF -cne "$repository/.github/workflows/release.yml@refs/heads/main" -or
        $env:GITHUB_SHA -cnotmatch '^[0-9a-f]{40}$' -or [int]$env:RELEASE_NUMBER -le 558) {
        throw 'Only the authorized main release job may run this operation'
    }
    # A moved main must not prevent rollback of our own interrupted upload.
    if ($Mode -ne 'RecoverOwned') { Assert-MainHead }
}

$root = Join-Path $workspace 'artifacts/agent-runs'
$scratch = Join-Path $root ('recovery-558-' + [guid]::NewGuid().ToString('N'))
[void](New-Item -ItemType Directory -Path $scratch)
try {
    @{
        owner = 'LANMinecraft release verification'
        purpose = 'Byte verification of two GitHub release assets'
        createdAt = [DateTimeOffset]::UtcNow
        deleteBy = [DateTimeOffset]::UtcNow.AddHours(1)
        expectedSizeGiB = 0.3
        requiredResults = @('Release hashes in job log')
    } | ConvertTo-Json | Set-Content -LiteralPath "$scratch/RUN.json" -Encoding UTF8
    Assert-LatestTag
    if ($Mode -eq 'RecoverOwned') {
        $lock = Get-PairAsset (Get-PairRelease $repository) $pairLockName
        if (!$lock) { return }
        Assert-Archived558
        Repair-OwnedReleasePair $repository $env:GITHUB_RUN_ID $env:GITHUB_RUN_ATTEMPT
        return
    }
    if ($Mode -eq 'Archive') {
        Assert-Archived558
        return
    }
    if ($Mode -eq 'Preserve' -and (Get-PairAsset (Get-PairRelease $repository) $pairLockName)) {
        Assert-Archived558
        Repair-PendingReleasePair $repository
    }
    $initial = Get-ReleaseIdentity 'latest'
    if ($Mode -eq 'BeforePublish' -and $initial -cne $PreviousIdentity) {
        throw 'Latest changed since backup validation'
    }
    $tags = @(Invoke-CheckedReleaseRequest api --paginate "repos/$repository/releases?per_page=100" --jq '.[].tag_name')
    if ($archive -cnotin $tags) {
        if ($Mode -notin @('Inspect','Preserve')) { throw 'The recovery release disappeared' }
        $source = Get-VerifiedPair 'latest' $expected558
        $refs = @(Invoke-CheckedReleaseRequest api "repos/$repository/git/matching-refs/tags/$archive" --jq '.[].ref')
        if ("refs/tags/$archive" -in $refs) { throw 'Recovery tag already exists without a matching public release' }
        if ($Mode -eq 'Inspect') {
            Write-Host 'Verified the original 558 files. No permanent archive exists. Read-only check complete.'
            return
        }
        Assert-MainHead
        if ((Get-ReleaseIdentity 'latest') -cne $initial) { throw 'Latest changed before backup' }
        # Never upload with --clobber to the recovery tag. An interrupted
        # creation leaves an unexpected tag/draft and blocks the next publish.
        $title = 'LANMinecraft 558 (recovery copy)'
        $notes = 'Recovery copy of the last managed launcher. Use offline until the update channel is repaired.'
        $binary = Join-Path $source 'LANMinecraft.exe'
        $pointer = Join-Path $source 'update.json'
        [void](Invoke-CheckedReleaseRequest release create $archive $binary $pointer --repo $repository --target $reference --prerelease --latest=false --title $title --notes $notes)
    }
    Assert-Archived558
    if ($Mode -in 'AfterPublish','ManualReadback') {
        $sourceFolder = if ($Mode -eq 'AfterPublish') { Join-Path $workspace 'artifacts' } else { $CandidateDirectory }
        $expected = @{}
        foreach ($name in 'LANMinecraft.exe','update.json') {
            $file = Join-Path $sourceFolder $name
            $expected[$name] = @{
                length = (Get-Item -LiteralPath $file).Length
                digest = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
            }
        }
        [void](Get-VerifiedPair 'latest' $expected)
    }
    if ((Get-ReleaseIdentity 'latest') -cne $initial) { throw 'Latest changed during backup verification' }
    if ($Mode -eq 'Preserve') {
        "latest-identity=$initial" | Out-File -FilePath $env:GITHUB_OUTPUT -Encoding utf8 -Append
    }
    if ($Mode -eq 'ManualCheck') { return $initial }
    Write-Host "Verified published recovery pair $archive ($reference)"
} finally {
    # Clean only the two generated file names in fresh per-invocation directories.
    foreach ($tag in 'latest',$archive) {
        $folder = Join-Path $scratch $tag
        if (!(Test-Path -LiteralPath $folder)) { continue }
        if ((Get-Item -LiteralPath $folder).Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
            throw 'Unexpected reparse point in release scratch'
        }
        foreach ($name in 'LANMinecraft.exe','update.json') {
            $file = Join-Path $folder $name
            if (Test-Path -LiteralPath $file -PathType Leaf) { Remove-Item -LiteralPath $file }
        }
        [IO.Directory]::Delete($folder, $false)
    }
    Remove-Item -LiteralPath "$scratch/RUN.json" -ErrorAction SilentlyContinue
    [IO.Directory]::Delete($scratch, $false)
}

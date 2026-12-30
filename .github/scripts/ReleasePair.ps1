# Shared by the hosted and local publishers. The caller dot-sources GhRetry.
# Every mutation names an immutable asset ID, except create-only uploads.
# The public marker contains only GitHub IDs, sizes, hashes and a random nonce.
$pairLockName = 'lanminecraft-pair-v1.json'
$pairNames = @('LANMinecraft.exe', 'update.json')

function Invoke-PairRequest {
    $result = Invoke-Gh @args
    if ($LASTEXITCODE -ne 0) { throw 'Release pair request failed. Remote state must be re-read.' }
    return $result
}

function Get-PairRelease([string]$Repo) {
    $r = Invoke-PairRequest api "repos/$Repo/releases/tags/latest" | ConvertFrom-Json
    if ($r.tag_name -cne 'latest' -or $r.draft -or $r.prerelease -or [long]$r.id -lt 1) {
        throw 'Invalid latest release channel'
    }
    return $r
}

function Get-PairAsset($Release, [string]$Name) {
    $found = @($Release.assets | Where-Object name -ieq $Name)
    if (!$found.Count) { return $null }
    if ($found.Count -ne 1 -or $found[0].name -cne $Name -or [long]$found[0].id -lt 1) {
        throw "Ambiguous release asset $Name"
    }
    return $found[0]
}

function Assert-PairAsset($Asset, $Pin) {
    if (!$Asset -or $Asset.state -cne 'uploaded' -or $Asset.digest -cnotmatch '^sha256:[a-f0-9]{64}$' -or
        [long]$Asset.size -lt 1 -or [long]$Asset.size -gt 128MB -or
        ($Pin -and ($Asset.digest -cne $Pin.digest -or $Asset.size -ne $Pin.size -or
          ($Pin.id -and $Asset.id -ne $Pin.id)))) { throw 'Unexpected release asset identity' }
}

function Get-PairIdentity($Release) {
    $ids = @($Release.id)
    foreach ($name in $pairNames) {
        $asset = Get-PairAsset $Release $name
        Assert-PairAsset $asset $null
        $ids += @($asset.id, $asset.digest, $asset.size)
    }
    return $ids -join '|'
}

function Read-PairJson([string]$Repo, $Asset) {
    Assert-PairAsset $Asset $null
    if ($Asset.size -gt 1MB) { throw 'Oversized release metadata' }
    return Invoke-PairRequest api "repos/$Repo/releases/assets/$($Asset.id)" -H 'Accept: application/octet-stream' | ConvertFrom-Json
}

function Assert-PairManifest([string]$Repo, $Release) {
    $binary = Get-PairAsset $Release $pairNames[0]
    Assert-PairAsset $binary $null
    $pointer = Read-PairJson $Repo (Get-PairAsset $Release $pairNames[1])
    if ($pointer.schemaVersion -ne 2 -or $pointer.assetName -cne $pairNames[0] -or
        [int]$pointer.releaseNumber -lt 1 -or $pointer.commitSha -notmatch '^[0-9a-f]{40}$' -or
        $binary.digest -ine "sha256:$($pointer.sha256)" -or $binary.size -ne $pointer.sizeBytes) {
        throw 'Release manifest and executable disagree'
    }
}

function Get-OwnedPair([string]$Repo, $Tx, [long]$Owner) {
    $r = Get-PairRelease $Repo
    $lock = Get-PairAsset $r $pairLockName
    if ($r.id -ne $Tx.releaseId -or !$lock -or $lock.id -ne $Owner) {
        throw 'Release or publication marker changed'
    }
    return $r
}

function Rename-PairAsset([string]$Repo, $Asset, [string]$Name) {
    $moved = Invoke-PairRequest api --method PATCH "repos/$Repo/releases/assets/$($Asset.id)" -f "name=$Name" | ConvertFrom-Json
    Assert-PairAsset $moved $Asset
    if ($moved.name -cne $Name) { throw "Asset rename to $Name was not acknowledged" }
}

function Resolve-ReleasePair([string]$Repo, $Tx, [long]$Owner) {
    # Commit point is the new pointer, including when its PATCH response was lost.
    # Validate both positions before moving either. Never overwrite a third party.
    if ($Tx.schema -ne 1 -or $Tx.nonce -cnotmatch '^[a-f0-9]{32}$' -or
        @($Tx.before).Count -ne 2 -or @($Tx.after).Count -ne 2) { throw 'Invalid release marker' }
    $r = Get-OwnedPair $Repo $Tx $Owner
    $prefix = "lm-$($Tx.nonce)"
    $committed = $true
    foreach ($i in 0, 1) {
        $prior = $Tx.before[$i]
        $next = $Tx.after[$i]
        if ([long]$prior.id -lt 1 -or $prior.digest -cnotmatch '^sha256:[a-f0-9]{64}$' -or
            $next.digest -cnotmatch '^sha256:[a-f0-9]{64}$') { throw 'Invalid pinned release identities' }
        $live = Get-PairAsset $r $pairNames[$i]
        $backup = Get-PairAsset $r "$prefix-old-$i"
        $staged = Get-PairAsset $r "$prefix-new-$i-$($pairNames[$i])"
        if ($backup) { Assert-PairAsset $backup $prior }
        if ($staged -and !($staged.state -ceq 'starter' -and $staged.size -eq 0 -and !$staged.digest)) {
            Assert-PairAsset $staged $next
        }
        if (!$live -or $live.id -eq $prior.id) {
            if ($live) { Assert-PairAsset $live $prior }
            $committed = $false
        } else {
            Assert-PairAsset $live $next
            if ($staged) { throw 'Conflicting staged and published assets' }
        }
    }
    if (!$committed) {
        foreach ($i in 0, 1) {
            $prior = $Tx.before[$i]
            $live = Get-PairAsset $r $pairNames[$i]
            if ($live -and $live.id -eq $prior.id) { continue }
            Assert-PairAsset (Get-PairAsset $r "$prefix-old-$i") $prior
        }
        foreach ($i in 1, 0) {
            $prior = $Tx.before[$i]
            $live = Get-PairAsset $r $pairNames[$i]
            if ($live -and $live.id -eq $prior.id) { continue }
            if ($live) { Rename-PairAsset $Repo $live "$prefix-new-$i-$($pairNames[$i])" }
            Rename-PairAsset $Repo (Get-PairAsset $r "$prefix-old-$i") $pairNames[$i]
        }
    }
    $r = Get-OwnedPair $Repo $Tx $Owner
    $desired = if ($committed) { $Tx.after } else { $Tx.before }
    foreach ($i in 0, 1) { Assert-PairAsset (Get-PairAsset $r $pairNames[$i]) $desired[$i] }
    Assert-PairManifest $Repo $r
    foreach ($i in 0, 1) {
        $discard = if ($committed) { "$prefix-old-$i" } else { "$prefix-new-$i-$($pairNames[$i])" }
        $pin = if ($committed) { $Tx.before[$i] } else { $Tx.after[$i] }
        $asset = Get-PairAsset $r $discard
        if ($asset) {
            # A rejected upload may leave an empty starter under our exact
            # nonce. It can never be moved into the public pair.
            if ($committed -or $asset.state -cne 'starter' -or $asset.size -ne 0 -or $asset.digest) {
                Assert-PairAsset $asset $pin
            }
            if ((Get-PairIdentity (Get-OwnedPair $Repo $Tx $Owner)) -cne (Get-PairIdentity $r)) {
                throw 'Live pair changed before backup cleanup'
            }
            [void](Invoke-PairRequest api --method DELETE "repos/$Repo/releases/assets/$($asset.id)")
        }
    }
    $clean = Get-OwnedPair $Repo $Tx $Owner
    if ((Get-PairIdentity $clean) -cne (Get-PairIdentity $r) -or
        @($clean.assets | Where-Object name -like "$prefix-*").Count) {
        throw 'Release changed during cleanup'
    }
    [void](Invoke-PairRequest api --method DELETE "repos/$Repo/releases/assets/$Owner")
    return $committed
}

function Repair-OwnedReleasePair([string]$Repo, [string]$RunId, [string]$Attempt) {
    $lock = Get-PairAsset (Get-PairRelease $Repo) $pairLockName
    if (!$lock) { return }
    $tx = Read-PairJson $Repo $lock
    if (!$RunId -or !$Attempt -or $tx.hostedRun -ne $RunId -or $tx.attempt -ne $Attempt) {
        throw 'Cannot recover another publication attempt'
    }
    $committed = Resolve-ReleasePair $Repo $tx $lock.id
    Write-Host "Reconciled this hosted attempt. Candidate committed: $committed"
}

function Repair-PendingReleasePair([string]$Repo) {
    $r = Get-PairRelease $Repo
    $lock = Get-PairAsset $r $pairLockName
    if (!$lock) { return }
    if ($lock.state -ceq 'starter' -and $lock.size -eq 0 -and !$lock.digest -and
        $lock.created_at -and [DateTimeOffset]$lock.created_at -lt [DateTimeOffset]::UtcNow.AddMinutes(-30)) {
        Assert-PairManifest $Repo $r
        [void](Invoke-PairRequest api --method DELETE "repos/$Repo/releases/assets/$($lock.id)")
        return
    }
    $tx = Read-PairJson $Repo $lock
    # The workflow has one non-cancelling concurrency group. A later hosted
    # attempt may recover a cancelled hosted run. Local publishers have no
    # such serialization, so leave their fresh transactions alone.
    $serialized = $env:GITHUB_ACTIONS -ceq 'true' -and $env:GITHUB_JOB -ceq 'publish' -and
        $env:GITHUB_REPOSITORY -ceq $Repo -and $env:GITHUB_WORKFLOW_REF -ceq "$Repo/.github/workflows/release.yml@refs/heads/main" -and
        $tx.hostedRun -match '^[1-9][0-9]*$' -and
        ($tx.hostedRun -ne $env:GITHUB_RUN_ID -or [long]$tx.attempt -lt [long]$env:GITHUB_RUN_ATTEMPT)
    if (!$serialized -and (!$lock.created_at -or [DateTimeOffset]$lock.created_at -gt [DateTimeOffset]::UtcNow.AddMinutes(-30))) {
        throw 'An active publisher owns latest. Its files have not been changed.'
    }
    $committed = Resolve-ReleasePair $Repo $tx $lock.id
    Write-Host "Recovered interrupted publication. Candidate committed: $committed"
}

function Publish-ReleasePair([string]$Repo, [string]$ExpectedIdentity, [string]$Source) {
    $r = Get-PairRelease $Repo
    if ((Get-PairIdentity $r) -cne $ExpectedIdentity -or (Get-PairAsset $r $pairLockName)) {
        throw 'Latest changed before staging or another publisher is active'
    }
    Assert-PairManifest $Repo $r
    $nonce = [guid]::NewGuid().ToString('N')
    $prefix = "lm-$nonce"
    $scratchRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../artifacts/agent-runs'))
    foreach ($dir in (Split-Path $scratchRoot -Parent), $scratchRoot) {
        if (([IO.Directory]::CreateDirectory($dir)).Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
            throw 'Unexpected release staging directory'
        }
    }
    $scratch = Join-Path $scratchRoot "release-$nonce"
    $files = @('RUN.json', $pairLockName, "$prefix-new-0-LANMinecraft.exe", "$prefix-new-1-update.json")
    [void][IO.Directory]::CreateDirectory($scratch)
    try {
        @{
            owner = 'Publish-ReleasePair'; purpose = 'Stage immutable release pair'
            createdAt = [DateTimeOffset]::UtcNow; deleteBy = [DateTimeOffset]::UtcNow.AddHours(1)
            expectedSizeGiB = 0.13; requiredResults = @('Release identity in job log')
        } | ConvertTo-Json | Set-Content -LiteralPath "$scratch/RUN.json" -Encoding utf8
        $tx = [ordered]@{schema = 1; nonce = $nonce; releaseId = $r.id; before = @(); after = @()}
        if ($env:GITHUB_ACTIONS -ceq 'true' -and $env:GITHUB_JOB -ceq 'publish') {
            $tx.hostedRun = $env:GITHUB_RUN_ID
            $tx.attempt = $env:GITHUB_RUN_ATTEMPT
        }
        foreach ($i in 0, 1) {
            $old = Get-PairAsset $r $pairNames[$i]
            $tx.before += @{id = $old.id; digest = $old.digest; size = $old.size}
            $copy = Join-Path $scratch "$prefix-new-$i-$($pairNames[$i])"
            [IO.File]::Copy((Join-Path $Source $pairNames[$i]), $copy, $false)
            $tx.after += @{digest = 'sha256:' + (Get-FileHash -LiteralPath $copy).Hash.ToLowerInvariant()
                           size = (Get-Item -LiteralPath $copy).Length}
        }
        $path = Join-Path $scratch $pairLockName
        $tx | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $path -Encoding utf8
        $marker = @{digest = 'sha256:' + (Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
                    size = (Get-Item -LiteralPath $path).Length}
        [void](Invoke-PairRequest release upload latest $path --repo $Repo)
        $lock = Get-PairAsset (Get-PairRelease $Repo) $pairLockName
        Assert-PairAsset $lock $marker
        try {
            [void](Invoke-PairRequest release upload latest "$scratch/$($files[2])" "$scratch/$($files[3])" --repo $Repo)
            $r = Get-OwnedPair $Repo $tx $lock.id
            if ((Get-PairIdentity $r) -cne $ExpectedIdentity) { throw 'Latest changed during staging' }
            foreach ($i in 0, 1) {
                $candidate = Get-PairAsset $r "$prefix-new-$i-$($pairNames[$i])"
                Assert-PairAsset $candidate $tx.after[$i]
                $tx.after[$i].id = $candidate.id
            }
            foreach ($i in 0, 1) {
                Assert-PublicationHead
                if ($i -eq 1) {
                    $current = Get-OwnedPair $Repo $tx $lock.id
                    Assert-PairAsset (Get-PairAsset $current $pairNames[0]) $tx.after[0]
                    Assert-PairAsset (Get-PairAsset $current $pairNames[1]) $tx.before[1]
                    Assert-PairAsset (Get-PairAsset $current "$prefix-old-0") $tx.before[0]
                }
                Rename-PairAsset $Repo (Get-PairAsset $r $pairNames[$i]) "$prefix-old-$i"
                Rename-PairAsset $Repo (Get-PairAsset $r "$prefix-new-$i-$($pairNames[$i])") $pairNames[$i]
            }
        } catch {
            $reason = $_.Exception.Message
            if (!(Resolve-ReleasePair $Repo $tx $lock.id)) {
                throw "Previous release restored after interrupted publication. $reason"
            }
            Write-Warning "Both new names were verified after a lost response. $reason"
            return
        }
        if (!(Resolve-ReleasePair $Repo $tx $lock.id)) { throw 'Candidate did not become current' }
    } finally {
        if ((Get-Item -LiteralPath $scratch -Force).Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
            throw 'Unexpected publication scratch path'
        }
        foreach ($name in $files) {
            $path = Join-Path $scratch $name
            if (Test-Path -LiteralPath $path -PathType Leaf) { Remove-Item -LiteralPath $path -Force }
        }
        [IO.Directory]::Delete($scratch, $false)
    }
}

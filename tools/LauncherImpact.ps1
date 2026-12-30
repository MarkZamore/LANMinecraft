#requires -Version 7.2
# Only a verified Rust-only diff may omit the legacy runtime tests.
function Get-LauncherImpact {
    param([string]$BaseCommit, [switch]$WorkingTree)
    $full = {param($why) [pscustomobject]@{Full=$true; Reason=$why; Packages=@()}}
    Push-Location (Join-Path $PSScriptRoot '../Rust')
    try {
        if ($BaseCommit -cnotmatch '^[0-9a-fA-F]{40}$') {return & $full 'Missing baseline'}
        git merge-base --is-ancestor $BaseCommit HEAD 2>$null
        if ($LASTEXITCODE) {return & $full 'Unverified baseline'}
        $end = if (!$WorkingTree) {'HEAD'}
        $diff = @(git -c core.quotePath=true diff --no-renames --no-ext-diff --no-textconv --name-status $BaseCommit $end -- :/)
        if ($LASTEXITCODE) {return & $full 'Cannot read changes'}
        if ($WorkingTree) {
            $extra = @(git -C .. ls-files --others --exclude-standard)
            if ($LASTEXITCODE) {return & $full 'Cannot read new files'}
            foreach ($p in $extra) {$diff += "A" + [char]9 + $p}
        }
        $dirs = @()
        foreach ($row in $diff) {
            if ($row -cmatch '^[AM]\t(Program/Changelog\.md|Program/Docs/[\w./-]+\.md|AGENTS\.md)$') {continue}
            if ($row -cnotmatch '^[AM]\tRust/crates/([a-z0-9_-]+)/src/[\w./-]+\.rs$') {
                return & $full "Shared, renamed or unknown path: $row"
            }
            $dirs += $Matches[1]
        }
        if (!$dirs) {return & $full 'No verified source changes'}
        $meta = cargo metadata --format-version 1 --no-deps --locked --offline | ConvertFrom-Json
        if ($LASTEXITCODE -or !$meta.packages) {return & $full 'Missing package graph'}
        $names = @('lanminecraft','lm-bootstrap')
        foreach ($dir in ($dirs | Sort-Object -Unique)) {
            $file = (Resolve-Path -LiteralPath "crates/$dir/Cargo.toml" -ErrorAction Stop).Path
            $pkg = @($meta.packages | Where-Object manifest_path -eq $file)
            if ($pkg.Count -ne 1) {return & $full 'Unknown crate'}
            if ($pkg[0].name -notin $names) {$names += $pkg[0].name}
        }
        # Follow reverse dependencies, including build and test dependencies.
        do {
            $count = $names.Count
            foreach ($pkg in $meta.packages) {
                if ($pkg.name -in $names) {continue}
                foreach ($dep in $pkg.dependencies) {
                    if ($dep.path -and $dep.name -in $names) {$names += $pkg.name; break}
                }
            }
        } while ($count -ne $names.Count)
        [pscustomobject]@{Full=$false; Reason='Rust source only'; Packages=$names}
    } catch {& $full $_.Exception.Message}
    finally {Pop-Location}
}

function Get-PublishedLauncherCommit {
    try {
        . "$PSScriptRoot/../.github/scripts/GhRetry.ps1"
        $manifest = Invoke-Gh release download latest --repo MarkZamore/LANMinecraft --pattern update.json --output -
        $json = ($manifest -join "`n") | ConvertFrom-Json
        if ($LASTEXITCODE -or $json.schemaVersion -ne 2 -or $json.assetName -cne 'LANMinecraft.exe' -or
            $json.releaseNumber -lt 1 -or $json.sizeBytes -le 0 -or $json.sha256 -notmatch '^[a-fA-F0-9]{64}$') {return ''}
        return [string]$json.commitSha
    } catch {return ''}
}

#requires -Version 7.2
# Replay Git diffs only. Never execute historical code from the repository.
param([switch]$Benchmark,[string]$TaskName='rust-migration')
$ErrorActionPreference='Stop'
. "$PSScriptRoot/LauncherImpact.ps1"
$previous='782dca1'
$cases=[ordered]@{
    '442e65a'='Rust package dependencies'
    '982bc31'='Full'
    '81826aa'='Full'
    '36ec452'='Focused: desktop, library, paint'
    'a15aede'='Focused: paint'
    'd56875a'='Rust package dependencies'
    'b7ce922'='Focused: java, reports'
    '83be3fa'='Full'
    'c9619e3'='Component contracts and Rust dependencies'
}
Push-Location (Split-Path $PSScriptRoot)
try {
    $release=560
    foreach ($hash in $cases.Keys) {
        $release++
        $base=git rev-parse --verify "$previous^{commit}"
        $head=git rev-parse --verify "$hash^{commit}"
        if (!$base -or !$head) {throw 'History checks require a complete checkout'}
        $plan=Get-LauncherImpact -BaseCommit $base -HeadCommit $head
        $result=if ($plan.Full) {'Full'} else {$plan.Reason}
        if ($result -cne $cases[$hash]) {throw "$release unexpected impact: $result / $($plan.Reason)"}
        if ($release -in 568,569 -and !$plan.Components) {throw "Missing component tests for $release"}
        if (!$plan.Full) {
            $changed=git diff --no-renames --name-only $base $head -- Rust/crates
            if ($LASTEXITCODE -or !$changed) {throw "Missing diff for $release"}
            foreach ($path in $changed) {
                if ($path -notmatch '^Rust/crates/([^/]+)/') {throw $path}
                $pkg=if ($Matches[1] -eq 'launcher') {'lanminecraft'} else {"lm-$($Matches[1])"}
                if ($pkg -notin $plan.Packages -or $plan.Filters.ContainsKey($pkg)) {throw "Incomplete direct coverage for $path"}
            }
        }
        if ($plan.Updater -ne ($result -notlike 'Focused:*')) {throw "Unsafe updater decision for $release"}
        Write-Host "$release $hash $result $($plan.Packages)"
        $previous=$hash
    }
} finally {Pop-Location}

# An explicit, non-publishing replay on a checkout with identical build inputs.
# The release path never overrides its baseline with a historical revision.
if ($Benchmark) {
    Push-Location "$PSScriptRoot/../Rust"
    try {
        $history = @(git log --first-parent --format=%H -2 -- ../Program/Changelog.md)
        if ($history.Count -ne 2) {throw 'Missing release history'}
        git diff --quiet $history[0] -- . ../.cargo ../Program ../Program.Tests/Fixtures ../tools/desktop-components.lock.json ':(exclude)crates/bootstrap/tests/Test-UpdateMigration.ps1' ':(exclude)../Program/Docs'
        if ($LASTEXITCODE) {throw 'Run the benchmark on the same launcher sources as the latest release'}
        $old=Get-LauncherImpact -BaseCommit $history[1] -HeadCommit $history[0] -PackageOnly
        $new=Get-LauncherImpact -BaseCommit $history[1] -HeadCommit $history[0]
        foreach ($mode in 'packages','focused') {
            $plan=if ($mode -eq 'packages') {$old} else {$new}
            $timer=[Diagnostics.Stopwatch]::StartNew()
            Invoke-LauncherRustTests -Plan $plan
            if ($plan.Updater) {
                Invoke-CargoChecked test --locked -p lm-bootstrap --lib
                Invoke-CargoChecked build --locked -p lm-bootstrap --example update_probe --features self-update
                & ./crates/bootstrap/tests/Test-UpdateMigration.ps1 -TaskName $TaskName
            }
            Write-Host "Benchmark $mode $($history[0]) $($plan.Packages) $($timer.ElapsedMilliseconds) ms"
        }
    } finally {Pop-Location}
}

#requires -Version 7.2
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/LauncherImpact.ps1"

function Test-ImpactCase([string[]]$Rows,[string[]]$Expected,[string[]]$NewFiles=@(),[int]$Ancestor=0) {
    # Stub only Git records. Resolve real reverse dependencies from Cargo.
    function git {
        Set-Variable LASTEXITCODE -Scope 1 -Value 0
        if ($args -contains 'merge-base') {Set-Variable LASTEXITCODE -Scope 1 -Value $Ancestor}
        elseif ($args -contains 'diff') {$Rows}
        elseif ($args -contains 'ls-files') {$NewFiles}
        else {throw 'Unexpected Git command'}
    }
    $result = Get-LauncherImpact -BaseCommit ('a' * 40) -WorkingTree
    if (!$Expected) {
        if (!$result.Full) {throw "Expected full gate for $Rows"}
    } elseif ($result.Full -or (Compare-Object $Expected $result.Packages)) {
        throw "Incorrect selection for $Rows. $($result | ConvertTo-Json -Compress)"
    }
}
$main = "M`tRust/crates/launcher/src/app.rs"
$core = @('lm-bootstrap','lanminecraft')
Test-ImpactCase @($main, "M`tProgram/Changelog.md") $core
Test-ImpactCase @($main) ($core + 'lm-desktop') @('Rust/crates/desktop/src/new.rs')
Test-ImpactCase @("A`tRust/crates/packs/src/catalog.rs") ($core + @('lm-packs','lm-runtime','lm-desktop'))
Test-ImpactCase @() @()
Test-ImpactCase @($main) @() @() 1
foreach ($row in @("D`tRust/crates/launcher/src/old.rs","M`tRust/Cargo.lock","M`tRust/crates/packs/build.rs","M`t.github/workflows/release.yml","M`tProgram/App.xaml","M`tRust/crates/unknown/src/lib.rs")) {
    Test-ImpactCase @($main,$row) @()
}
if (!(Get-LauncherImpact -BaseCommit '').Full) {throw 'Missing baseline accepted'}
Test-ImpactCase @("M`tRust/crates/runtime/src/java.rs") @('lanminecraft','lm-runtime')
Test-ImpactCase @("M`tRust/crates/steam/src/reports.rs") @('lanminecraft','lm-steam','lm-desktop')
Test-ImpactCase @("M`tRust/crates/desktop/src/paint.rs") @('lanminecraft','lm-desktop')
Test-ImpactCase @("M`tRust/crates/launcher/src/app/library.rs") @('lanminecraft')
Test-ImpactCase @("M`tRust/crates/launcher/src/maintenance.rs") @('lanminecraft')
Test-ImpactCase @("M`tRust/crates/launcher/src/maintenance.rs","M`tRust/crates/bootstrap/src/update.rs") $core
Test-ImpactCase @("M`tRust/crates/launcher/src/app/library.rs","M`tRust/crates/desktop/src/unknown.rs") ($core+'lm-desktop')
Test-ImpactCase @("M`tRust/crates/launcher/src/maintenance.rs") @() @('tools/unknown.ps1')
$plan = @{Packages=@('changed','consumer'); Filters=@{consumer=@('keep')}}
$suites = @{changed=@('keep_direct','outer::also_direct'); consumer=@('keep','drop','also_direct')}
$skip = @(Get-LauncherTestExclusions -Plan $plan -Suites $suites)
if (($skip -join ' ') -cne '--skip drop') {throw 'Exclusion suppressed a direct or overlapping test'}
$suites.consumer=@('renamed')
if (@(Get-LauncherTestExclusions -Plan $plan -Suites $suites -WarningAction SilentlyContinue).Count) {throw 'Missing filter accepted'}
$suites.Remove('changed')
if (@(Get-LauncherTestExclusions -Plan $plan -Suites $suites -WarningAction SilentlyContinue).Count) {throw 'Missing suite accepted'}
Write-Host 'Launcher impact selection passed.'

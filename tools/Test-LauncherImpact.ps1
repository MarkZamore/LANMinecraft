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
Write-Host 'Launcher impact selection passed.'

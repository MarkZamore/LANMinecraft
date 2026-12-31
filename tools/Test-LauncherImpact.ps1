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
    if (!$result.Full -and [bool]$result.Components -ne [bool]($Rows -contains "M`ttools/components-test-lock.json")) {throw "Incorrect component coverage for $Rows"}
    if ($result.Reason -eq 'Network and Rust dependencies' -and $result.Updater) {throw 'Network-only diff requests updater'}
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
Test-ImpactCase @("M`tRust/crates/desktop/src/paint.rs","M`tProgram.Tests/TESTING.md","A`ttools/measure_hybrid.py") @('lanminecraft','lm-desktop')
Test-ImpactCase @("M`tRust/crates/launcher/src/net_probe.rs") @('lanminecraft')
Test-ImpactCase @("M`tRust/crates/desktop/src/scene/network.rs") @('lanminecraft','lm-desktop')
Test-ImpactCase @("M`ttools/components-test-lock.json","M`tRust/crates/desktop/src/paint.rs") @('lanminecraft','lm-bootstrap','lm-desktop','lm-runtime','lm-steam','lm-packs','lm-worlds')
Test-ImpactCase @("M`ttools/components-test-lock.json","M`tRust/Cargo.lock") @()
Test-ImpactCase @("M`tRust/crates/launcher/src/net_probe.rs","M`tRust/crates/bootstrap/src/update.rs") $core
Test-ImpactCase @() @()
Test-ImpactCase @($main) @() @() 1
foreach ($row in @("D`tRust/crates/launcher/src/old.rs","M`tRust/Cargo.lock","M`tRust/crates/packs/build.rs","M`t.github/workflows/release.yml","M`tProgram/App.xaml","M`tRust/crates/unknown/src/lib.rs")) {
    Test-ImpactCase @($main,$row) @()
}
if (!(Get-LauncherImpact -BaseCommit '').Full) {throw 'Missing baseline accepted'}
Test-ImpactCase @("M`tRust/crates/runtime/src/java.rs") @('lanminecraft','lm-runtime')
Test-ImpactCase @("M`tRust/crates/steam/src/reports.rs") @('lanminecraft','lm-steam','lm-desktop')
Test-ImpactCase @("M`tRust/crates/desktop/src/paint.rs") @('lanminecraft','lm-desktop')
Test-ImpactCase @("M`tRust/crates/launcher/src/app/library.rs") @('lanminecraft','lm-packs','lm-desktop')
Test-ImpactCase @("M`tRust/crates/launcher/src/maintenance.rs") @('lanminecraft')
Test-ImpactCase @("M`tRust/crates/launcher/src/maintenance.rs","M`tRust/crates/bootstrap/src/update.rs") $core
Test-ImpactCase @("M`tRust/crates/launcher/src/app/library.rs","M`tRust/crates/desktop/src/unknown.rs") ($core+'lm-desktop')
Test-ImpactCase @("M`tRust/crates/launcher/src/maintenance.rs") @() @('tools/unknown.ps1')
Test-ImpactCase @("M`tRust/crates/desktop/src/paint.rs","M`ttools/measure_hybrid.py","M`tProgram/App.xaml") @()
Test-ImpactCase @("M`tRust/crates/launcher/src/net_path.rs","M`ttools/measure_unknown.py") @()
Test-ImpactCase @("M`tRust/crates/launcher/src/net_probe.rs","D`ttools/components-test-lock.json") @()
$plan = @{Packages=@('changed','consumer'); Filters=@{consumer=@('keep')}}
$suites = @{changed=@('keep_direct','outer::also_direct'); consumer=@('keep','drop','also_direct')}
$skip = @(Get-LauncherTestExclusions -Plan $plan -Suites $suites)
if (($skip -join ' ') -cne '--skip drop') {throw 'Exclusion suppressed a direct or overlapping test'}
$suites.consumer=@('renamed')
if (@(Get-LauncherTestExclusions -Plan $plan -Suites $suites -WarningAction SilentlyContinue).Count) {throw 'Missing filter accepted'}
$suites.Remove('changed')
if (@(Get-LauncherTestExclusions -Plan $plan -Suites $suites -WarningAction SilentlyContinue).Count) {throw 'Missing suite accepted'}
function Test-MethodSelection {
    $before = @('impl Controller {','    pub fn send_report(&self) -> Result<()> {','        Ok(())','    }','}')
    function git {
        Set-Variable LASTEXITCODE -Scope 1 -Value 0
        if ($args[0] -ne 'show') {throw 'Expected a method comparison'}
        if ($args[1].StartsWith('old:')) {$before} else {$after}
    }
    $after = $before.Replace('Ok(())','return Ok(());')
    $argsForPlan = @{Files=@('Rust/crates/launcher/src/online.rs'); Base='old'; End='new'}
    $plan = Get-LauncherFocus @argsForPlan
    if (!$plan -or 'lm-steam' -notin $plan.Packages -or $plan.Filters.ContainsKey('lanminecraft')) {
        throw 'Missing report consumer or incomplete launcher tests'
    }
    $after += 'const OTHER: usize = 42;'
    if (Get-LauncherFocus @argsForPlan) {throw 'Unrelated edits were accepted as a method-only diff'}
    $after = $before.Replace('send_report(&self)','send_report(&mut self)')
    if (Get-LauncherFocus @argsForPlan) {throw 'Changed signature treated as method body'}
}
Test-MethodSelection
function Test-PipelinePrefix {
    $base='a'*40
    $sha='b'*40
    $ci="M`ttools/LauncherImpact.ps1"
    $source="M`tRust/crates/desktop/src/paint.rs"
    $prefix=@($ci)
    $result='success'
    $branch='main'
    function git {
        Set-Variable LASTEXITCODE -Scope 1 -Value 0
        if ($args -contains 'merge-base') {return}
        if ($args[0] -eq 'log') {return $sha}
        if ($args -contains 'diff') {
            if ($args -contains 'HEAD') {
                if ($args -contains $base) {$prefix}
                return $source
            }
            return $prefix
        }
        throw 'Unexpected Git command'
    }
    function gh {
        Set-Variable LASTEXITCODE -Scope 1 -Value 0
        @{workflow_runs=@(@{head_sha=$sha;head_branch=$branch;conclusion=$result;event='workflow_dispatch'
          head_repository=@{full_name='MarkZamore/LANMinecraft'}})} | ConvertTo-Json -Depth 5
    }
    $plan=Get-LauncherImpact -BaseCommit $base
    if ($plan.Reason -cne 'Focused: paint') {throw 'Independently verified CI affected a later paint-only update'}
    $result='failure'
    if (!(Get-LauncherImpact -BaseCommit $base).Full) {throw 'Failed CI accepted'}
    $result='success'
    $branch='other'
    if (!(Get-LauncherImpact -BaseCommit $base).Full) {throw 'Another branch accepted'}
    $branch='main'
    foreach ($row in @($source,"M`tRust/Cargo.lock","D`ttools/LauncherImpact.ps1","M`tProgram/Changelog.md")) {
        $prefix=@($ci,$row)
        if (!(Get-LauncherImpact -BaseCommit $base).Full) {throw "Unexpected prefix accepted: $row"}
    }
}
Test-PipelinePrefix
$policy="M`ttools/LauncherImpact.ps1"
if (!(Test-OnlyLauncherRules @($policy,"A`ttools/Test-LauncherComponents.ps1"))) {throw 'Rules-only diff not recognized'}
foreach ($row in @($main,"M`tProgram/Changelog.md","M`ttools/components-test-lock.json","D`ttools/Test-LauncherChanges.ps1","M`tRust/Cargo.lock","M`t.github/actions/cargo-cache/action.yml")) {
    if (Test-OnlyLauncherRules @($policy,$row)) {throw "Unrelated changes treated as rules only: $row"}
}
Write-Host 'Launcher impact selection passed.'

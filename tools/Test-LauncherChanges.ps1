#requires -Version 7.2
[CmdletBinding()]
param([switch]$Full, [switch]$PlanOnly, [switch]$RustTestsOnly,
      [string]$TaskName = 'launcher-changes', [switch]$Committed,
      [string]$BaseCommit, [switch]$Lint)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/LauncherImpact.ps1"
$root = Split-Path $PSScriptRoot
if ($TaskName -notmatch '^[a-zA-Z0-9_-]+$') {throw 'Invalid scratch name'}
. "$PSScriptRoot/LauncherCache.ps1"
if ($BaseCommit -and !$PlanOnly -and !$RustTestsOnly) {throw 'Local release checks require the published baseline'}
$base = if (!$Full) {if ($BaseCommit) {$BaseCommit} else {Get-PublishedLauncherCommit}}
$plan = Get-LauncherImpact -BaseCommit $base -WorkingTree:(!$RustTestsOnly -and !$Committed)
Write-Host "Baseline $base. $($plan.Reason). Packages: $($plan.Packages -join ', ')"
if ($PlanOnly) {return $plan}
if ($Committed -and !$RustTestsOnly) {
    $dirty = git -C $root status --porcelain --untracked-files=normal -- Rust Program Program.Tests .cargo tools/desktop-components.lock.json tools/Prepare-DesktopComponentTests.ps1 tools/Test-RustRelease.ps1 tools/LauncherImpact.ps1 tools/LauncherCache.ps1 tools/Test-LauncherChanges.ps1 tools/Test-LauncherComponents.ps1 tools/components-test-lock.json tools/Test-LauncherImpact.ps1 tools/Test-LauncherCache.ps1 .github
    if ($LASTEXITCODE -or $dirty) {throw "Release inputs differ from HEAD. Use the working-tree check or a clean checkout. $dirty"}
}
if ($plan.RulesOnly) {
    & "$PSScriptRoot/Test-LauncherImpact.ps1"
    & "$PSScriptRoot/Test-LauncherHistory.ps1"
    if ($plan.Components) {& "$PSScriptRoot/Test-LauncherComponents.ps1"}
    return
}
$build = $null
$oldTarget = $env:CARGO_TARGET_DIR
$oldCommit = $env:LANMINECRAFT_COMMIT
$oldJobs = $env:CARGO_BUILD_JOBS
$oldIncremental = $env:CARGO_PROFILE_TEST_INCREMENTAL
Push-Location "$root/Rust"
try {
    if (!$oldJobs) {$env:CARGO_BUILD_JOBS = Get-LauncherBuildJobs}
    if (!$RustTestsOnly) {
        $run = Join-Path $root "artifacts/agent-runs/$TaskName"
        if (!(Test-Path "$run/RUN.json")) {
            New-Item -ItemType Directory -Path $run -Force | Out-Null
            @{owner='Test-LauncherChanges'; purpose='Local launcher gate'; expectedSizeGiB=10
              createdAt=[DateTimeOffset]::UtcNow;deleteBy=[DateTimeOffset]::UtcNow.AddHours(4)
              requiredResults=@('Test summaries')} | ConvertTo-Json | Set-Content "$run/RUN.json"
        }
        # Incremental object files are local to this checkout. Release
        # remains optimized with fat LTO and one codegen unit.
        if (!$oldIncremental -and !$env:CI -and !$env:CARGO_INCREMENTAL) {
            $env:CARGO_PROFILE_TEST_INCREMENTAL = 'true'
        }
        Write-Host "Cargo jobs: $env:CARGO_BUILD_JOBS"
        $env:CARGO_TARGET_DIR = Get-LauncherCacheTarget -Root $root
        $env:LANMINECRAFT_COMMIT = git rev-parse HEAD
        & "$PSScriptRoot/Test-LauncherImpact.ps1"
        & "$PSScriptRoot/Test-LauncherCache.ps1"
        Invoke-CargoChecked fmt --all '--' --check
        if (!$oldJobs -and [int]$env:CARGO_BUILD_JOBS -ge 6 -and
            (Test-Path "$env:CARGO_TARGET_DIR/x86_64-pc-windows-msvc/release/deps" -PathType Container)) {
            $jobs=[int]$env:CARGO_BUILD_JOBS
            $background=[int][Math]::Floor($jobs/2)
            $build=Start-LauncherReleaseBuild -Root $root -Run $run -Jobs $background
            $env:CARGO_BUILD_JOBS=$jobs-$background
        }
    }
    [string[]]$packages = if ($plan.Full) {'--workspace'} else {foreach ($name in $plan.Packages) {'-p'; $name}}
    if (!$RustTestsOnly -or $Lint) {
        Invoke-CargoChecked clippy --locked @packages --all-targets --all-features '--' -D warnings
        python -B ../tools/rust_notices.py
        if ($LASTEXITCODE) {throw 'Notices failed'}
    }
    Invoke-LauncherRustTests -Plan $plan
    if ($plan.Full -or ('lanminecraft' -in $plan.Packages -and !$plan.Filters['lanminecraft'])) {
        Invoke-CargoChecked build --locked -p lanminecraft
        python -B ../tools/test_hybrid_transport.py "$env:CARGO_TARGET_DIR/x86_64-pc-windows-msvc/debug/LANMinecraft.exe"
        if ($LASTEXITCODE) {throw 'Hybrid transport tests failed'}
    }
    if ($RustTestsOnly -and $env:GITHUB_ACTIONS -eq 'true' -and $env:GITHUB_OUTPUT) {
        "updater=$($plan.Updater.ToString().ToLowerInvariant())" >> $env:GITHUB_OUTPUT
    }
    if (!$RustTestsOnly) {
        if ($plan.Updater) {
            Invoke-CargoChecked test --locked -p lm-bootstrap --lib
            Invoke-CargoChecked build --locked -p lm-bootstrap --example update_probe --features self-update
            & ./crates/bootstrap/tests/Test-UpdateMigration.ps1 -TaskName $TaskName -UseLauncherCache
        }
        if ($build) {Wait-LauncherReleaseBuild $build}
        else {Invoke-CargoChecked build --locked --release -p lanminecraft --features self-update}
        $exe = Join-Path $env:CARGO_TARGET_DIR 'x86_64-pc-windows-msvc/release/LANMinecraft.exe'
        $number = & ../Program/Get-ReleaseNumber.ps1
        & ../tools/Test-RustRelease.ps1 -ExecutablePath $exe -CommitSha $env:LANMINECRAFT_COMMIT -ReleaseNumber $number -ExpectUpdater
        if ($plan.Full) {
            Set-Location $root
            & ./Program.Tests/Test-Launcher.ps1 -Profile Release -ResultsDirectory "$run/trx"
        }
        if ($plan.Components) {
            Set-Location $root
            & ./tools/Test-LauncherComponents.ps1 -ResultsDirectory "$run/trx"
        }
    }
} finally {
    if ($build) {
        # Hold the cache lease even if a foreground check failed.
        $build.Process.WaitForExit()
        $build.Process.Dispose()
    }
    Pop-Location
    $env:CARGO_BUILD_JOBS = $oldJobs
    $env:CARGO_PROFILE_TEST_INCREMENTAL = $oldIncremental
    $env:CARGO_TARGET_DIR = $oldTarget
    $env:LANMINECRAFT_COMMIT = $oldCommit
    if (!$RustTestsOnly) {Close-LauncherCache}
}

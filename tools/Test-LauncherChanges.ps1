#requires -Version 7.2
[CmdletBinding()]
param([switch]$Full, [switch]$PlanOnly, [switch]$RustTestsOnly,
      [string]$TaskName = 'launcher-changes')
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/LauncherImpact.ps1"
$root = Split-Path $PSScriptRoot
if ($TaskName -notmatch '^[a-zA-Z0-9_-]+$') {throw 'Invalid scratch name'}
$base = if (!$Full) {Get-PublishedLauncherCommit}
$plan = Get-LauncherImpact -BaseCommit $base -WorkingTree:(!$RustTestsOnly)
Write-Host "Baseline $base. $($plan.Reason). Packages: $($plan.Packages -join ', ')"
if ($PlanOnly) {return $plan}
function Invoke-CargoChecked {
    & cargo @args
    if ($LASTEXITCODE) {throw "Cargo failed: $args"}
}
Push-Location "$root/Rust"
try {
    if (!$RustTestsOnly) {
        $run = Join-Path $root "artifacts/agent-runs/$TaskName"
        if (!(Test-Path "$run/RUN.json")) {
            New-Item -ItemType Directory -Path $run -Force | Out-Null
            @{owner='Test-LauncherChanges'; purpose='Local launcher gate'; expectedSizeGiB=10
              createdAt=[DateTimeOffset]::UtcNow;deleteBy=[DateTimeOffset]::UtcNow.AddHours(4)
              requiredResults=@('Test summaries')} | ConvertTo-Json | Set-Content "$run/RUN.json"
        }
        $env:CARGO_TARGET_DIR = "$run/target"
        $env:LANMINECRAFT_COMMIT = git rev-parse HEAD
        & "$PSScriptRoot/Test-LauncherImpact.ps1"
        Invoke-CargoChecked fmt --all '--' --check
        Invoke-CargoChecked clippy --locked --workspace --all-targets --all-features '--' -D warnings
        python -B ../tools/rust_notices.py
        if ($LASTEXITCODE) {throw 'Notices failed'}
    }
    if ($plan.Full) {
        Invoke-CargoChecked test --locked --workspace --all-features
    } else {
        $packages = foreach ($name in $plan.Packages) {'-p'; $name}
        Invoke-CargoChecked test --locked --all-features @packages
    }
    if (!$RustTestsOnly) {
        Invoke-CargoChecked test --locked -p lm-bootstrap --lib
        Invoke-CargoChecked build --locked -p lm-bootstrap --example update_probe --features self-update
        & ./crates/bootstrap/tests/Test-UpdateMigration.ps1 -TaskName $TaskName
        Invoke-CargoChecked build --locked --release -p lanminecraft --features self-update
        $exe = Join-Path $env:CARGO_TARGET_DIR 'x86_64-pc-windows-msvc/release/LANMinecraft.exe'
        $number = & ../Program/Get-ReleaseNumber.ps1
        & ../tools/Test-RustRelease.ps1 -ExecutablePath $exe -CommitSha $env:LANMINECRAFT_COMMIT -ReleaseNumber $number -ExpectUpdater
        if ($plan.Full) {
            Set-Location $root
            & ./Program.Tests/Test-Launcher.ps1 -Profile Release -ResultsDirectory "$run/trx"
        }
    }
} finally {Pop-Location}

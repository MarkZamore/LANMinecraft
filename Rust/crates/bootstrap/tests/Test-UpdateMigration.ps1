#requires -Version 7.4
# Only for an isolated Windows QA runner. Does not call the latest endpoint.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^[a-zA-Z0-9_-]+$')][string] $TaskName,
    [switch] $UseLauncherCache
)

$ErrorActionPreference = 'Stop'
$workspace = (Resolve-Path "$PSScriptRoot/../../../..").Path
$base = Join-Path $workspace "artifacts/agent-runs/$TaskName"
$probeBase = if ($UseLauncherCache) {Join-Path $workspace 'artifacts/agent-runs/launcher-cargo-cache'} else {$base}
$probe = Join-Path $probeBase 'target/x86_64-pc-windows-msvc/debug/examples/update_probe.exe'
$testRoot = Join-Path $base ('Переход QA ' + [guid]::NewGuid().ToString('N').Substring(0,8))

function Assert-OrdinaryPath([string] $Path) {
    $item = Get-Item -LiteralPath $Path -Force
    while ($null -ne $item) {
        if ($item.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) { throw "Reparse point $item" }
        $item = if ($item.PSIsContainer) { $item.Parent } else { $item.Directory }
    }
}

function Remove-UpdateSandbox {
    Assert-OrdinaryPath $testRoot
    $actual = (Resolve-Path -LiteralPath $testRoot).Path
    if ($actual -ne $testRoot -or !$actual.StartsWith("$base\") -or
        !$actual.StartsWith("$workspace\artifacts\agent-runs\")) { throw 'Unexpected test path' }
    $pending = [Collections.Generic.Stack[string]]::new()
    $pending.Push($actual)
    while ($pending.Count) {
        foreach ($item in Get-ChildItem -Force -LiteralPath $pending.Pop()) {
            if ($item.Name -eq '.git' -or $item.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
                throw "Refusing to remove $item"
            }
            if ($item.PSIsContainer) { $pending.Push($item.FullName) }
        }
    }
    Remove-Item -LiteralPath $actual -Recurse -Force
}

function Get-UpdateHash([string] $Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Wait-UpdateCondition([scriptblock] $Condition, [string] $Message) {
    for ($index = 0; $index -lt 150; $index++) {
        if (& $Condition) { return }
        Start-Sleep -Milliseconds 150
    }
    throw $Message
}

function Start-UpdateSubject([string] $Argument = '') {
    $options = @{
        FilePath = $launcher
        WorkingDirectory = $dir
        WindowStyle = 'Hidden'
        PassThru = $true
    }
    if ($Argument) { $options.ArgumentList = $Argument }
    $subject = Start-Process @options
    try {
        if (!$subject.WaitForExit(45000) -or $subject.ExitCode -ne 0) {
            throw "Process $launcher failed or timed out"
        }
    } finally {
        if (!$subject.HasExited -and $subject.Path -eq $launcher) { $subject.Kill(); $subject.WaitForExit() }
        $subject.Dispose()
    }
}

function Test-RustHandoff([string] $Mode) {
    $dir = Join-Path $testRoot $Mode
    $launcher = Join-Path $dir 'LANMinecraft.exe'
    $updates = Join-Path $dir 'Minecraft/Personal/Updates'
    $journal = Join-Path $updates 'rust-install.json'
    $result = Join-Path $dir 'result.txt'
    $null = New-Item -ItemType Directory -Path $dir
    Copy-Item -LiteralPath $probe -Destination $launcher
    Start-UpdateSubject "setup-$Mode"
    if ($Mode -eq 'install') {
        Wait-UpdateCondition {
            (Test-Path $journal) -and (Get-Content $journal -Raw | ConvertFrom-Json).phase -eq 'AwaitingLaunch'
        } 'Expected an unconfirmed installation'
        if ((Test-Path $result) -or (Get-UpdateHash "$updates/LANMinecraft.exe.bak") -ne $probeSha) {
            throw 'Unexpected restart or backup'
        }
        Start-UpdateSubject
    }
    Wait-UpdateCondition { Test-Path $result } "Missing result for $Mode"
    $actual = Get-Content -LiteralPath $result -Raw
    $reverted = $Mode -eq 'rollback'
    $expected = if ($reverted) { 'restored' } else { 'confirmed' }
    if ($actual -ne $expected -or (Test-Path $journal) -or
        (Test-Path "$updates/LANMinecraft.exe.bak") -or
        (Test-Path "$updates/failed-target.json") -ne $reverted -or
        ((Get-UpdateHash $launcher) -eq $probeSha) -ne $reverted) {
        throw "Unexpected handoff $Mode -> $actual"
    }
    "PASS Rust $Mode"
}

function Assert-UpdateBudget {
    # Another test or Cargo can retire a file during enumeration. Repeat
    # incomplete scans only. An over-budget scan always fails immediately.
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        $report = python "$workspace/tools/workspace_storage.py" --check
        if ($LASTEXITCODE -eq 0) { return }
        if ($LASTEXITCODE -ne 2 -or $attempt -eq 3) {
            throw "Storage check failed ($LASTEXITCODE): $report"
        }
        Start-Sleep -Milliseconds 500
    }
}
Assert-UpdateBudget
Assert-OrdinaryPath $base
if (!(Test-Path "$base/RUN.json" -PathType Leaf)) { throw 'A QA run with RUN.json is required' }
$null = New-Item -ItemType Directory -Path $testRoot
try {
    Assert-OrdinaryPath $probe
    $probeSha = Get-UpdateHash $probe
    "Testing update_probe $probeSha"
    foreach ($mode in @('install','restart','rollback')) { Test-RustHandoff $mode }
    # Let the short-lived rollback helper release its image mapping.
    Start-Sleep -Milliseconds 500
} finally {
    Remove-UpdateSandbox
    Assert-UpdateBudget
}

#requires -Version 7.4
# Only for an isolated Windows QA runner. Does not call the latest endpoint.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^[a-zA-Z0-9_-]+$')][string] $TaskName,
    [switch] $UseLauncherCache,
    [string] $Release558,
    [string[]] $PackageDirectories,
    [ValidateSet('Compact','Local','Chain')][string] $Desktop,
    [ValidatePattern('^[a-fA-F0-9]{64}$')][string] $Rebuilt550Sha
)

$ErrorActionPreference = 'Stop'
$workspace = (Resolve-Path "$PSScriptRoot/../../../..").Path
$base = Join-Path $workspace "artifacts/agent-runs/$TaskName"
$probeBase = if ($UseLauncherCache) {Join-Path $workspace 'artifacts/agent-runs/launcher-cargo-cache'} else {$base}
$probe = Join-Path $probeBase 'target/x86_64-pc-windows-msvc/debug/examples/update_probe.exe'
$legacySha = '169a48dc12274c3fcb29dd6d9d9e89c6feb6d7ccba11826979e9d9913e95b1c4'
$testRoot = Join-Path $base ('Переход QA ' + [guid]::NewGuid().ToString('N').Substring(0,8))
$timeData = '{"older":334455667788}'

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

function Initialize-LegacyComponents {
    $lock = Get-Content "$workspace/tools/desktop-components.lock.json" -Raw | ConvertFrom-Json
    foreach ($pin in $lock.components) {
        if ($Desktop -and $pin.kind -ne 'desktop-runtime') { continue }
        $package = [IO.Path]::GetFileName($pin.url)
        $source = $PackageDirectories | ForEach-Object { Join-Path $_ $package } |
            Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
        if (!$source -or (Get-UpdateHash $source) -ne $pin.sha256) { throw "Need pinned $package" }
        $to = Join-Path $dir ("Minecraft/Launcher/Bootstrap/" + $pin.kind)
        $null = New-Item -ItemType Directory -Path $to -Force
        Copy-Item -LiteralPath $source -Destination (Join-Path $to ($pin.sha256 + '.part'))
    }
}

function Set-LegacyFixture([string] $Slot, [string] $Mode) {
    $ready = Join-Path $updates $Slot
    if (Test-Path $ready) { throw "Unexpected state $ready" }
    if (Test-Path $result) { Remove-Item -LiteralPath $result }
    $null = New-Item -ItemType Directory -Path $ready
    Copy-Item -LiteralPath $legacyExecutable -Destination $launcher
    Copy-Item -LiteralPath $probe -Destination "$ready/LANMinecraft.exe"
    $manifest = [ordered]@{
        schemaVersion = 2
        commitSha = 'b' * 40
        releaseNumber = 559
        version = '559'
        publishedAtUtc = '2026-12-30T10:00:00Z'
        assetName = 'LANMinecraft.exe'
        sha256 = $probeSha
        sizeBytes = (Get-Item $probe).Length
    }
    [IO.File]::WriteAllText("$ready/update.json", ($manifest | ConvertTo-Json))
    [IO.File]::WriteAllText("$dir/scenario.txt", $Mode)
    if ((Get-UpdateHash $launcher) -ne $legacySha -or
        (Get-UpdateHash "$ready/LANMinecraft.exe") -ne $probeSha) { throw 'Unexpected file after staging' }
}

function Assert-LegacyHandoff([string] $Expected) {
    Wait-UpdateCondition { Test-Path $result } "No restart after $legacyNumber"
    Wait-UpdateCondition { !(Get-Process -Name LANMinecraft -ErrorAction SilentlyContinue) } 'Launcher still active'
    if ((Get-Content $result -Raw) -ne $Expected -or (Get-Content $timeFile -Raw) -cne $timeData -or
        (Get-UpdateHash $launcher) -ne $probeSha -or (Test-Path $journal) -or (Test-Path "$updates/Ready") -or
        (Test-Path "$updates/LANMinecraft.exe.bak")) { throw 'Unexpected state after replacement' }
    "PASS $legacyNumber $Expected"
}

# Run in another process so the original 558 installer can wait for the caller to exit.
function Start-LegacyInstallOnExit {
    $job = Start-Job -ArgumentList $dir -ScriptBlock {
        param($Root)
        $ErrorActionPreference = 'Stop'
        $dll = Get-ChildItem "$Root/Minecraft/Launcher/Bootstrap/app" -Filter 'LANMinecraft.dll' -File -Recurse |
            Select-Object -First 1
        if ((Get-FileHash $dll.FullName).Hash -ne '12C95A99774A32B86B987EB42DDB6CA5A425F3D472E1857C46BE10288C8D8C15') {
            throw 'Not the extracted 558 assembly'
        }
        $null = [Reflection.Assembly]::LoadFrom($dll.FullName)
        $paths = [Minecraft.AppPaths]::new($Root)
        $logger = [Minecraft.Logger]::new($paths.LogFile)
        $client = [Net.Http.HttpClient]::new()
        try {
            $service = [Minecraft.UpdateService]::new($paths,$logger,$client,$null,$null,"$Root/LANMinecraft.exe")
            $pending = $service.TryGetPreparedUpdate()
            if (!$pending) { throw 'Invalid Ready' }
            $service.StartInstall($pending, [Minecraft.UpdateInstallMode]::InstallOnExit)
        } finally { $client.Dispose() }
    }
    try {
        $null = Wait-Job $job -Timeout 20
        if ($job.State -eq 'Running') { throw 'Scheduling timed out' }
        Receive-Job $job
    } finally {
        Stop-Job $job
        Remove-Job $job
    }
}

function Test-LegacyHandoff {
    if ([Environment]::Version.Major -lt 10) { throw 'Use pwsh on .NET 10+ for InstallOnExit fixture' }
    if ((Get-Process -Name LANMinecraft -ErrorAction SilentlyContinue) -or
        [Threading.Mutex]::TryOpenExisting('Local\LANMinecraft.SingleInstance',[ref]$null)) {
        throw 'Use an isolated session without a running launcher'
    }
    if ((Get-UpdateHash $Release558) -ne $legacySha) { throw 'Incorrect 558 binary' }
    $dir = Join-Path $testRoot '558'
    $launcher = Join-Path $dir 'LANMinecraft.exe'
    $updates = Join-Path $dir 'Minecraft/Personal/Updates'
    $journal = Join-Path $updates 'install-journal.json'
    $result = Join-Path $dir 'result.txt'
    $timeFile = Join-Path $dir 'Minecraft/Personal/time.json'
    Initialize-LegacyComponents
    $null = New-Item -ItemType Directory -Path $updates
    [IO.File]::WriteAllText($timeFile,$timeData)
    Set-LegacyFixture 'Ready' 'legacy-restart'
    Start-UpdateSubject
    Assert-LegacyHandoff 'confirmed-558'

    # 558 deletes the backup before starting the target. A Rust crash on
    # first launch therefore remains unrecoverable by the original helper.
    Set-LegacyFixture '.previous-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' 'legacy-crash'
    Start-UpdateSubject
    Assert-LegacyHandoff 'exited-before-confirm'

    Set-LegacyFixture 'Ready' 'legacy-restart'
    $lease = [IO.File]::Open($launcher,'Open','Read','Read')
    try {
        Start-LegacyInstallOnExit
        Wait-UpdateCondition {
            try { (Get-Content $journal -Raw | ConvertFrom-Json).status -eq 'Failed' } catch { $false }
        } 'Expected failed replacement'
        if ((Get-UpdateHash $launcher) -ne $legacySha -or
            (Get-UpdateHash "$updates/Ready/LANMinecraft.exe") -ne $probeSha -or (Test-Path $result)) {
            throw 'Original or Ready lost during failed replacement'
        }
        'PASS 558 locked original and Ready preserved'
    } finally { $lease.Dispose() }

    Start-LegacyInstallOnExit
    Wait-UpdateCondition { !(Test-Path $journal) -and (Get-UpdateHash $launcher) -eq $probeSha } 'Retry failed'
    if ((Test-Path $result) -or (Test-Path "$updates/Ready")) { throw 'InstallOnExit restarted' }
    Start-UpdateSubject
    Assert-LegacyHandoff 'confirmed-558'
}

function Initialize-DesktopData {
    # Reuse the verified bootstrap payloads only, never personal files.
    $source = Join-Path $base 'Лаунчер Rust/Minecraft/Launcher/Bootstrap'
    $cache = Join-Path $dir 'Minecraft/Launcher/Bootstrap'
    $null = New-Item -ItemType Directory -Path $cache -Force
    foreach ($kind in 'assets','steam-native') {
        $from = Join-Path $source $kind
        Assert-OrdinaryPath $from
        if (Get-ChildItem -LiteralPath $from -Recurse -Force | Where-Object {
            $_.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)
        }) { throw 'Unexpected link in shared cache' }
        Copy-Item -LiteralPath $from -Destination $cache -Recurse
    }
    $settings = [ordered]@{
        schemaVersion = 12
        playerName = 'LauncherQA'
        previousPlayerName = 'PreviousQA'
        maxMemoryGb = 4
        memorySettingIsTheHeap = $true
        memoryIsGlobal = $true
        memoryByPack = @{}
        clientRelativePath = ''
        addedPackRelativePaths = @()
        hiddenPackRelativePaths = @()
        ll8LocalVisibilityMigrated = $true
        skinPath = ''
        selectedWorldRelativePath = ''
        unknownQaProperty = 558
    }
    $inputs = @{
        'Personal/settings.json' = ($settings | ConvertTo-Json -Compress)
        'Personal/time.json' = '{"All-the-Mods-10":334455667788}'
        'Personal/Instances/QA/options.txt' = "key_key.forward:key.keyboard.w"
        'Personal/Backups/QA.json' = '{"before":558}'
        'Packs/QA/resourcepacks/QA.txt' = 'private QA pack'
        'Worlds/QA/region/r.0.0.mca' = 'synthetic QA region'
    }
    foreach ($name in $inputs.Keys) {
        $target = Join-Path "$dir/Minecraft" $name
        [void][IO.Directory]::CreateDirectory((Split-Path $target -Parent))
        [IO.File]::WriteAllText($target,$inputs[$name])
        $proofs[$target] = Get-UpdateHash $target
    }
    foreach ($file in Get-ChildItem -LiteralPath $cache -Recurse -File) {
        $proofs[$file.FullName] = Get-UpdateHash $file.FullName
    }
}

function Invoke-DesktopReplacement([string] $Source) {
    Assert-OrdinaryPath $Source
    $sha = Get-UpdateHash $Source
    $file = Get-Item -LiteralPath $Source
    $version = $file.VersionInfo.ProductVersion
    if ($version -cnotmatch '^1\.0\.(\d+)\+([0-9a-f]{40})$') { throw 'Invalid QA PE identity' }
    $number = [int]$Matches[1]
    $commit = $Matches[2]
    $flags = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Source))
    if ($flags.Contains('/releases/download/latest/') -or
        $flags.Contains('--apply-rust-update') -ne ($Desktop -eq 'Chain')) {
        throw 'Requires a local-only subject. Refusing the online updater.'
    }
    if ($commit -eq ((Get-Item $launcher).VersionInfo.ProductVersion -split '\+')[-1]) {
        throw 'Replacement requires two different embedded commits'
    }
    $ready = Join-Path $updates 'Ready'
    if (!(Test-Path $ready)) { [void][IO.Directory]::CreateDirectory($ready) }
    if (Get-ChildItem -LiteralPath $ready -Force) { throw 'Unexpected ready pair' }
    Copy-Item -LiteralPath $Source -Destination "$ready/LANMinecraft.exe"
    $manifest = [ordered]@{
        schemaVersion = 2
        commitSha = $commit
        releaseNumber = $number
        version = [string]$number
        publishedAtUtc = [DateTime]::UtcNow.ToString('o')
        assetName = 'LANMinecraft.exe'
        sha256 = $sha
        sizeBytes = $file.Length
    }
    [IO.File]::WriteAllText("$ready/update.json", ($manifest | ConvertTo-Json))
    if ((Get-UpdateHash "$ready/LANMinecraft.exe") -ne $sha) { throw 'Ready checkpoint failed' }
    $child = $null
    try {
        Start-UpdateSubject
        for ($i = 0; $i -lt 220; $i++) {
            $child = Get-Process -Name LANMinecraft -ErrorAction SilentlyContinue |
                Where-Object { $_.Path -eq $launcher } | Select-Object -First 1
            if ($child -and $child.MainWindowTitle -ceq 'LANMinecraft') { break }
            Start-Sleep -Milliseconds 100
        }
        if (!$child -or $child.MainWindowTitle -cne 'LANMinecraft' -or (Get-UpdateHash $launcher) -ne $sha) {
            throw 'The candidate did not open the expected window'
        }
        # The GUI emits Ready after initialization and confirms the staged transaction.
        Start-Sleep -Milliseconds 2200
        foreach ($name in 'install-journal.json','rust-install.json','LANMinecraft.exe.bak',
            'Ready/LANMinecraft.exe','Ready/update.json','failed-target.json') {
            if (Test-Path -LiteralPath (Join-Path $updates $name)) { throw "Unexpected state $name" }
        }
        if (!$child.CloseMainWindow() -or !$child.WaitForExit(30000)) { throw 'No response to WM_CLOSE' }
        if ($null -ne $child.ExitCode -and $child.ExitCode -ne 0) { throw "Unexpected child exit $($child.ExitCode)" }
        if ((Get-UpdateHash $launcher) -ne $sha) { throw 'Unexpected rollback after window close' }
        $changed = @($proofs.Keys | Where-Object {
            !(Test-Path -LiteralPath $_ -PathType Leaf) -or (Get-UpdateHash $_) -ne $proofs[$_]
        })
        if ($changed.Count) { throw "Protected files changed during update $($changed -join ', ')" }
        "PASS desktop $version SHA $sha PID $($child.Id) protected $($proofs.Count)"
    } finally {
        if ($child -and !$child.HasExited -and $child.Path -eq $launcher) {
            $child.Kill()
            $child.WaitForExit()
        }
        if ($child) { $child.Dispose() }
    }
}

function Test-DesktopHandoff {
    if ((Get-Process -Name LANMinecraft -ErrorAction SilentlyContinue) -or
        [Threading.Mutex]::TryOpenExisting('Local\LANMinecraft.SingleInstance',[ref]$null)) {
        throw 'Close the other QA session before the desktop migration test'
    }
    $dir = Join-Path $testRoot "Игра $legacyNumber"
    $launcher = Join-Path $dir 'LANMinecraft.exe'
    $updates = Join-Path $dir 'Minecraft/Personal/Updates'
    $proofs = @{}
    Initialize-DesktopData
    Initialize-LegacyComponents
    Copy-Item -LiteralPath $legacyExecutable -Destination $launcher
    if ((Get-UpdateHash $launcher) -ne $legacySha) { throw 'Wrong reference launcher' }
    if ($Desktop -eq 'Compact') {
        Invoke-DesktopReplacement "$base/target/x86_64-pc-windows-msvc/compact/LANMinecraft.exe"
    } elseif ($Desktop -eq 'Local') {
        Invoke-DesktopReplacement "$base/target/x86_64-pc-windows-msvc/release/LANMinecraft.exe"
    } else {
        Invoke-DesktopReplacement "$base/qa-A/LANMinecraft.exe"
        Invoke-DesktopReplacement "$base/qa-B/LANMinecraft.exe"
    }
}

function Test-Direct550Handoff {
    if ((Get-Process -Name LANMinecraft -ErrorAction SilentlyContinue) -or
        [Threading.Mutex]::TryOpenExisting('Local\LANMinecraft.SingleInstance',[ref]$null)) {
        throw 'Use an isolated session without a running launcher'
    }
    $dir = Join-Path $testRoot 'Игра 550'
    $launcher = Join-Path $dir 'LANMinecraft.exe'
    $updates = Join-Path $dir 'Minecraft/Personal/Updates'
    $journal = Join-Path $updates 'install-journal.json'
    $result = Join-Path $dir 'result.txt'
    $timeFile = Join-Path $dir 'Minecraft/Personal/time.json'
    Initialize-LegacyComponents
    $null = New-Item -ItemType Directory -Path $updates
    [IO.File]::WriteAllText($timeFile,$timeData)
    Set-LegacyFixture 'Ready' 'legacy-restart'
    Start-UpdateSubject
    # The probe's existing acknowledgement is constant across C# versions.
    Assert-LegacyHandoff 'confirmed-558'
    'PASS direct 550 -> local manifest 559, SHA, restart, time.json'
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
$legacyNumber = 558
$legacyExecutable = "$base/reference/LANMinecraft.exe"
if ($Release558 -and !$Desktop) { $legacyExecutable = $Release558 }
if ($Rebuilt550Sha) {
    if ($Release558) { throw 'Test each old application separately' }
    $legacyNumber = 550
    $legacyExecutable = "$base/legacy550/published/LANMinecraft.exe"
    Assert-OrdinaryPath $legacyExecutable
    if ((Get-UpdateHash $legacyExecutable) -ne $Rebuilt550Sha -or
        (Get-Item $legacyExecutable).VersionInfo.ProductVersion -cne '1.0.550+55806b41d5472d6620b7b3449e6a00f7f9e6a47e') {
        throw 'Require a local publish of the exact release 550 commit'
    }
    $legacySha = $Rebuilt550Sha
}
$null = New-Item -ItemType Directory -Path $testRoot
try {
    if ($Desktop) {
        Test-DesktopHandoff
        return
    }
    Assert-OrdinaryPath $probe
    $probeSha = Get-UpdateHash $probe
    "Testing update_probe $probeSha"
    if ($Rebuilt550Sha) {
        Test-Direct550Handoff
        return
    }
    foreach ($mode in @('install','restart','rollback')) { Test-RustHandoff $mode }
    # Let the short-lived rollback helper release its image mapping.
    Start-Sleep -Milliseconds 500
    if ($Release558) { Test-LegacyHandoff }
} finally {
    Remove-UpdateSandbox
    Assert-UpdateBudget
}

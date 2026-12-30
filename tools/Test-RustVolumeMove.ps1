#Requires -Version 7.4
# Run only in a disposable GitHub-hosted Windows job. No mount, format,
# drive substitution, registry changes, account, game, update or real profile.
[CmdletBinding(DefaultParameterSetName='Run')]
param(
    [Parameter(Mandatory,ParameterSetName='Run')][string]$ExecutablePath,
    [Parameter(Mandatory,ParameterSetName='Run')][ValidatePattern('^[a-zA-Z0-9_-]+$')][string]$TaskName,
    [Parameter(Mandatory,ParameterSetName='Test')][switch]$SelfTest
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or ![Environment]::Is64BitProcess) { throw 'Use x64 PowerShell on Windows' }

# Pure lexical checks. Link checks in the live run are separate.
function Assert-VolumeChild([string]$Base, [string]$Path) {
    foreach ($p in @($Base,$Path)) {
        if ($p -notmatch '^[CD]:\\[^\\]' -or $p.Substring(3) -match '[:/*?"<>|\x00-\x1F]' -or
            $p -cne [IO.Path]::GetFullPath($p) -or $p -match '(?:[. ]|\\\.git)(?:\\|$)') {
            throw 'Non-canonical QA path'
        }
    }
    if (!$Path.StartsWith($Base+'\',[StringComparison]::OrdinalIgnoreCase)) {
        throw 'Outside registered QA directory'
    }
}

if ($SelfTest) {
    $base = 'D:\a\launcher\artifacts\agent-runs\rust-migration'
    Assert-VolumeChild $base "$base\Пример 1\Minecraft\Personal\settings.json"
    Assert-VolumeChild 'C:\LANMinecraft-QA-1' 'C:\LANMinecraft-QA-1\artifacts\agent-runs\test'
    $invalid = @($base,"$base-neighbour\a","$base\..\other","$base\A\..\B","$base\.git\config",
        "$base\x:stream","$base\A.\x","$base\A \x","$base/x",'C:\other\test','\\host\share\x',
        '\\?\D:\a\launcher','D:relative','relative')
    foreach ($path in $invalid) {
        $denied = $false
        try { Assert-VolumeChild $base $path } catch { $denied = $true }
        if (!$denied) { throw "Rejected-path test failed for $path" }
    }
    [pscustomobject]@{ mode='lexical'; valid=2; invalid=$invalid.Count; launcherStarted=$false; volumeAccess=$false }
    return
}

if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
    $env:RUNNER_OS -cne 'Windows' -or $env:GITHUB_RUN_ID -notmatch '^\d+$' -or
    !$env:GITHUB_WORKSPACE -or $env:ImageOS -notmatch '^win') {
    throw 'Disabled outside a disposable GitHub-hosted Windows runner'
}
function Assert-PlainVolumePath([string]$Path) {
    for ($p=$Path; $p; $p=[IO.Path]::GetDirectoryName($p)) {
        if ([IO.File]::GetAttributes($p) -band [IO.FileAttributes]::ReparsePoint) {
            throw "Reparse point at $p"
        }
    }
}
function Test-VolumeBudget {
    $usage = python "$PSScriptRoot/workspace_storage.py" --check | ConvertFrom-Json
    if ($LASTEXITCODE -or !$usage.complete -or !$usage.within_budget -or $usage.unique_gib -gt 49) {
        throw 'Cannot reserve 1 GiB for the volume test'
    }
}
$project = [IO.Path]::GetFullPath((Split-Path -Parent $PSScriptRoot))
if ($project -ine [IO.Path]::GetFullPath($env:GITHUB_WORKSPACE) -or $project -notmatch '^[CD]:\\') {
    throw 'Unexpected checkout path'
}
$run = Join-Path $project "artifacts\agent-runs\$TaskName"
$source = [IO.Path]::GetFullPath($ExecutablePath)
Assert-PlainVolumePath "$run\RUN.json"
Assert-VolumeChild $run $source
Assert-PlainVolumePath $source
if ($source -ine "$run\target\x86_64-pc-windows-msvc\release\LANMinecraft.exe") { throw 'Unexpected candidate' }
$drives = @(Get-Volume -DriveLetter C,D -ErrorAction SilentlyContinue |
    Where-Object { $_.DriveType -eq 'Fixed' -and $_.FileSystem -eq 'NTFS' -and $_.UniqueId -and $_.SizeRemaining -gt 1GB })
if ($drives.Count -ne 2 -or $drives[0].UniqueId -eq $drives[1].UniqueId) {
    Write-Output '::warning::SKIP volume move unverified. Two distinct fixed NTFS volumes C and D are unavailable.'
    return
}
Test-VolumeBudget
$release = & "$project/Program/Get-ReleaseNumber.ps1"
$pe = & "$PSScriptRoot/Test-RustRelease.ps1" -ExecutablePath $source -CommitSha $env:GITHUB_SHA -ReleaseNumber $release
if ($pe.SelfUpdate) { throw 'Only the non-updating local build is allowed' }

$nonce = [guid]::NewGuid().ToString('N')
$otherDrive = if ($project[0] -ieq 'C') { 'D' } else { 'C' }
# This exclusive, disposable project root contains only the second QA tree.
$mirror = "$otherDrive" + ":\LANMinecraft-QA-$nonce"
$mirrorRun = "$mirror\artifacts\agent-runs\$TaskName"
$first = "$run\volume-$nonce"
$second = "$mirrorRun\volume-$nonce"
$before = "$first\До переноса"
$after = "$second\Перенос на другой том"
$created = [Collections.Generic.List[string]]::new()
$owned = [Collections.Generic.List[string]]::new()
$maxStage = 500MB
$metadata = @{
    owner='GitHub-hosted Windows volume QA'; purpose='Synthetic portable profile on two distinct volumes'
    createdAt=[DateTimeOffset]::UtcNow; deleteBy=[DateTimeOffset]::UtcNow.AddHours(1)
    expectedSizeGiB=1; requiredResults=@('Run IDs, hashes and checks in job log'); nonce=$nonce
    runId=$env:GITHUB_RUN_ID
} | ConvertTo-Json

function New-VolumeDirectory([string]$Path) {
    Assert-PlainVolumePath ([IO.Path]::GetDirectoryName($Path))
    [void](New-Item -ItemType Directory -Path $Path -ErrorAction Stop)
    $created.Add($Path)
    Assert-PlainVolumePath $Path
}
function Get-VolumeContents([string]$Root) {
    if ($Root -notin @($before,$after) -or $Root -notin $owned) { throw 'Unregistered installation' }
    $parent = [IO.Path]::GetDirectoryName($Root)
    Assert-VolumeChild $parent $Root
    Assert-PlainVolumePath $Root
    Assert-PlainVolumePath "$parent\RUN.json"
    if ([IO.File]::ReadAllText("$parent\RUN.json") -cne $metadata) { throw 'QA ownership mismatch' }
    $queue = [Collections.Generic.Stack[string]]::new()
    $queue.Push($Root)
    while ($queue.Count) {
        foreach ($entry in Get-ChildItem -LiteralPath $queue.Pop() -Force) {
            Assert-VolumeChild $Root $entry.FullName
            if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Unsafe fixture entry' }
            if ($entry -is [IO.DirectoryInfo]) { $queue.Push($entry.FullName) }
            $entry
        }
    }
}
function Remove-VolumeInstallation([string]$Root) {
    if ($Root -notin $owned) { return }
    # Validate the entire owned tree before removal. No project root is recursively deleted.
    Get-VolumeContents $Root | Out-Null
    Remove-Item -LiteralPath $Root -Force -Recurse
    [void]$owned.Remove($Root)
}
function Get-VolumeSize([string]$Root) {
    [long]$bytes = 0
    foreach ($entry in Get-VolumeContents $Root) { if ($entry -is [IO.FileInfo]) { $bytes += $entry.Length } }
    if ($bytes -gt $maxStage) { throw 'QA installation exceeded 500 MiB' }
    return $bytes
}
function Invoke-VolumeLauncher([string]$Root) {
    $exe = Join-Path $Root 'LANMinecraft.exe'
    Assert-PlainVolumePath $exe
    if ((Get-FileHash -LiteralPath $exe).Hash -ine $pe.Sha256) { throw 'Wrong staged EXE' }
    $log = "$Root\Minecraft\Personal\Logs\logs.log"
    $proc = [Diagnostics.Process]::new()
    $proc.StartInfo.FileName = $exe
    $proc.StartInfo.WorkingDirectory = $Root
    $proc.StartInfo.UseShellExecute = $false
    $proc.StartInfo.CreateNoWindow = $true
    $started = $false
    try {
        $since = [DateTime]::UtcNow
        $started = $proc.Start()
        if (!$started) { throw 'Launcher start failed' }
        $timer = [Diagnostics.Stopwatch]::StartNew()
        $nextCheck = 5
        do {
            Start-Sleep -Milliseconds 300
            $proc.Refresh()
            if ($proc.HasExited) { throw "Premature launcher exit $($proc.ExitCode)" }
            if ($timer.Elapsed.TotalSeconds -gt 115) { throw 'No new rendered frame' }
            if ($timer.Elapsed.TotalSeconds -ge $nextCheck) {
                [void](Get-VolumeSize $Root)
                $nextCheck += 5
            }
            $ready = $false
            if ($proc.MainWindowHandle -ne [IntPtr]::Zero -and [IO.File]::Exists($log)) {
                Assert-PlainVolumePath $log
                # maintenance::prestart rotates the copied logs.log at startup.
                # A bootstrap dialog and a copied startup line must never count.
                try {
                    $ready = [IO.File]::GetLastWriteTimeUtc($log) -ge $since -and
                        [IO.File]::ReadAllText($log) -match 'Старт: .+кадр \d+'
                } catch [IO.IOException] { $ready = $false }
            }
        } until ($ready)
        if ($proc.MainModule.FileName -ine $exe -or !$proc.CloseMainWindow() -or
            !$proc.WaitForExit(25000) -or $proc.ExitCode -ne 0) { throw 'Launcher did not exit normally' }
        return $proc.Id
    } finally {
        if ($started -and !$proc.HasExited) { $proc.Kill(); $proc.WaitForExit() }
        $proc.Dispose()
    }
}

$fixture = [ordered]@{
    'Personal\time.json' = '{"All-the-Mods-10":9001}'
    'Packs\Мой клиент\launcher\controls-preset.txt' = 'key_jump:key.keyboard.space'
    'Personal\Instances\Мой клиент\options.txt' = 'key_jump:key.keyboard.space'
    'Packs\Скрытая сборка\launcher\controls-preset.txt' = 'key_jump:key.keyboard.k'
    'Worlds\Мой клиент\Мой мир\level.dat' = 'synthetic world sentinel'
}
$profile = @{
    schemaVersion=12; playerName='Игрок'; previousPlayerName='Old'; clientRelativePath='Мой клиент'
    maxMemoryGb=2; memoryIsGlobal=$true; memorySettingIsTheHeap=$true; addedPackRelativePaths=@()
    hiddenPackRelativePaths=@('Скрытая сборка'); selectedWorldRelativePath='Мой клиент\Мой мир'
    ll8LocalVisibilityMigrated=$true; futureField=@{ test=$nonce }
} | ConvertTo-Json -Depth 4

function Assert-VolumeProfile([string]$Root) {
    $mc = "$Root\Minecraft"
    $settings = "$mc\Personal\settings.json"
    Assert-PlainVolumePath $settings
    $saved = [IO.File]::ReadAllText($settings) | ConvertFrom-Json
    if ($saved.playerName -cne 'Игрок' -or $saved.clientRelativePath -cne 'Мой клиент' -or
        $saved.futureField.test -cne $nonce -or $saved.maxMemoryGb -ne 2 -or
        $saved.hiddenPackRelativePaths.Count -ne 1 -or $saved.hiddenPackRelativePaths[0] -cne 'Скрытая сборка' -or
        $saved.selectedWorldRelativePath -cne 'Мой клиент\Мой мир') { throw 'Profile fields changed' }
    foreach ($name in $fixture.Keys) {
        $path = "$mc\$name"
        Assert-PlainVolumePath $path
        $expected = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData(
            [Text.Encoding]::UTF8.GetBytes($fixture[$name])))
        if ((Get-FileHash -LiteralPath $path).Hash -ine $expected) { throw "Fixture changed: $name" }
    }
}

try {
    Assert-VolumeChild $run $first
    Assert-VolumeChild $mirror $second
    New-VolumeDirectory $first
    foreach ($dir in @($mirror,"$mirror\artifacts","$mirror\artifacts\agent-runs",$mirrorRun,$second)) {
        New-VolumeDirectory $dir
    }
    foreach ($dir in @($first,$second)) { [IO.File]::WriteAllText("$dir\RUN.json",$metadata) }
    foreach ($root in @($before,$after)) {
        [void](New-Item -ItemType Directory -Path $root -ErrorAction Stop)
        $owned.Add($root)
    }
    [IO.File]::Copy($source,"$before\LANMinecraft.exe",$false)
    foreach ($name in $fixture.Keys) {
        $path = "$before\Minecraft\$name"
        [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))
        [IO.File]::WriteAllText($path,$fixture[$name])
    }
    foreach ($name in @('Мой клиент','Скрытая сборка')) {
        [void][IO.Directory]::CreateDirectory("$before\Minecraft\Packs\$name\mods")
    }
    [IO.File]::WriteAllText("$before\Minecraft\Personal\settings.json",$profile)
    $firstPid = Invoke-VolumeLauncher $before
    $bytes = Get-VolumeSize $before
    Assert-VolumeProfile $before
    Test-VolumeBudget
    $count = 0
    foreach ($item in Get-VolumeContents $before) {
        $rel = [IO.Path]::GetRelativePath($before,$item.FullName)
        $destination = [IO.Path]::Combine($after,$rel)
        Assert-VolumeChild $after $destination
        if ($item -is [IO.DirectoryInfo]) {
            [void][IO.Directory]::CreateDirectory($destination)
        } else {
            Assert-PlainVolumePath ([IO.Path]::GetDirectoryName($destination))
            [IO.File]::Copy($item.FullName,$destination,$false)
            if ((Get-FileHash -LiteralPath $item.FullName).Hash -ine (Get-FileHash -LiteralPath $destination).Hash) {
                throw "Copy verification failed for $rel"
            }
            $count++
        }
    }
    if ((Get-VolumeSize $after) -ne $bytes) { throw 'Copy size mismatch' }
    Assert-VolumeProfile $after
    Remove-VolumeInstallation $before
    $secondPid = Invoke-VolumeLauncher $after
    [void](Get-VolumeSize $after)
    Assert-VolumeProfile $after
    if ([IO.Directory]::Exists($before)) { throw 'Old installation re-created' }
} finally {
    try { Remove-VolumeInstallation $after } finally { Remove-VolumeInstallation $before }
    for ($i=$created.Count-1; $i -ge 0; $i--) {
        $dir = $created[$i]
        Assert-PlainVolumePath $dir
        if ($dir -in @($first,$second) -and [IO.File]::Exists("$dir\RUN.json")) {
            Assert-PlainVolumePath "$dir\RUN.json"
            if ([IO.File]::ReadAllText("$dir\RUN.json") -cne $metadata) { throw 'Foreign metadata' }
            [IO.File]::Delete("$dir\RUN.json")
        }
        [IO.Directory]::Delete($dir,$false)
    }
    Test-VolumeBudget
}
[ordered]@{
    scenario='portable-volume-move'; status='PASS'; sha256=$pe.Sha256
    sourceDrive=$project.Substring(0,2); destinationDrive=$otherDrive+':'; projectRun=$env:GITHUB_RUN_ID
    firstPid=$firstPid; secondPid=$secondPid; filesVerified=$count; bytesCopied=$bytes
    settings=$true; time=$true; hiddenPack=$true; worldSentinel=$true; controls=$true; removed=$true
} | ConvertTo-Json -Compress

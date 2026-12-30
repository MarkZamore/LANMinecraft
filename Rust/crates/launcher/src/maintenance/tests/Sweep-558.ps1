# Test-only reference, invoked by mixed.rs. There is deliberately no path parameter.
param(
    [Parameter(Mandatory)][ValidatePattern('^[a-f0-9]{32}$')][string]$Lease,
    [Parameter(Mandatory)][ValidateSet('Prepare', 'Sweep', 'Unsupported')][string]$Mode
)
$ErrorActionPreference = 'Stop'
$project = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../../../../..'))
$root = Join-Path $project 'artifacts/agent-runs/rust-migration/mixed-qa'
$mc = Join-Path $root Minecraft
for ($dir = [IO.DirectoryInfo]::new($mc); $dir.Parent; $dir = $dir.Parent) {
    if (!$dir.Exists -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Invalid test directory' }
}
if ([IO.File]::ReadAllText((Join-Path $root '.mixed-owner')) -cne $Lease) { throw 'Wrong test lease' }
$dll = [IO.Path]::GetFullPath($env:LM_SWEEP_558)
if ((Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash -ne '12c95a99774a32b86b987eb42ddb6ca5a425f3d472e1857c46be10288c8d8c15') {
    throw 'Expected the exact published 558 assembly'
}
$assembly = [Reflection.Assembly]::LoadFrom($dll)
$flags = [Reflection.BindingFlags]'NonPublic, Static, Public'
$layout = $assembly.GetType('Minecraft.LauncherStorageLayout', $true)
$paths = [Minecraft.AppPaths]::new($root)
if ($paths.Service -ne $mc -or $paths.Personal -ne (Join-Path $mc Personal) -or
    $paths.Launcher -ne (Join-Path $mc Launcher)) { throw 'Wrong test paths' }
if ($Mode -eq 'Prepare') {
    if ([IO.Directory]::GetFileSystemEntries($mc).Length) { throw 'Expected a new fixture' }
    $paths.Ensure()
    if (!$layout.GetMethod('TryRecordCurrentSchema', $flags).Invoke($null, @($paths))) { throw 'Schema write failed' }
    $settings = [Minecraft.AppSettings]::new()
    $settings.PlayerName = 'Player_QA'
    $settings.ClientRelativePath = 'Моя сборка'
    $settings.SelectedWorldRelativePath = 'Моя сборка/Мир 1'
    $settings.SkinPath = Join-Path $paths.Personal 'Home/Skins/player.png'
    $settings.AddedPackRelativePaths = [Collections.Generic.List[string]]::new()
    $settings.AddedPackRelativePaths.Add('Моя сборка')
    [Minecraft.SettingsService]::new($paths, $null).Save($settings)
    Write-Output '558 AppPaths.Ensure + schema + SettingsService.Save'
    return
}
$schema = $layout.GetMethod('ReadSchema', $flags).Invoke($null, @($paths)).ToString()
$cleanup = $assembly.GetType('Minecraft.LauncherStorageCleanup', $true)
if ($Mode -eq 'Unsupported') {
    if ($schema -ne 'Unsupported') { throw 'Expected unknown schema' }
    $removed = $cleanup.GetMethod('Run', $flags).Invoke($null, [object[]]@($paths, $null, [Action]{}, $null))
    if ($removed -ne 0) { throw 'Unexpected cleanup on future schema' }
    Write-Output '558 LauncherStorageCleanup.Run skipped unsupported layout'
    return
}
if ($schema -ne 'Current') { throw 'Expected storage layout 1' }
$options = [Text.Json.JsonSerializerOptions]::new([Text.Json.JsonSerializerDefaults]::Web)
$data = [Text.Json.JsonSerializer]::Deserialize([IO.File]::ReadAllText($paths.SettingsFile), [Minecraft.AppSettings], $options)
if ($data.PlayerName -cne 'Player_QA' -or $data.ClientRelativePath -cne 'Моя сборка' -or
    $data.SelectedWorldRelativePath -cne 'Моя сборка/Мир 1' -or
    [IO.Path]::GetFullPath($data.SkinPath) -ne (Join-Path $paths.Personal 'Home/Skins/player.png')) { throw '558 settings mismatch' }
$enum = $assembly.GetType('Minecraft.LauncherStorageCleanupStep', $true)
$method = $cleanup.GetMethod('RunStep', $flags)
foreach ($name in @('ServiceRoot', 'LauncherRoot', 'PersonalRoot', 'UpdateTransfers')) {
    $step = [Enum]::Parse($enum, $name)
    $removed = $method.Invoke($null, [object[]]@($paths, $null, $step, [Action]{}, $null, $null, $null))
    Write-Output "558 $name removed=$removed"
    if (($name -eq 'UpdateTransfers') -ne ($removed -eq 0)) { throw "Unexpected cleanup result for $name" }
}

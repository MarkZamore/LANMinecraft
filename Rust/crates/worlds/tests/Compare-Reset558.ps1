# Synthetic QA only. Never use a world from a player's installation.
param([Parameter(Mandatory)][string]$Fixture)
$ErrorActionPreference = 'Stop'
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../../..'))
$allowed = Join-Path $repo 'artifacts/agent-runs/rust-migration/worlds'
$folder = Get-Item -LiteralPath $Fixture
if ($folder.Name -ne 'model-558' -or $folder.Parent.Name -notmatch '^Тест миров [a-f0-9]{32}$' -or
    $folder.Parent.Parent.FullName -ne $allowed) {
    throw 'Unexpected comparison fixture'
}
foreach ($item in @($folder.Parent.Parent, $folder.Parent, $folder) + @(Get-ChildItem -LiteralPath $folder.FullName -Force -Recurse)) {
    if ($item.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) { throw 'Unexpected link in fixture' }
}
$library = Join-Path $repo 'Program/bin/Release/net10.0-windows/win-x64/LANMinecraft.dll'
$assembly = [Reflection.Assembly]::LoadFrom($library)
if ($assembly.GetName().Version.Build -ne 558) { throw 'Expected the reference release 558' }
$service = [Activator]::CreateInstance($assembly.GetType('Minecraft.PlayerModelResetService', $true), [object[]]@($null))
$pack = Join-Path $folder.FullName 'Pack'
$world = Join-Path $folder.FullName 'World'
if ($service.Apply($pack, $world) -ne 2 -or $service.Apply($pack, $world) -ne 0) {
    throw 'Unexpected one-time model reset result'
}
Write-Output 'PASS'

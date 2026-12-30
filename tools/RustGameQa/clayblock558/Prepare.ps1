# Isolated 558 argv builder. Only compare.py can release the stdin gates.
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../../artifacts/agent-runs/rust-migration/compare-clayblock'))
$key = [Console]::ReadLine()
if ($key -notmatch '^[a-f0-9]{32}$' -or [Environment]::CurrentDirectory -ine $root -or
    [IO.File]::ReadAllText((Join-Path $root '.owner')) -cne $key) { throw 'Missing private QA gate' }

function Assert-PrivatePath([string] $Path) {
    $full = [IO.Path]::GetFullPath($Path)
    if (!$full.StartsWith($root + '\', [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Attempt to use a path outside the private fixture'
    }
    for ($part = $full; $part; $part = [IO.Path]::GetDirectoryName($part)) {
        if ([IO.File]::GetAttributes($part) -band [IO.FileAttributes]::ReparsePoint) {
            throw 'Unexpected redirection'
        }
    }
}
function Read-Profile([string] $id) {
    if ($id -notin @('1.21.1','neoforge-21.1.219')) { throw 'Unexpected profile' }
    $file = Join-Path $shared "versions/$id/$id.json"
    Assert-PrivatePath $file
    $document = [Text.Json.JsonDocument]::Parse([IO.File]::ReadAllText($file),[Text.Json.JsonDocumentOptions]::new())
    $v = [CmlLib.Core.Version.JsonVersion]::new($document,[CmlLib.Core.Version.JsonVersionParserOptions]::new())
    if ($id -eq 'neoforge-21.1.219') {
        if ($v.InheritsFrom -ne '1.21.1') { throw 'Unexpected base' }
        $v.ParentVersion = Read-Profile '1.21.1'
    }
    return $v
}
$mc = Join-Path $root 'Minecraft'
$game = Join-Path $mc 'Personal/Instances/Clayblock'
$pack = Join-Path $mc 'Packs/Clayblock'
$shared = Join-Path $mc 'Launcher/Shared'
$temp = Join-Path $mc 'Personal/Temp'
$javaHome = Join-Path $mc 'Personal/Home'
$java = Join-Path $root 'jdk/bin/javaw.exe'
foreach ($dir in @($mc,$game,$pack,$shared,$temp,$javaHome,$java,$env:APPDATA,$env:LOCALAPPDATA,
                    $env:USERPROFILE,$env:TEMP,$env:TMP)) { Assert-PrivatePath $dir }
foreach ($n in @('ICSharpCode.SharpZipLib','CmlLib.Core.Commons','CmlLib.Core','LANMinecraft')) {
    $file = Join-Path $root "ref/$n.dll"
    Assert-PrivatePath $file
    $asm = [Reflection.Assembly]::LoadFrom($file)
    if ($asm.Location -ine $file) { throw 'Wrong reference assembly' }
}
$catalog = [Minecraft.RuntimeComponentSnapshot]::Parse([IO.File]::ReadAllText((Join-Path $root 'catalog.json')),558)
[Minecraft.RuntimeComponentContext]::SetDefault($catalog)
$flags = [Reflection.BindingFlags]'Static,NonPublic,Public'
$t = $asm.GetType('Minecraft.MinecraftProcessService', $true)
$build = $asm.GetType('Minecraft.MinecraftLaunchArguments', $true).GetMethod('BuildProcess',$flags)
$profile = Read-Profile 'neoforge-21.1.219'
$p = [CmlLib.Core.MinecraftPath]::new($game)
foreach ($property in @('Library','Versions','Assets','Resource','Runtime')) {
    $relative = @{Library='libraries';Versions='versions';Assets='assets';Resource='resources';Runtime='runtime'}[$property]
    $target = Join-Path $shared $relative
    [void][IO.Directory]::CreateDirectory($target)
    $p.$property = $target
    if ($p.$property -ine $target) { throw 'CmlLib did not accept the private path' }
    Assert-PrivatePath $p.$property
}
if ($p.BasePath -ine $game) { throw 'Unexpected game path' }
$s = [CmlLib.Core.Auth.MSession]::CreateOfflineSession('ExamplePlayer')
$s.UUID = '12345678-1234-4234-8234-123456789012'
$s.Xuid = ''
$s.UserType = 'mojang'
$s.AccessToken = '0'
$o = [CmlLib.Core.ProcessBuilder.MLaunchOption]::new()
$o.Session = $s
$o.Path = $p
$o.MaximumRamMb = 4096
$o.MinimumRamMb = $t.GetMethod('InitialHeapMbFor',$flags).Invoke($null,@(4096))
$o.JavaPath = $java
$o.GameLauncherName = 'LANMinecraft'
$o.GameLauncherVersion = '1'
$o.VersionType = 'NeoForge 21.1.219'
$o.ScreenWidth = 854
$o.ScreenHeight = 480
$extras = $t.GetMethod('BuildBaseJvmArguments',$flags).Invoke($null,@(
    [string]$game,[string]$temp,[string]$javaHome,"$mc\Personal\skin-profiles.properties",
    "$mc\Personal\identity-profiles.properties",[string]$s.UUID,21))
$extras.AddRange($t.GetMethod('HeapTuningArgumentsFor',$flags).Invoke($null,@(4096)))
$extras.AddRange($t.GetMethod('CompatibilityArgumentsFor',$flags).Invoke($null,@(21)))
# The test has a 2 GiB ceiling. No full-heap diagnostic dumps.
$extras.Add('-XX:-HeapDumpOnOutOfMemoryError')
$extras.Add("-XX:ErrorFile=$temp\hs_err_pid%p.log")
$o.ExtraJvmArguments = [CmlLib.Core.ProcessBuilder.MArgument[]]@(
    $extras | ForEach-Object { [CmlLib.Core.ProcessBuilder.MArgument]::new($_) })
$l = [CmlLib.Core.MinecraftLauncher]::new($p)
$proc = $build.Invoke($null,@($l,$profile,$o))
$argumentFile = $null
try {
    $info = $proc.StartInfo
    $original = $t.GetMethod('CompleteJvmArguments',$flags).Invoke($null,@($info,$profile,[string]$pack,$null,[string[]]@()))
    $argv = [Collections.Generic.List[string]]::new([string[]]$original)
    $mainIndex = $argv.IndexOf('cpw.mods.bootstraplauncher.BootstrapLauncher')
    if ($mainIndex -lt 0 -or $argv.Contains('--quickPlaySingleplayer')) { throw 'Unexpected game entry' }
    $argv.Add('--quickPlaySingleplayer')
    $argv.Add('QuickPlay-QA')
    $info.Arguments = ''
    $info.ArgumentList.Clear()
    foreach ($value in $argv) { $info.ArgumentList.Add($value) }
    $info.WorkingDirectory = $game
    $info.CreateNoWindow = $true
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.Environment.Clear()
    foreach ($n in @('SystemRoot','WINDIR','ComSpec','NUMBER_OF_PROCESSORS','PROCESSOR_ARCHITECTURE','PATH')) {
        $info.Environment[$n] = [Environment]::GetEnvironmentVariable($n)
    }
    $info.Environment['PATH'] = (Join-Path $root 'jdk/bin') + ';' + (Join-Path $env:SystemRoot 'System32')
    $t.GetMethod('ConfigureChildEnvironment',$flags).Invoke($null,@($info.Environment,[string]$temp,[string]$javaHome))
    $paths = [Minecraft.AppPaths]::new($root)
    $argType = $asm.GetType('Minecraft.JavaLaunchArgumentFile',$true)
    $argumentFile = $argType.GetMethod('Prepare',$flags).Invoke($null,@($paths,$info,$argv,21,$mainIndex,$null))
    $childEnv = @{}
    foreach ($k in $info.Environment.Keys) { $childEnv[$k] = $info.Environment[$k] }
    $review = [ordered]@{
        exe = $info.FileName; cwd = $info.WorkingDirectory; argv = $argv; final = $info.ArgumentList
        environment = $childEnv; usedArgFile = [bool]$argumentFile
    }
    [IO.File]::WriteAllText((Join-Path $root 'verify.json'), ($review | ConvertTo-Json -Depth 4))
    if ([Console]::ReadLine() -ceq "launch-$key") {
        if (!$proc.Start()) { throw 'Failed to start the synthetic profile' }
        $stdout = $proc.StandardOutput.BaseStream.CopyToAsync([IO.Stream]::Null)
        $stderr = $proc.StandardError.BaseStream.CopyToAsync([IO.Stream]::Null)
        [IO.File]::WriteAllText((Join-Path $root 'child.pid'), [string]$proc.Id)
        if (!$proc.WaitForExit(300000)) { throw 'Timeout' }
        [void]$stdout.GetAwaiter().GetResult()
        [void]$stderr.GetAwaiter().GetResult()
        if ($proc.ExitCode -ne 0) { throw "Unexpected game exit $($proc.ExitCode)" }
    }
} finally {
    if ($argumentFile) { $argumentFile.Dispose() }
    $proc.Dispose()
}

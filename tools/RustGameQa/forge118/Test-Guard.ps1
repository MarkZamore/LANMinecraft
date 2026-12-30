#requires -Version 7.4
[CmdletBinding()]
param([string]$JavaHome = $env:JAVA_HOME)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../../..')).Path
$anchor = Join-Path $repo 'artifacts/agent-runs/rust-migration'
$base = Join-Path $anchor 'runtime/qa-agents/forge118'
$jar = Join-Path $base 'forge118.jar'
if (!(Test-Path -LiteralPath "$anchor/RUN.json" -PathType Leaf)) { throw 'Missing RUN.json' }
for ($item = Get-Item -LiteralPath $base; $item.FullName -ne $repo; $item = $item.Parent) {
    if (!$item -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Unexpected link' }
}
$test = Join-Path $base ('guard-' + [Guid]::NewGuid().ToString('N'))
$paths = [Collections.Generic.Stack[string]]::new()
function New-GuardDirectory([string]$Parent, [string]$Name) {
    $path = Join-Path $Parent $Name
    [void](New-Item -Path $path -ItemType Directory)
    $paths.Push($path)
    return $path
}
try {
    [void](New-GuardDirectory $base (Split-Path $test -Leaf))
    $artifacts = New-GuardDirectory $test 'artifacts'
    $runs = New-GuardDirectory $artifacts 'agent-runs'
    $run = New-GuardDirectory $runs 'test'
    [IO.File]::WriteAllText("$run/RUN.json", '{}')
    $runtime = New-GuardDirectory $run 'runtime'
    $install = New-GuardDirectory $runtime 'Игра QA'
    [IO.File]::WriteAllText("$install/.runtime-qa", 'lm-runtime-qa')
    $mc = New-GuardDirectory $install 'Minecraft'
    $personal = New-GuardDirectory $mc 'Personal'
    $instances = New-GuardDirectory $personal 'Instances'
    $worlds = New-GuardDirectory $mc 'Worlds'
    $agents = New-GuardDirectory $runtime 'qa-agents'
    $agent = New-GuardDirectory $agents 'forge118'
    $pkg = New-GuardDirectory $test 'lanminecraft'
    [void](New-GuardDirectory $pkg 'qa')
    & "$JavaHome/bin/javac.exe" "-J-Djava.io.tmpdir=$test" "-J-Duser.home=$test" -J-XX:-UsePerfData --release 17 -proc:none -encoding UTF-8 -classpath $jar -d $test "$PSScriptRoot/GuardTest.java"
    if ($LASTEXITCODE) { throw 'Guard test did not compile' }
    foreach ($version in '1.18.2','1.19.2') {
        $name, $world = if ($version -eq '1.18.2') { 'FTB Inferno', 'LanMcWorldQa118' } else { 'UniversIO', 'LanMcWorldQa119' }
        $game = New-GuardDirectory $instances $name
        $target = New-GuardDirectory $worlds $name
        $first = New-GuardDirectory $agent "$version-first"
        [void](New-GuardDirectory $agent "$version-reopen")
        $junction = Join-Path $game 'saves'
        [void](New-Item -Path $junction -ItemType Junction -Target $target)
        try {
            & "$JavaHome/bin/java.exe" "-Djava.io.tmpdir=$test" "-Duser.home=$test" -XX:-UsePerfData -classpath "$jar;$test" lanminecraft.qa.GuardTest $run $version
            if ($LASTEXITCODE) { throw 'Guard failed' }
        } finally {
            $link = Get-Item -LiteralPath $junction -Force
            if ($link.LinkType -ne 'Junction' -or $link.Target -ne $target) { throw 'Unexpected junction' }
            [IO.Directory]::Delete($junction, $false)
            if (Test-Path -LiteralPath "$first/world-qa.jsonl" -PathType Leaf) { Remove-Item -LiteralPath "$first/world-qa.jsonl" }
            if (Test-Path -LiteralPath "$target/$world" -PathType Container) {
                $folder = Get-Item -LiteralPath "$target/$world"
                if ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Unexpected world link' }
                if (Test-Path -LiteralPath "$target/$world/level.dat" -PathType Leaf) { Remove-Item -LiteralPath "$target/$world/level.dat" }
                [IO.Directory]::Delete($folder.FullName, $false)
            }
        }
    }
} finally {
    if ((Split-Path $test -Parent) -eq $base -and $paths.Count -gt 0) {
        foreach ($file in 'lanminecraft/qa/GuardTest.class','artifacts/agent-runs/test/RUN.json','artifacts/agent-runs/test/runtime/Игра QA/.runtime-qa') {
            $path = Join-Path $test $file
            if (Test-Path -LiteralPath $path -PathType Leaf) { Remove-Item -LiteralPath $path -Force }
        }
        while ($paths.Count) { [IO.Directory]::Delete($paths.Pop(), $false) }
    }
}

#requires -Version 7.4
<#
.SYNOPSIS
Собирает изолированный QA-агент Forge 1.12.2 для Java 8 без запуска Minecraft.
.EXAMPLE
pwsh -NoProfile -File tools/RustGameQa/forge112/Build-Agent.ps1
.NOTES
Нужны JDK 25.0.2 в JAVA_HOME (или -JavaHome), зарегистрированный стенд
artifacts/agent-runs/rust-migration с RUN.json и подкаталогом runtime.
Игровые JAR при сборке не нужны. Тест lm-runtime с LM_RUNTIME_MATRIX=minecraft-24
и LM_RUNTIME_QA_AGENT=forge112 передаёт абсолютный путь экземпляра в
-Dlanminecraft.worldqa.game=<run>/runtime/Игра QA/Minecraft/Personal/Instances/Nuclear Tech Reborn.
Для повтора он передаёт SHA-256 level.dat после закрытия первой JVM.
#>
[CmdletBinding()]
param([string]$JavaHome = $env:JAVA_HOME)
$ErrorActionPreference = 'Stop'
if (!$JavaHome -or !(Test-Path -LiteralPath "$JavaHome/bin/javac.exe" -PathType Leaf) -or
    !(Test-Path -LiteralPath "$JavaHome/bin/jar.exe" -PathType Leaf)) {
    throw 'Specify JDK 25.0.2 with javac.exe and jar.exe in JAVA_HOME or -JavaHome.'
}
$base = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../../..')).Path
foreach ($part in 'artifacts','agent-runs','rust-migration','runtime','qa-agents','forge112') {
    $base = Join-Path $base $part
    if ($part -in 'qa-agents','forge112' -and !(Test-Path -LiteralPath $base)) {
        [void][IO.Directory]::CreateDirectory($base)
    }
    $item = Get-Item -LiteralPath $base -Force
    if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Unsafe staging path' }
    if ($part -eq 'rust-migration' -and !(Test-Path -LiteralPath "$base/RUN.json" -PathType Leaf)) {
        throw 'Register the QA run in RUN.json before building its agents.'
    }
}
$jar = Join-Path $base 'forge112.jar'
if (Test-Path -LiteralPath $jar) { throw 'Please remove the old QA agent only after its JVM exits.' }
$work = Join-Path $base ('build-' + [Guid]::NewGuid().ToString('N'))
$manifest = Join-Path $work 'MANIFEST.MF'
$vars = @("-J-Duser.home=$work", "-J-Djava.io.tmpdir=$work", '-J-XX:-UsePerfData')
try {
    [void](New-Item -ItemType Directory -Path $work)
    [IO.File]::WriteAllLines($manifest, [string[]]@('Manifest-Version: 1.0',
        'Premain-Class: lanminecraft.qa.world.Forge112WorldQa',''), [Text.Encoding]::ASCII)
    & "$JavaHome/bin/javac.exe" @vars --release 8 -encoding UTF-8 -proc:none '-Xlint:all,-options' -Werror -d $work `
        "$PSScriptRoot/Forge112TickBridge.java" "$PSScriptRoot/Forge112WorldQa.java"
    if ($LASTEXITCODE) { throw 'Agent compilation failed. Use JDK 25.0.2 with Java 8 release support.' }
    & "$JavaHome/bin/jar.exe" @vars --create --file "$work/agent.jar" --manifest $manifest `
        --date=2026-12-30T00:00:00Z -C $work lanminecraft
    if ($LASTEXITCODE) { throw 'Agent packaging failed.' }
    [IO.File]::Move("$work/agent.jar", $jar)
    Get-FileHash -LiteralPath $jar
} finally {
    if ((Split-Path $work -Parent) -eq $base -and (Test-Path -LiteralPath $work -PathType Container)) {
        foreach ($file in 'lanminecraft/qa/world/Forge112TickBridge.class','lanminecraft/qa/world/Forge112WorldQa.class',
                'MANIFEST.MF','agent.jar') {
            $path = Join-Path $work $file
            if (Test-Path -LiteralPath $path -PathType Leaf) { Remove-Item -LiteralPath $path -Force }
        }
        foreach ($dir in "$work/lanminecraft/qa/world","$work/lanminecraft/qa","$work/lanminecraft",$work) {
            if ([IO.Directory]::Exists($dir)) { [IO.Directory]::Delete($dir, $false) }
        }
    }
}

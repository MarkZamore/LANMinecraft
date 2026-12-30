#requires -Version 7.4
[CmdletBinding()]
param([string]$JavaHome = $env:JAVA_HOME)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../../..')).Path
$run = Join-Path $repo 'artifacts/agent-runs/rust-migration'
if (!(Test-Path -LiteralPath "$run/RUN.json" -PathType Leaf)) { throw 'Missing RUN.json' }
$base = $repo
foreach ($part in 'artifacts','agent-runs','rust-migration','runtime','qa-agents','forge165') {
    $base = Join-Path $base $part
    if ($part -in 'qa-agents','forge165' -and !(Test-Path -LiteralPath $base)) {
        [void][IO.Directory]::CreateDirectory($base)
    }
    $item = Get-Item -LiteralPath $base -Force
    if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Unsafe staging path' }
}
$jar = Join-Path $base 'forge165.jar'
if (Test-Path -LiteralPath $jar) { throw 'Please remove the old QA agent only after its JVM exits.' }
$work = Join-Path $base ('build-' + [Guid]::NewGuid().ToString('N'))
$class = 'lanminecraft/qa/Forge165WorldQa.class'
$manifest = Join-Path $work 'MANIFEST.MF'
$vars = @("-J-Duser.home=$work", "-J-Djava.io.tmpdir=$work", '-J-XX:-UsePerfData')
try {
    [void](New-Item -ItemType Directory -Path $work)
    [IO.File]::WriteAllText($manifest, "Manifest-Version: 1.0`nPremain-Class: lanminecraft.qa.Forge165WorldQa`n`n", [Text.Encoding]::ASCII)
    & "$JavaHome/bin/javac.exe" @vars --release 8 -encoding UTF-8 -g:none -proc:none '-Xlint:all,-options' -Werror -d $work "$PSScriptRoot/Forge165WorldQa.java"
    if ($LASTEXITCODE) { throw 'Agent compilation failed.' }
    & "$JavaHome/bin/jar.exe" @vars --create --file "$work/agent.jar" --manifest $manifest --date 1980-01-01T00:00:02Z -C $work $class
    if ($LASTEXITCODE) { throw 'Agent packaging failed.' }
    [IO.File]::Move("$work/agent.jar", $jar)
    Get-FileHash -LiteralPath $jar
} finally {
    if ((Split-Path $work -Parent) -eq $base -and (Test-Path -LiteralPath $work -PathType Container)) {
        foreach ($file in $class, 'MANIFEST.MF', 'agent.jar') {
            $path = Join-Path $work $file
            if (Test-Path -LiteralPath $path -PathType Leaf) { Remove-Item -LiteralPath $path -Force }
        }
        foreach ($dir in "$work/lanminecraft/qa", "$work/lanminecraft", $work) {
            if ([IO.Directory]::Exists($dir)) { [IO.Directory]::Delete($dir, $false) }
        }
    }
}

#requires -Version 7.4
[CmdletBinding()]
param([string] $JavaHome = $env:JAVA_HOME, [switch] $CheckOnly)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$repo = (Resolve-Path -LiteralPath "$PSScriptRoot/../../..").Path
$run = Join-Path $repo 'artifacts/agent-runs/rust-migration'
$pack = Join-Path $repo 'LocalSources/Better Than Wolves/tools'
$source = Join-Path $pack 'runtime-qa/BtwQaAgent.java'
$library = Join-Path $run 'runtime/Игра QA/Minecraft/Launcher/Shared/libraries/org/ow2/asm/asm'
function Assert-Input([string]$Path, [string]$Digest) {
    $file = Get-Item -LiteralPath $Path -Force
    if ($file.PSIsContainer -or $file.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint) -or
        (Get-FileHash -LiteralPath $Path).Hash -ine $Digest) { throw 'Unexpected QA input, review pins before building' }
}
Assert-Input $source '5d75a4e8add17678c5b2961af1b129357e917588915d13e7e941cb03ac9c91f1'
Assert-Input "$pack/distribution-lock.json" 'bec4b55d4af51f925596a08d39cac903523f0c0306c2cc37721ea6f62103b298'
$asm = Join-Path $library '9.9/asm-9.9.jar'
if (Test-Path -LiteralPath $asm) {
    Assert-Input $asm '03d99a74ad1ee5c71334ef67437f4ef4fe3488caa7c96d8645abc73c8e2017d4'
} else {
    # Compiler only. No ASM or other third-party classes enter the QA JAR.
    $asm = Join-Path $library '9.9.1/asm-9.9.1.jar'
    Assert-Input $asm '6f3828a215c920059a5efa2fb55c233d6c54ec5cadca99ce1b1bdd10077c7ddd'
}
if (!(Test-Path -LiteralPath "$run/RUN.json" -PathType Leaf)) { throw 'Missing scratch ownership' }
$base = $repo
foreach ($part in 'artifacts','agent-runs','rust-migration','runtime','qa-agents','btw') {
    $base = Join-Path $base $part
    if ($part -in 'qa-agents','btw' -and !(Test-Path -LiteralPath $base)) {
        [void](New-Item -ItemType Directory -Path $base)
    }
    $entry = Get-Item -LiteralPath $base -Force
    if (!$entry.PSIsContainer -or $entry.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
        throw 'QA build directory must be a regular project directory'
    }
}
$dest = Join-Path $base 'btw.jar'
if (!$CheckOnly -and (Test-Path -LiteralPath $dest)) { throw 'Existing QA agent reserved for runtime' }
$tmp = Join-Path $base ('build-' + [guid]::NewGuid().ToString('N'))
[void](New-Item -ItemType Directory -Path $tmp)
try {
    $classes = Join-Path $tmp 'classes'
    [void](New-Item -ItemType Directory -Path $classes)
    $vm = @("-Duser.home=$tmp", "-Djava.io.tmpdir=$tmp", '-XX:-UsePerfData','-Dfile.encoding=UTF-8')
    $tools = @($vm | ForEach-Object { "-J$_" })
    $compile = @('--release','17','-encoding','UTF-8','-proc:none','-g:none','-Xlint:all','-Werror')
    & "$JavaHome/bin/javac.exe" @tools @compile -d $tmp "$PSScriptRoot/CompileProbe.java"
    if ($LASTEXITCODE) { throw 'QA compiler unavailable' }
    & "$JavaHome/bin/java.exe" @vm -cp $tmp CompileProbe $source "$PSScriptRoot/BtwLocalQa.java" $asm $classes
    if ($LASTEXITCODE) { throw 'QA probe compilation failed' }
    & "$JavaHome/bin/javac.exe" @tools @compile -cp "$classes;$asm" -d $tmp "$PSScriptRoot/CheckContract.java"
    if ($LASTEXITCODE) { throw 'QA contract compilation failed' }
    & "$JavaHome/bin/java.exe" @vm -cp "$tmp;$classes;$asm" CheckContract $tmp
    if ($LASTEXITCODE) { throw 'QA contract verification failed' }
    if ($CheckOnly) { return }
    [IO.File]::WriteAllText("$tmp/MANIFEST.MF","Manifest-Version: 1.0`nPremain-Class: BtwLocalQa`n`n",[Text.Encoding]::ASCII)
    & "$JavaHome/bin/jar.exe" @tools --create --file "$tmp/agent.jar" --manifest "$tmp/MANIFEST.MF" --date 1980-01-01T00:00:02Z -C $classes .
    if ($LASTEXITCODE) { throw 'QA JAR creation failed' }
    if ((Get-Item -LiteralPath "$tmp/agent.jar").Length -gt 1MB) { throw 'Unexpected QA archive' }
    [IO.File]::Move("$tmp/agent.jar",$dest)
    Get-FileHash -LiteralPath $dest | Select-Object -ExpandProperty Hash
} finally {
    $actual = (Resolve-Path -LiteralPath $tmp).Path
    if ($actual -cne $tmp -or (Split-Path -Parent $actual) -cne $base -or
        (Get-Item -LiteralPath $actual -Force).Attributes.HasFlag([IO.FileAttributes]::ReparsePoint) -or
        (Get-ChildItem -LiteralPath $actual -Recurse -Force -Attributes ReparsePoint)) {
        throw 'Unexpected path in owned QA compiler outputs'
    }
    Remove-Item -LiteralPath $actual -Recurse -Force
}

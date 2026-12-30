#Requires -Version 7.4
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ExecutablePath,
    [Parameter(Mandatory)][ValidatePattern('^[\da-fA-F]{64}$')][string]$Sha256,
    [Parameter(Mandatory)][ValidatePattern('^[a-zA-Z0-9_-]+$')][string]$TaskName,
    [switch]$MeasureSynthetic,
    [ValidateRange(1,10)][int]$Runs = 1,
    [ValidateRange(1,2147483647)][int]$QaJavaPid,
    [ValidatePattern('^[\da-fA-F]{64}$')][string]$QaRunnerSha256
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
$task = Join-Path $project "artifacts\agent-runs\$TaskName"
foreach ($p in @('artifacts', 'artifacts\agent-runs', "artifacts\agent-runs\$TaskName",
                 "artifacts\agent-runs\$TaskName\RUN.json")) {
    if ((Get-Item -LiteralPath (Join-Path $project $p) -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'QA root must not be redirected'
    }
}
$metadata = Get-Content -LiteralPath "$task\RUN.json" -Raw | ConvertFrom-Json
if (!$metadata.owner -or ([datetimeoffset]$metadata.deleteBy) -le [datetimeoffset]::UtcNow) { throw 'Expired QA root' }
$source = (Resolve-Path -LiteralPath $ExecutablePath).Path
if ((Get-FileHash -LiteralPath $source).Hash -ine $Sha256) { throw 'Unexpected executable' }
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class ObserverTestWindow {
    delegate bool Visit(IntPtr h, IntPtr param);
    [DllImport("kernel32.dll")] static extern bool QueryUnbiasedInterruptTime(out ulong time);
    [DllImport("user32.dll")] static extern bool EnumWindows(Visit visit, IntPtr param);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder name, int count);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageTimeout(
        IntPtr h, uint msg, UIntPtr wp, IntPtr lp, uint flags, uint timeout, out UIntPtr result);
    public static ulong Now() {
        if (!QueryUnbiasedInterruptTime(out ulong value)) throw new InvalidOperationException();
        return value;
    }
    public static void Finish(uint pid) {
        IntPtr target = IntPtr.Zero;
        EnumWindows((h, p) => {
            if (GetWindowThreadProcessId(h, out uint owner) == 0 || owner != pid) return true;
            var text = new StringBuilder(64);
            if (GetClassName(h, text, 64) == 0 || text.ToString() != "LANMinecraft.Playtime") return true;
            target = h;
            return false;
        }, IntPtr.Zero);
        if (target == IntPtr.Zero || GetWindowThreadProcessId(target, out uint check) == 0 || check != pid)
            throw new InvalidOperationException("No observer window for the test PID");
        // Only the hidden test window receives WM_ENDSESSION. No broadcast or system shutdown.
        if (SendMessageTimeout(target, 0x16, (UIntPtr)1, IntPtr.Zero, 2, 3000, out _) == IntPtr.Zero)
            throw new InvalidOperationException("No end-session response");
    }
}
'@
$root = Join-Path $task ('observer-' + [guid]::NewGuid().ToString('N'))
$exe = Join-Path $root 'LANMinecraft.exe'
$file = Join-Path $root 'Minecraft\Personal\time.json'
$processes = [Collections.Generic.List[Diagnostics.Process]]::new()
function Start-ObserverFixture([string]$Program, [string]$Arguments) {
    $p = Start-Process -FilePath $Program -ArgumentList $Arguments -WorkingDirectory $root -WindowStyle Hidden -PassThru
    $processes.Add($p)
    return $p
}
function Assert-ObserverExit($Process, [int]$Code) {
    if (!$Process.WaitForExit(7000) -or $Process.ExitCode -ne $Code) {
        throw "Expected exit $Code from $($Process.Id), got $($Process.ExitCode)"
    }
}
function Read-ObservedDuration {
    $v = Get-Content -Raw -LiteralPath $file | ConvertFrom-Json -AsHashtable
    if ($v.Count -ne 2 -or $v['Untouched'] -ne 123456 -or !$v.ContainsKey('QA-Repo')) { throw 'Unexpected counters' }
    return [long]$v['QA-Repo']
}
function Assert-Elapsed([long]$Recorded, [ulong]$Start, [ulong]$Signal) {
    $min = [math]::Floor(($Signal - $Start) / 10000)
    $max = [math]::Ceiling(([ObserverTestWindow]::Now() - $Start) / 10000)
    if ($Recorded -lt $min -or $Recorded -gt $max) { throw "$Recorded ms outside $min..$max ms" }
}
function Get-VerifiedJava {
    # The JVM is owned by play_matrix.py. It is only queried here, never
    # registered in our child list, sent window messages or terminated.
    $subject = Get-Process -Id $QaJavaPid
    $javaRoot = Join-Path $task 'runtime\Игра QA\Minecraft\Launcher\JavaRuntimes\'
    $runner = $subject.Parent
    $expected = Join-Path $task 'target\x86_64-pc-windows-msvc\release\deps'
    if (!$QaRunnerSha256 -or $subject.ProcessName -ne 'javaw' -or
        !$subject.Path.StartsWith($javaRoot, [StringComparison]::OrdinalIgnoreCase) -or
        $runner.ProcessName -notmatch '^lm_runtime-[a-f0-9]{16}$' -or
        (Split-Path -Parent $runner.Path) -ine $expected -or
        (Get-FileHash -LiteralPath $runner.Path).Hash -ine $QaRunnerSha256 -or
        $subject.HasExited -or $runner.HasExited) { throw 'Expected a pinned play_matrix JVM' }
    return $subject
}
function Measure-TrackedProcess($subject, $runnerHash) {
    $birth = $subject.StartTime.ToFileTimeUtc()
    $start = [ObserverTestWindow]::Now()
    $watch = Start-ObserverFixture $exe "--track-playtime $($subject.Id) $birth $start QA-Repo"
    $timeout = [Diagnostics.Stopwatch]::StartNew()
    while (!(Get-Content -LiteralPath $file -Raw | ConvertFrom-Json -AsHashtable).ContainsKey('QA-Repo')) {
        if ($watch.HasExited -or $timeout.Elapsed.TotalSeconds -gt 8) { throw 'Missing checkpoint' }
        Start-Sleep -Milliseconds 50
    }
    $initial = $watch.TotalProcessorTime.TotalMilliseconds
    $samples = foreach ($i in 1..20) {
        Start-Sleep -Milliseconds 500
        $watch.Refresh()
        if ($subject.HasExited -or $watch.HasExited) { throw 'Measurement interval interrupted' }
        [pscustomobject]@{rss=$watch.WorkingSet64; privateBytes=$watch.PrivateMemorySize64; threads=$watch.Threads.Count}
    }
    $cpu = $watch.TotalProcessorTime.TotalMilliseconds - $initial
    $modules = @($watch.Modules.ModuleName | Sort-Object)
    $signal = [ObserverTestWindow]::Now()
    [ObserverTestWindow]::Finish($watch.Id)
    Assert-ObserverExit $watch 0
    $recorded = Read-ObservedDuration
    Assert-Elapsed $recorded $start $signal
    [ordered]@{sha256=$Sha256; runner=$runnerHash; modules=$modules; measuredMs=$timeout.ElapsedMilliseconds;
        recordedMs=$recorded; samples=$samples.Count; idleCpuMs=$cpu;
        totalCpuMs=$watch.TotalProcessorTime.TotalMilliseconds;
        peakRss=($samples | Measure-Object rss -Maximum).Maximum;
        peakPrivate=($samples | Measure-Object privateBytes -Maximum).Maximum;
        peakThreads=($samples | Measure-Object threads -Maximum).Maximum} | ConvertTo-Json -Compress
}
if (Test-Path -LiteralPath $root) { throw 'Stand already exists' }
try {
    $null = [IO.Directory]::CreateDirectory((Split-Path -Parent $file))
    [IO.File]::Copy($source, $exe, $false)
    if ((Get-FileHash -LiteralPath $exe).Hash -ine $Sha256) { throw 'Copy failed verification' }
    if ($Runs -gt 1 -and !$MeasureSynthetic) { throw 'Use -Runs only with -MeasureSynthetic' }
    if ($MeasureSynthetic -and ($QaJavaPid -or $QaRunnerSha256)) { throw 'Choose one subject' }
    if ($MeasureSynthetic -or $PSBoundParameters.ContainsKey('QaJavaPid')) {
        if ($MeasureSynthetic) {
            $subject = Start-ObserverFixture "$PSHOME\pwsh.exe" '-NoProfile -NonInteractive -Command Start-Sleep -Seconds 180'
            $runnerHash = 'synthetic'
        } else {
            $subject = Get-VerifiedJava
            $runnerHash = $QaRunnerSha256
        }
        foreach ($i in 1..$Runs) {
            # Reuse the same image and path, with a fresh counter each time.
            [IO.File]::WriteAllText($file,'{"Untouched":123456}')
            Measure-TrackedProcess $subject $runnerHash
        }
        return
    }
    [IO.File]::WriteAllText($file,'{"Untouched":123456}')
    $game = Start-ObserverFixture "$PSHOME\pwsh.exe" '-NoProfile -NonInteractive -Command Start-Sleep -Seconds 90'
    $command = "--track-playtime $($game.Id) $($game.StartTime.ToFileTimeUtc())"
    $t1 = [ObserverTestWindow]::Now()
    $watch = Start-ObserverFixture $exe "$command $t1 QA-Repo"
    $wait = [Diagnostics.Stopwatch]::StartNew()
    while (!(Get-Content -LiteralPath $file -Raw | ConvertFrom-Json -AsHashtable).ContainsKey('QA-Repo')) {
        if ($watch.HasExited -or $wait.Elapsed.TotalSeconds -gt 8) { throw 'Missing first checkpoint' }
        Start-Sleep -Milliseconds 50
    }
    Assert-ObserverExit (Start-ObserverFixture $exe "$command $t1 QA-Repo --resume") 183
    if ((Read-ObservedDuration) -ne 0) { throw 'Duplicate observer changed time' }
    Start-Sleep -Milliseconds 1200
    $signal = [ObserverTestWindow]::Now()
    [ObserverTestWindow]::Finish($watch.Id)
    Assert-ObserverExit $watch 0
    $first = Read-ObservedDuration
    Assert-Elapsed $first $t1 $signal
    Start-Sleep -Milliseconds 600
    $t2 = [ObserverTestWindow]::Now()
    $resume = Start-ObserverFixture $exe "$command $t2 qa-repo --resume"
    Start-Sleep -Milliseconds 1600
    if ($resume.HasExited -or $game.HasExited) { throw 'Unexpected early exit' }
    $signal = [ObserverTestWindow]::Now()
    $game.Kill()
    Assert-ObserverExit $resume 0
    $second = (Read-ObservedDuration) - $first
    Assert-Elapsed $second $t2 $signal
    [ordered]@{ sha256=$Sha256; duplicateExit=183; endSessionMs=$first; resumedMs=$second; totalMs=$first+$second } |
        ConvertTo-Json -Compress
} finally {
    foreach ($p in $processes) {
        if (!$p.HasExited) { $p.Kill(); $p.WaitForExit() }
        $p.Dispose()
    }
    if ((Test-Path -LiteralPath $root) -and (Resolve-Path -LiteralPath $root).Path.StartsWith($task+'\') -and
        !((Get-Item -LiteralPath $root).Attributes -band [IO.FileAttributes]::ReparsePoint) -and
        !(Get-ChildItem -LiteralPath $root -Recurse -Force -Attributes ReparsePoint)) {
        Remove-Item -LiteralPath $root -Recurse
    }
}

#Requires -Version 7.4
# One held guard and one full second EXE. All HWNDs belong to a private,
# non-interactive desktop. Never switch desktops or synthesize input.
[CmdletBinding(DefaultParameterSetName='Run')]
param(
    [Parameter(Mandatory, ParameterSetName='Run')]
    [ValidatePattern('^[0-9A-Fa-f]{64}$')][string]$RustSha256,
    [Parameter(ParameterSetName='Run')]
    [ValidatePattern('^[0-9A-Fa-f]{64}$')][string]$HostSha256,
    [Parameter(ParameterSetName='Run')][switch]$RestartOnly,
    [Parameter(Mandatory, ParameterSetName='Host')][switch]$WpfHost
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (!$IsWindows -or ![Environment]::Is64BitProcess) { throw 'Requires x64 Windows PowerShell Core.' }

$project = Split-Path -Parent $PSScriptRoot
$run = Join-Path $project 'artifacts/agent-runs/rust-migration'
$reference = Join-Path $run 'reference'
$candidate = Join-Path $run 'Лаунчер Rust'
$sha558 = '169A48DC12274C3FCB29DD6D9D9E89C6FEB6D7CCBA11826979E9D9913E95B1C4'
$managed = Join-Path $reference 'Minecraft/Launcher/Bootstrap/app/599fd1812c07a10318ebceb2e4acb12a2ef712f8bdc6a34c51dedf76f0b4bb1a/LANMinecraft.dll'
$managedHash = '12C95A99774A32B86B987EB42DDB6CA5A425F3D472E1857C46BE10288C8D8C15'
$mutex = 'Local\LANMinecraft.SingleInstance'
$signal = 'Local\LANMinecraft.ShowWindow'

function Assert-StandPath([string]$Path) {
    $full = [IO.Path]::GetFullPath($Path)
    if (!$full.StartsWith("$run\", [StringComparison]::OrdinalIgnoreCase)) { throw 'Outside of QA stand.' }
    while ($full -ne $project) {
        if ([IO.File]::GetAttributes($full) -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point at $full" }
        $full = Split-Path -Parent $full
    }
}
function Assert-Digest([string]$Path, [string]$Expected) {
    Assert-StandPath $Path
    if ((Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -ne $Expected) {
        throw "Unexpected SHA-256 for $Path"
    }
}
Assert-StandPath (Join-Path $run 'RUN.json')
Assert-Digest $managed $managedHash

Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Text.RegularExpressions;

public sealed class InstanceDesktop : IDisposable {
    [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)]
    struct Startup {
        public int cb;
        public string reserved, desktop, title;
        public int x,y,cx,cy,xc,yc,fill,flags;
        public short show, bytes;
        public IntPtr reserved2, input, output, error;
    }
    [StructLayout(LayoutKind.Sequential)] struct Info {
        public IntPtr process,thread;
        public int pid,tid;
    }
    [DllImport("kernel32")] static extern uint GetCurrentThreadId();
    [DllImport("user32")] static extern IntPtr GetThreadDesktop(uint thread);
    [DllImport("user32", CharSet=CharSet.Unicode,SetLastError=true)]
    static extern bool GetUserObjectInformation(IntPtr h, int type, StringBuilder name, int len, out int needed);
    [DllImport("user32", CharSet=CharSet.Unicode,SetLastError=true)]
    static extern IntPtr CreateDesktop(string name, string device, IntPtr mode, uint flags, uint access, IntPtr security);
    [DllImport("user32",SetLastError=true)] static extern bool CloseDesktop(IntPtr h);
    [DllImport("user32",SetLastError=true)] static extern bool GetUserObjectInformationW(IntPtr desktop, int type, out int input, int len, out int needed);
    [DllImport("kernel32", CharSet=CharSet.Unicode,SetLastError=true)]
    static extern bool CreateProcess(string app, StringBuilder args, IntPtr pa, IntPtr ta, bool inherit,
        uint flags, IntPtr env, string cwd, ref Startup startup, out Info info);
    [DllImport("kernel32")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32")] static extern uint WaitForSingleObject(IntPtr h, uint timeout);
    [DllImport("kernel32")] static extern bool TerminateProcess(IntPtr h, uint code);
    [DllImport("kernel32", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool QueryFullProcessImageName(IntPtr process, uint flags, StringBuilder path, ref int length);
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int owner);
    [DllImport("user32", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr hwnd, StringBuilder text, int len);
    [DllImport("user32", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr hwnd, StringBuilder text, int len);
    [DllImport("user32")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32")] public static extern bool IsIconic(IntPtr hwnd);
    [DllImport("user32")] static extern bool ShowWindowAsync(IntPtr hwnd, int command);
    delegate bool Visitor(IntPtr hwnd, IntPtr arg);
    [DllImport("user32",SetLastError=true)] static extern bool EnumDesktopWindows(IntPtr desktop, Visitor visitor, IntPtr arg);
    [DllImport("user32",SetLastError=true)] static extern bool PostMessageW(IntPtr hwnd, int msg, IntPtr w, IntPtr l);

    static Win32Exception Error() => new Win32Exception(Marshal.GetLastWin32Error());
    static void CheckPrivate(IntPtr handle) {
        // UOI_IO is a query about this private desktop only. No sampling
        // of activity, focus or windows on the user's desktop is needed.
        if(!GetUserObjectInformationW(handle,6,out int input,4,out _)) throw Error();
        if(input!=0) throw new InvalidOperationException("QA desktop became interactive. Stopping B05.");
    }
    public void RequireHidden() => CheckPrivate(desk);
    public static void RequireHostDesktop() {
        CheckPrivate(GetThreadDesktop(GetCurrentThreadId()));
        var name = new StringBuilder(256);
        if (!GetUserObjectInformation(GetThreadDesktop(GetCurrentThreadId()), 2, name, 512, out _) ||
            !Regex.IsMatch(name.ToString(), @"^LANMinecraft-B05-[0-9a-f]{32}$"))
            throw new InvalidOperationException("Test guard requires the isolated desktop.");
    }
    public static Action Dispatch(SynchronizationContext context, Action restore) =>
        () => context.Post(_ => restore(), null);

    readonly string name = "LANMinecraft-B05-" + Guid.NewGuid().ToString("N");
    readonly IntPtr desk;
    public InstanceDesktop() {
        // The handle cannot switch the input desktop.
        desk = CreateDesktop(name, null, IntPtr.Zero, 0, 0x01 | 0x02 | 0x40 | 0x80, IntPtr.Zero);
        if(desk==IntPtr.Zero) throw Error();
    }
    public Process Launch(string exe, string args, string cwd) {
        RequireHidden();
        var si = new Startup { cb = Marshal.SizeOf<Startup>(), desktop = name };
        var cmd = new StringBuilder("\"" + exe + "\" " + args);
        if (!CreateProcess(exe,cmd,IntPtr.Zero,IntPtr.Zero,false,0x08000000,IntPtr.Zero,cwd,ref si,out Info info)) throw Error();
        try {
            var child = Process.GetProcessById(info.pid);
            // Hold a real process handle across PID reuse and verify the executable image.
            _ = child.Handle;
            var path = new StringBuilder(32768);
            int length = path.Capacity;
            if (!QueryFullProcessImageName(info.process,0,path,ref length)) throw Error();
            if (!string.Equals(path.ToString(),exe,StringComparison.OrdinalIgnoreCase))
                throw new InvalidOperationException("Child executable mismatch");
            return child;
        } catch {
            // Keep the caller's mutex pinned if process validation fails.
            // The returned kernel handle is bound to this exact CreateProcess.
            if (WaitForSingleObject(info.process,3000) == 258) {
                TerminateProcess(info.process,1);
                WaitForSingleObject(info.process,3000);
            }
            throw;
        } finally { CloseHandle(info.thread); CloseHandle(info.process); }
    }
    public IntPtr Window(Process owner) {
        if(owner.HasExited) return IntPtr.Zero;
        IntPtr found=IntPtr.Zero;
        Visitor visit = (hwnd,arg) => {
            GetWindowThreadProcessId(hwnd,out int pid);
            if(pid != owner.Id || !IsWindowVisible(hwnd)) return true;
            var text=new StringBuilder(512);
            GetWindowText(hwnd,text,512);
            if(text.ToString()!="LANMinecraft") return true;
            GetClassName(hwnd,text,512);
            if(text.ToString()=="LANMinecraft.Rust.MainWindow" || text.ToString().StartsWith("HwndWrapper["))
                found=hwnd;
            return true;
        };
        EnumDesktopWindows(desk,visit,IntPtr.Zero);
        return found;
    }
    public void Post(Process child, IntPtr hwnd, bool close) {
        if(hwnd==IntPtr.Zero || Window(child)!=hwnd || child.HasExited)
            throw new InvalidOperationException("Lost the test HWND");
        // SW_SHOWMINNOACTIVE or WM_CLOSE on the private desktop only.
        if (!close) { RequireHidden(); ShowWindowAsync(hwnd,7); }
        else if (!PostMessageW(hwnd,0x10,IntPtr.Zero,IntPtr.Zero)) throw Error();
    }
    public void Dispose() { if(!CloseDesktop(desk)) throw Error(); }
}

public sealed class SettingsWatch : IDisposable {
    readonly FileSystemWatcher watcher;
    int events;
    public int Changes => Volatile.Read(ref events);
    public SettingsWatch(string directory) {
        watcher=new FileSystemWatcher(directory, "settings.json");
        watcher.NotifyFilter=NotifyFilters.FileName|NotifyFilters.Size|NotifyFilters.LastWrite;
        watcher.Changed += Count;
        watcher.Created += Count;
        watcher.Deleted += Count;
        watcher.Renamed += Count;
        watcher.Error += (s,e) => Interlocked.Increment(ref events);
        watcher.EnableRaisingEvents=true;
    }
    void Count(object sender, FileSystemEventArgs e) { Interlocked.Increment(ref events); }
    public void Dispose() { watcher.Dispose(); }
}
'@

if ($WpfHost) {
    [InstanceDesktop]::RequireHostDesktop()
    Add-Type -AssemblyName PresentationFramework
    $type = [Reflection.Assembly]::LoadFrom($managed).GetType('Minecraft.SingleInstanceGuard',$true)
    $guard = $type.GetMethod('TryAcquire',[Type[]]@()).Invoke($null, @())
    if (!$guard) { throw 'SingleInstanceGuard could not take ownership.' }
    try {
        # This is a bare WPF Window. Use the callback sequence of App.xaml.cs
        # without invoking App.OnStartup, the updater or the Steam client.
        $window = [Windows.Window]::new()
        $window.Title = 'LANMinecraft'
        $window.Width = 600
        $window.Height = 400
        $context = [Windows.Threading.DispatcherSynchronizationContext]::new($window.Dispatcher)
        $restore = [InstanceDesktop]::Dispatch($context, [Action]{
            if ($window.WindowState -eq 'Minimized') { $window.WindowState = 'Normal' }
            $window.Show()
            $null = $window.Activate()
            $window.Topmost = $true
            $window.Topmost = $false
        })
        $guard.add_AnotherInstanceStarted($restore)
        $window.add_Closed({ $window.Dispatcher.BeginInvokeShutdown('Normal') })
        $window.Show()
        [Windows.Threading.Dispatcher]::Run()
    } finally { $guard.Dispose() }
    return
}

function Assert-NoLauncher {
    if (Get-Process -Name 'LANMinecraft' -ErrorAction SilentlyContinue | Where-Object SessionId -eq $session) {
        throw 'A launcher is already running in this session.'
    }
    $other = $null
    try {
        if ([Threading.Mutex]::TryOpenExisting($mutex,[ref]$other) -or
            [Threading.EventWaitHandle]::TryOpenExisting($signal,[ref]$other)) {
            throw 'Another instance holds the session objects.'
        }
    } finally { if ($other) { $other.Dispose() } }
}
function Get-SettingsState {
    foreach ($dir in $reference,$candidate) {
        $path = Join-Path $dir 'Minecraft/Personal/settings.json'
        Assert-StandPath $path
        $item = Get-Item -LiteralPath $path
        "$($item.Length)|$($item.LastWriteTimeUtc.Ticks)|$((Get-FileHash -LiteralPath $path).Hash)"
    }
}
function Close-TestProcess($Desktop, [Diagnostics.Process]$Child) {
    if (!$Child) { return }
    try {
        if (!$Child.HasExited) {
            $hwnd = $Desktop.Window($Child)
            if ($hwnd -ne 0) { $Desktop.Post($Child,$hwnd,$true) }
            if (!$Child.WaitForExit(5000)) {
                # Emergency cleanup of this CreateProcess handle only. Never
                # terminate a process selected by title, process name or PID.
                $Child.Kill($false)
                $null = $Child.WaitForExit(5000)
                throw "QA child $($Child.Id) did not close normally."
            }
        }
    } finally { $Child.Dispose() }
}
function Invoke-DoubleStart([string]$First, [string]$Second) {
    Write-Verbose "Checking $First -> $Second"
    Assert-NoLauncher
    Assert-Digest $exe558 $sha558
    Assert-Digest $exeRust $RustSha256
    Assert-Digest $hostApp $hostHash
    $before = (Get-SettingsState) -join ';'
    $timer = [Diagnostics.Stopwatch]::new()
    $owner = $secondProcess = $pin = $watchA = $watchB = $null
    $overlap = $null
    $graceMs = $null
    $desktop = [InstanceDesktop]::new()
    try {
        $watchA = [SettingsWatch]::new((Join-Path $reference 'Minecraft/Personal'))
        $watchB = [SettingsWatch]::new((Join-Path $candidate 'Minecraft/Personal'))
        $desktop.RequireHidden()
        if ($First -eq '558') {
            $owner = $desktop.Launch((Join-Path $PSHOME 'pwsh.exe'), "-NoProfile -NonInteractive -STA -File ""$PSCommandPath"" -WpfHost", $reference)
        } else {
            if ($RestartOnly) {
                # Model a previous installation releasing its handle after the
                # next acquire has begun. Rust creates the event before retrying.
                $created = $false
                $overlap = [Threading.Mutex]::new($false, $mutex, [ref]$created)
                if (!$created) { throw 'Concurrent launcher during the restart probe.' }
            }
            $owner = $desktop.Launch($hostApp, '--exact native::instance_test::single_instance_host', $candidate)
            if ($RestartOnly) {
                $started = $null
                $timer.Restart()
                while (![Threading.EventWaitHandle]::TryOpenExisting($signal, [ref]$started)) {
                    $desktop.RequireHidden()
                    if ($owner.HasExited -or $timer.ElapsedMilliseconds -gt 5000) { throw 'No Rust signal.' }
                    Start-Sleep -Milliseconds 5
                }
                $started.Dispose()
                $timer.Restart()
                Start-Sleep -Milliseconds 125
                $desktop.RequireHidden()
                if ($owner.HasExited -or $desktop.Window($owner) -ne 0) { throw 'Host bypassed held guard.' }
                $overlap.Dispose()
                $overlap = $null
                $graceMs = $timer.ElapsedMilliseconds
                if ($graceMs -ge 500) { throw 'Scheduling delay exceeded the grace period.' }
            }
        }
        $timer.Restart()
        do {
            $desktop.RequireHidden()
            if ($owner.HasExited) { throw "Guard host $First exited early ($($owner.ExitCode))." }
            if ($timer.ElapsedMilliseconds -gt 15000) { throw "No HWND for guard host $First." }
            Start-Sleep -Milliseconds 20
            $window = $desktop.Window($owner)
        } while ($window -eq 0)
        # The second executable must see the guard even if a test host faults.
        $pin = [Threading.Mutex]::OpenExisting($mutex)
        [Threading.EventWaitHandle]::OpenExisting($signal).Dispose()
        if ($RestartOnly) {
            $pin.Dispose()
            $pin = $null
            $desktop.RequireHidden()
            $desktop.Post($owner, $window, $true)
            if (!$owner.WaitForExit(8000) -or $owner.ExitCode -ne 0) { throw 'Restart host failed to close.' }
            Assert-NoLauncher
            if ($watchA.Changes -or $watchB.Changes -or $before -ne ((Get-SettingsState) -join ';')) {
                throw 'Unexpected settings change in the restart probe.'
            }
            return [pscustomobject]@{
                first = $First; firstPid = $owner.Id; hwnd = $window.ToInt64()
                overlapAfterSignalMs = $graceMs; firstExit = $owner.ExitCode; released = $true
                settingsChanges = @($watchA.Changes, $watchB.Changes)
            }
        }
        Start-Sleep -Milliseconds 300
        $desktop.RequireHidden()
        $desktop.Post($owner, $window, $false)
        $timer.Restart()
        while (![InstanceDesktop]::IsIconic($window)) {
            $desktop.RequireHidden()
            if ($timer.ElapsedMilliseconds -gt 3000) { throw "Minimization failed for $First, PID $($owner.Id)." }
            Start-Sleep -Milliseconds 10
        }
        $exe = if ($Second -eq '558') { $exe558 } else { $exeRust }
        $desktop.RequireHidden()
        if ($desktop.Window($owner) -ne $window -or ![InstanceDesktop]::IsIconic($window)) { throw 'Lost minimized guard window.' }
        $other = @(Get-Process -Name LANMinecraft -ErrorAction SilentlyContinue | Where-Object {
            $_.SessionId -eq $session -and $_.Id -ne $owner.Id
        })
        if ($other.Count) {
            throw "Another launcher started during $First -> $Second. PID $($other.Id -join ',')."
        }
        $timer.Restart()
        $secondProcess = $desktop.Launch($exe, '', (Split-Path -Parent $exe))
        $restored = $exited = $null
        do {
            $desktop.RequireHidden()
            if ($desktop.Window($owner) -ne $window) { throw 'Original window lost.' }
            if ($desktop.Window($secondProcess) -ne 0) { throw 'Second launcher showed another main window.' }
            if ($null -eq $restored -and ![InstanceDesktop]::IsIconic($window)) { $restored = $timer.ElapsedMilliseconds }
            if ($null -eq $exited -and $secondProcess.HasExited) { $exited = $timer.ElapsedMilliseconds }
            if ($timer.ElapsedMilliseconds -gt 15000) { throw "$First -> $Second failed. Restore $restored. Exit $exited." }
            Start-Sleep -Milliseconds 10
        } until ($null -ne $restored -and $null -ne $exited)
        if ($secondProcess.ExitCode -ne 0 -or $exited -lt 490 -or $restored -lt 490) { throw 'Unexpected duplicate status or grace period.' }
        $pin.Dispose()
        $pin = $null
        $desktop.RequireHidden()
        $desktop.Post($owner, $window, $true)
        if (!$owner.WaitForExit(8000) -or $owner.ExitCode -ne 0) { throw 'Host failed to close normally.' }
        Start-Sleep -Milliseconds 120
        $desktop.RequireHidden()
        Assert-NoLauncher
        Assert-Digest $exe558 $sha558
        Assert-Digest $exeRust $RustSha256
        if ($watchA.Changes -or $watchB.Changes -or $before -ne ((Get-SettingsState) -join ';')) {
            throw 'Settings change detected or the watcher overflowed.'
        }
        [pscustomobject]@{
            first = $First; second = $Second; firstPid = $owner.Id; secondPid = $secondProcess.Id
            hwnd = $window.ToInt64(); restoredMs = $restored; duplicateExitMs = $exited
            firstExit = $owner.ExitCode; secondExit = $secondProcess.ExitCode
            settingsChanges = @($watchA.Changes, $watchB.Changes); released = $true
        }
    } finally {
        try {
            try { Close-TestProcess $desktop $secondProcess }
            finally { Close-TestProcess $desktop $owner }
        } finally {
            if ($pin) { $pin.Dispose() }
            if ($overlap) { $overlap.Dispose() }
            if ($watchA) { $watchA.Dispose() }
            if ($watchB) { $watchB.Dispose() }
            $desktop.Dispose()
        }
    }
}

$session = (Get-Process -Id $PID).SessionId
$exe558 = Join-Path $reference 'LANMinecraft.exe'
$exeRust = Join-Path $candidate 'LANMinecraft.exe'
Assert-NoLauncher
Assert-Digest $exe558 $sha558
Assert-Digest $exeRust $RustSha256
$null = python (Join-Path $project 'tools/workspace_storage.py') --check
if ($LASTEXITCODE) { throw 'Storage budget check failed.' }

$target = Join-Path $run 'target'
Assert-StandPath $target
function Get-RustTestHost {
    if ($HostSha256) {
        $deps = Join-Path $target 'x86_64-pc-windows-msvc/debug/deps'
        Assert-StandPath $deps
        foreach ($item in Get-ChildItem -LiteralPath $deps -File -Filter 'LANMinecraft-*.exe') {
            Assert-StandPath $item.FullName
            if ((Get-FileHash -LiteralPath $item.FullName).Hash -eq $HostSha256) { return $item.FullName }
        }
        throw 'No matching verified test host in the shared target.'
    }
    $build = cargo test --manifest-path (Join-Path $project 'Rust/Cargo.toml') --target-dir $target --locked -p lanminecraft --bin LANMinecraft --no-run --message-format=json
    if ($LASTEXITCODE) {
        foreach ($line in $build) {
            $message = ConvertFrom-Json -InputObject $line
            if ($message.reason -eq 'compiler-message') { Write-Warning $message.message.rendered }
        }
        throw 'Rust host build failed.'
    }
    $artifacts = @($build | ForEach-Object { ConvertFrom-Json -InputObject $_ } | Where-Object {
        $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'LANMinecraft' -and $_.profile.test -and $_.executable
    })
    if ($artifacts.Count -ne 1) { throw 'Expected exactly one LANMinecraft test host.' }
    return $artifacts[0].executable
}
$hostApp = Get-RustTestHost
Assert-StandPath $hostApp
if (!$hostApp.StartsWith("$target\", [StringComparison]::OrdinalIgnoreCase)) { throw 'Host outside target.' }
$hostHash = $HostSha256 ? $HostSha256 : (Get-FileHash -LiteralPath $hostApp).Hash
$trials = @(
    if ($RestartOnly) {
        Invoke-DoubleStart 'Rust' 'Grace'
    } else {
        Invoke-DoubleStart '558' 'Rust'
        Invoke-DoubleStart 'Rust' '558'
        Invoke-DoubleStart 'Rust' 'Rust'
    }
)
[pscustomobject]@{
    utc = [DateTime]::UtcNow.ToString('o'); windows = [Environment]::OSVersion.Version.ToString()
    reference = $sha558; managed = $managedHash; rust = $RustSha256; host = $hostHash; trials = $trials
} | ConvertTo-Json -Depth 5

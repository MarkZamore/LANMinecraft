// Hosted audit only. Both commands are started suspended and use the same
// primary/metadata sessions and canaries as the normal launcher trace.
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

public sealed partial class LauncherKernelAudit {
    [StructLayout(LayoutKind.Sequential)]
    struct StartupEx { public Startup Start; public IntPtr Attributes; }
    [StructLayout(LayoutKind.Sequential)]
    struct Inherit { public int Size; public IntPtr Security; public int Inheritable; }
    [DllImport("kernel32",SetLastError=true)]
    static extern bool QueryUnbiasedInterruptTime(out ulong ticks);
    [DllImport("kernel32",SetLastError=true)]
    static extern bool GetProcessTimes(IntPtr process,out ulong birth,out ulong stop,out ulong kernel,out ulong user);
    [DllImport("kernel32",SetLastError=true)]
    static extern bool InitializeProcThreadAttributeList(IntPtr list,int count,int flags,ref IntPtr size);
    [DllImport("kernel32",SetLastError=true)]
    static extern bool UpdateProcThreadAttribute(IntPtr list,uint flags,IntPtr key,IntPtr data,
        IntPtr size,IntPtr previous,IntPtr returned);
    [DllImport("kernel32")] static extern void DeleteProcThreadAttributeList(IntPtr list);
    [DllImport("kernel32",SetLastError=true,CharSet=CharSet.Unicode)]
    static extern SafeFileHandle CreateFileW(string file,uint access,uint share,ref Inherit security,
        uint mode,uint flags,IntPtr template);
    [DllImport("kernel32",SetLastError=true,CharSet=CharSet.Unicode)]
    static extern bool CreateProcessW(string exe,IntPtr command,IntPtr p,IntPtr t,bool inherit,
        uint flags,IntPtr environment,string cwd,ref StartupEx startup,out Child child);
    static void Require(bool success) {
        if (!success) throw new Win32Exception(Marshal.GetLastWin32Error());
    }
    static ulong Now() { Require(QueryUnbiasedInterruptTime(out ulong t)); return t; }
    ulong origin;
    public long ObservedMs {get;private set;}
    public bool SawObserver {get;private set;}

    public static LauncherKernelAudit Track(string exe,Process game) {
        var audit=new LauncherKernelAudit(false);
        Require(GetProcessTimes(game.Handle,out ulong birth,out _,out _,out _));
        audit.origin=Now();
        var args=FormattableString.Invariant($"\"{exe}\" --track-playtime {game.Id} {birth} {audit.origin} QaObserver");
        var command=Marshal.StringToHGlobalUni(args);
        try {
            var startup=new Startup { Size=Marshal.SizeOf<Startup>(), Flags=1 };
            Require(CreateProcessW(exe,command,IntPtr.Zero,IntPtr.Zero,false,4,IntPtr.Zero,
                Path.GetDirectoryName(exe),ref startup,out audit.child));
            return audit;
        } catch { audit.Dispose(); throw; }
        finally { Marshal.FreeHGlobal(command); }
    }

    public static LauncherKernelAudit Prune(string exe) {
        var audit=new LauncherKernelAudit(false);
        try { audit.SpawnPrune(exe); return audit; }
        catch { audit.Dispose(); throw; }
    }
    void SpawnPrune(string exe) {
        // Keep the inheritance list restricted to the synthetic input and
        // NUL. Never pass unrelated handles belonging to pwsh or the runner.
        using var server=new AnonymousPipeServerStream(PipeDirection.Out,HandleInheritability.Inheritable);
        using var input=server.ClientSafePipeHandle;
        var security=new Inherit {Size=Marshal.SizeOf<Inherit>(),Inheritable=1};
        using var sink=CreateFileW("NUL",0x40000000,3,ref security,3,0,IntPtr.Zero);
        Require(!sink.IsInvalid);
        IntPtr size=IntPtr.Zero;
        InitializeProcThreadAttributeList(IntPtr.Zero,1,0,ref size);
        if (size==IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
        IntPtr list=IntPtr.Zero,handles=IntPtr.Zero,command=IntPtr.Zero;
        bool initialized=false;
        try {
            list=Marshal.AllocHGlobal(size);
            Require(InitializeProcThreadAttributeList(list,1,0,ref size));
            initialized=true;
            handles=Marshal.AllocHGlobal(16);
            Marshal.WriteIntPtr(handles,0,input.DangerousGetHandle());
            Marshal.WriteIntPtr(handles,8,sink.DangerousGetHandle());
            Require(UpdateProcThreadAttribute(list,0,(IntPtr)0x20002,handles,(IntPtr)16,IntPtr.Zero,IntPtr.Zero));
            var startup=new StartupEx {
                Attributes=list, Start=new Startup {
                    Size=Marshal.SizeOf<StartupEx>(), Flags=0x101,
                    Input=input.DangerousGetHandle(), Output=sink.DangerousGetHandle(), Error=sink.DangerousGetHandle()
                }
            };
            command=Marshal.StringToHGlobalUni($"\"{exe}\" --prune-playtime");
            Require(CreateProcessW(exe,command,IntPtr.Zero,IntPtr.Zero,true,0x80004,IntPtr.Zero,
                Path.GetDirectoryName(exe),ref startup,out child));
            server.DisposeLocalCopyOfClientHandle();
            server.Write(Encoding.UTF8.GetBytes("{\"qaobserver\":0}"));
            // Disposing the only writer delivers EOF before the child resumes.
        } finally {
            if (initialized) DeleteProcThreadAttributeList(list);
            Marshal.FreeHGlobal(list);
            Marshal.FreeHGlobal(handles);
            Marshal.FreeHGlobal(command);
        }
    }
    public void RunHelper() {
        if (!active || ResumeThread(child.Thread)==uint.MaxValue) throw new InvalidOperationException("Resume");
        var deadline=Stopwatch.StartNew();
        while (deadline.ElapsedMilliseconds<15000) {
            uint result=WaitForSingleObject(child.Process,40);
            if (result==0) {
                if (!GetExitCodeProcess(child.Process,out uint code) || code!=0)
                    throw new InvalidOperationException("Playtime helper exit");
                if (origin!=0) {
                    ObservedMs=checked((long)((Now()-origin)/10000));
                    if (!SawObserver) throw new InvalidOperationException("No owned observer");
                }
                return;
            }
            if (result!=258) throw new InvalidOperationException("Playtime wait failed");
            if (origin!=0 && !SawObserver && Owned(FindWindowW("LANMinecraft.Playtime",null))) {
                SawObserver=true;
                target.ObserveModules();
            }
            if (Owned(FindWindowW("LANMinecraft.Rust.MainWindow",null)) ||
                Owned(FindWindowW("LANMinecraft.BootstrapPreparation",null)))
                throw new InvalidOperationException("Unexpected UI for playtime helper");
        }
        throw new TimeoutException("Playtime helper");
    }
}

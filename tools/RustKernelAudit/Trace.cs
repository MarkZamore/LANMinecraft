// Development-only ETW controller. Never linked into the launcher.
// x64 Windows SDK layout of EVENT_TRACE_PROPERTIES, ENABLE_TRACE_PARAMETERS
// and EVENT_FILTER_DESCRIPTOR. No driver, global logger or persistent collector.
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public sealed partial class LauncherKernelAudit : IDisposable
{
    const int Header = 120;
    const int BufferKB = 64, MaxMiB = 128;
    public static readonly Guid FileProvider = new Guid("edd08927-9cc4-4e65-b970-c2560fb5c289");
    public static readonly Guid RegistryProvider = new Guid("70eb4f03-c1de-4f73-a051-33d13d5413bd");
    public static readonly Guid ImageProvider = new Guid("22fb2cd6-0e7b-422b-a0c7-2fad1fd0e716");
    public static readonly Guid CapiProvider = new Guid("5bbca4a8-b209-48dc-a8c7-b23d3e5216fb");
    [StructLayout(LayoutKind.Sequential)]
    struct Descriptor { public ulong Ptr; public uint Size, Type; }
    [StructLayout(LayoutKind.Sequential)]
    struct Parameters {
        public uint Version, EnableProperty, ControlFlags;
        public Guid Source;
        public IntPtr Descriptor;
        public uint Count;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct Startup {
        public int Size;
        public IntPtr Reserved, Desktop, Title;
        public int X,Y,Width,Height,XChars,YChars,Fill,Flags;
        public short Show, ReservedBytes;
        public IntPtr ReservedData, Input, Output, Error;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct Child {
        public IntPtr Process, Thread;
        public uint Pid, Tid;
    }
    [DllImport("advapi32",CharSet=CharSet.Unicode)]
    static extern int StartTraceW(out ulong session, string name, IntPtr props);
    [DllImport("advapi32")]
    static extern int EnableTraceEx2(ulong session, ref Guid provider, uint operation, byte level,
        ulong any, ulong all, uint timeout, ref Parameters parameters);
    [DllImport("advapi32",CharSet=CharSet.Unicode)]
    static extern int ControlTraceW(ulong session, string name, IntPtr props, uint operation);
    [DllImport("kernel32",CharSet=CharSet.Unicode,SetLastError=true)]
    static extern bool CreateProcessW(string exe, IntPtr command, IntPtr p, IntPtr t, bool inherit,
        uint flags, IntPtr environment, string cwd, ref Startup startup, out Child child);
    [DllImport("kernel32")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32",SetLastError=true)] static extern uint ResumeThread(IntPtr t);
    [DllImport("kernel32")] static extern uint WaitForSingleObject(IntPtr h, uint milliseconds);
    [DllImport("kernel32")] static extern bool GetExitCodeProcess(IntPtr p, out uint code);
    [DllImport("kernel32")] static extern bool TerminateProcess(IntPtr p, uint code);
    [DllImport("kernel32",CharSet=CharSet.Unicode)]
    static extern uint QueryDosDeviceW(string drive, StringBuilder buffer, int size);
    [DllImport("user32",CharSet=CharSet.Unicode)]
    static extern IntPtr FindWindowW(string cls, string title);
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32",SetLastError=true)]
    static extern bool PostMessageW(IntPtr h, uint msg, IntPtr w, IntPtr l);

    readonly string name = "LM-QA-" + Guid.NewGuid().ToString("N");
    [UnmanagedFunctionPointer(CallingConvention.Winapi)]
    delegate void ETWEvent(IntPtr record);
    [StructLayout(LayoutKind.Explicit, Size=448)]
    struct EventLogfile {
        [FieldOffset(8)] public IntPtr LoggerName;
        [FieldOffset(28)] public uint ProcessMode;
        [FieldOffset(424)] public IntPtr RecordCallback;
    }
    [DllImport("advapi32",CharSet=CharSet.Unicode,SetLastError=true)]
    static extern ulong OpenTraceW(ref EventLogfile props);
    [DllImport("advapi32")]
    static extern int ProcessTrace(ref ulong h, uint count, IntPtr start, IntPtr end);
    [DllImport("advapi32")]
    static extern int CloseTrace(ulong h);
    ETWEvent callback;
    readonly bool metadataOnly;
    KernelAuditReader target;
    public int StackProviders {get;private set;}
    Thread consumer;
    int processing;
    ulong listener = ulong.MaxValue;
    IntPtr loggerName;
    void Listen(KernelAuditReader reader) {
        target=reader;
        loggerName = Marshal.StringToHGlobalUni(name);
        callback=metadataOnly ? reader.AcceptContext : reader.Accept;
        var log=new EventLogfile { LoggerName=loggerName, ProcessMode=0x10000100,
            RecordCallback=Marshal.GetFunctionPointerForDelegate(callback) };
        listener=OpenTraceW(ref log);
        if (listener==ulong.MaxValue) throw new Win32Exception(Marshal.GetLastWin32Error());
        consumer=new Thread(()=> processing=ProcessTrace(ref listener,1,IntPtr.Zero,IntPtr.Zero)){IsBackground=true};
        consumer.Start();
    }
    void Finish() {
        if (listener==ulong.MaxValue) return;
        bool joined=consumer!=null && consumer.Join(10000);
        int closed=CloseTrace(listener);
        GC.KeepAlive(callback);
        if (!joined) throw new TimeoutException("ETW consumer did not drain");
        Check(processing,"ProcessTrace");
        Check(closed,"CloseTrace");
        listener=ulong.MaxValue;
    }
    readonly Guid source = Guid.NewGuid();
    Child child;
    ulong session;
    bool active;
    public uint Pid => child.Pid;
    public int Lost { get; private set; }
    public int BuffersWritten { get; private set; }
    public bool Wrapped => BuffersWritten >= MaxMiB * 1024 / BufferKB;
    public bool SawBootstrap { get; private set; }
    public bool SawMain { get; private set; }

    public static void CheckLayout() {
        if (Marshal.SizeOf<StartupEx>()!=112 || Marshal.SizeOf<Inherit>()!=24)
            throw new PlatformNotSupportedException("Unexpected pipe layout");
        if (IntPtr.Size != 8 || Marshal.SizeOf<EventLogfile>() != 448 || Marshal.SizeOf<Descriptor>() != 16 ||
            Marshal.SizeOf<Parameters>() != 48 || Marshal.SizeOf<Startup>() != 104)
            throw new PlatformNotSupportedException("Unexpected ETW layout");
    }
    public static string Device(string drive) {
        var value = new StringBuilder(1024);
        return QueryDosDeviceW(drive,value,value.Capacity) != 0 ? value.ToString() : "";
    }
    LauncherKernelAudit(bool metadata) {
        CheckLayout();
        if (Environment.GetEnvironmentVariable("GITHUB_ACTIONS") != "true" ||
            Environment.GetEnvironmentVariable("RUNNER_ENVIRONMENT") != "github-hosted")
            throw new InvalidOperationException("Hosted runner only");
        metadataOnly=metadata;
    }
    public LauncherKernelAudit(string exe) : this(false) {
        var info = new Startup { Size = Marshal.SizeOf<Startup>(), Flags = 1, Show = 0 };
        // Retain the process handle until the trace is stopped. Do not start
        // executing code before both providers have accepted their PID filter.
        if (!CreateProcessW(exe,IntPtr.Zero,IntPtr.Zero,IntPtr.Zero,false,4,IntPtr.Zero,
            Path.GetDirectoryName(exe),ref info,out child))
            throw new Win32Exception(Marshal.GetLastWin32Error());
    }
    IntPtr Properties() {
        // WNODE_HEADER = 48 bytes; reserve generous output slots for STOP.
        byte[] data = new byte[Header + 4096];
        void Put(int offset, int value) => BitConverter.GetBytes(value).CopyTo(data,offset);
        Put(0,data.Length);
        source.ToByteArray().CopyTo(data,24);
        Put(40,1);        // QPC
        Put(44,0x20000);  // WNODE_FLAG_TRACED_GUID
        Put(48,BufferKB); Put(52,32); Put(56,128);
        Put(64,metadataOnly ? 0x02000100 : 0x100); Put(68,1); // realtime only
        // An independent, temporary SystemTraceProvider session. No process
        // census, loaded images, command lines, regular-file reads or stacks.
        if (metadataOnly) Put(72,0x10020300); // DiskIO + DiskFileIO + Registry, no SysConfig
        Put(116,Header);
        Encoding.Unicode.GetBytes(name).CopyTo(data,Header);
        var ptr = Marshal.AllocHGlobal(data.Length);
        Marshal.Copy(data,0,ptr,data.Length);
        return ptr;
    }
    static void Check(int code, string action) {
        if (code != 0) throw new Win32Exception(code, action + " (Win32 " + code + ")");
    }
    void Enable(Guid provider, ulong keywords, params short[] events) {
        bool evidenceOnly=provider==ImageProvider || provider==CapiProvider;
        var ids = Marshal.AllocHGlobal(8);
        var eventList = Marshal.AllocHGlobal(4+2*events.Length);
        var filter = Marshal.AllocHGlobal(48);
        var stack = Marshal.AllocHGlobal(6);
        try {
            Marshal.WriteInt32(ids,0,evidenceOnly ? checked((int)child.Pid) : Environment.ProcessId);
            Marshal.WriteInt32(ids,4,checked((int)child.Pid));
            Marshal.StructureToPtr(new Descriptor {Ptr=(ulong)ids.ToInt64(),Size=evidenceOnly ? 4U : 8U,
                Type=0x80000004}, filter,false); // EVENT_FILTER_TYPE_PID
            // Scope and event filters are cumulative. Kernel-File's shared
            // FILEIO keyword would otherwise request all reads, queries,
            // directory enumeration and operation-end notifications as well.
            Marshal.WriteByte(eventList,0,1);
            Marshal.WriteByte(eventList,1,0);
            Marshal.WriteInt16(eventList,2,checked((short)events.Length));
            Marshal.Copy(events,0,eventList+4,events.Length);
            Marshal.StructureToPtr(new Descriptor {Ptr=(ulong)eventList.ToInt64(),
                Size=(uint)(4+events.Length*2),Type=0x80000200},filter+16,false);
            if (evidenceOnly) {
                var evidence=new Parameters { Version=2, Source=source, Descriptor=filter, Count=2 };
                Check(EnableTraceEx2(session,ref provider,1,5,keywords,0,5000,ref evidence),"Enable "+provider);
                return;
            }
            Marshal.WriteByte(stack,0,1);
            Marshal.WriteByte(stack,1,0);
            Marshal.WriteInt16(stack,2,1);
            Marshal.WriteInt16(stack,4,(short)(provider==FileProvider ? 16 : 5));
            Marshal.StructureToPtr(new Descriptor {Ptr=(ulong)stack.ToInt64(),
                Size=6,Type=0x80001000},filter+32,false);
            var p = new Parameters { Version=2, Source=source, Descriptor=filter, Count=3, EnableProperty=4 };
            int result=EnableTraceEx2(session,ref provider,1,5,keywords,0,5000,ref p);
            if (result==0) StackProviders++;
            else {
                // Stack annotations are optional. PID and event-ID filters
                // are mandatory, even on kernels lacking stackwalk support.
                p.Count=2;
                p.EnableProperty=0;
                Check(EnableTraceEx2(session,ref provider,1,5,keywords,0,5000,ref p),"Enable " + provider);
            }
        } finally {
            Marshal.FreeHGlobal(filter);
            Marshal.FreeHGlobal(stack);
            Marshal.FreeHGlobal(eventList);
            Marshal.FreeHGlobal(ids);
        }
    }
    public void Start(KernelAuditReader reader) {
        var props = Properties();
        try {
            Check(StartTraceW(out session,name,props),"StartTrace");
            active = true;
        } finally { Marshal.FreeHGlobal(props); }
        Listen(reader);
        if (metadataOnly) return;
        Enable(FileProvider,0x1eb0,10,11,12,13,14,16,17,18,19,26,27,28,29,30,31,33);
        Enable(RegistryProvider,0xf745,1,2,3,4,5,6,7,11,13,15);
        Enable(ImageProvider,0x40,5,6); // ImageLoad / ImageUnload, no process census
        Enable(CapiProvider,0x1f,10,11,50,51,52,53); // header-only interval evidence
        Thread.Sleep(250);
    }
    public LauncherKernelAudit StartContext() {
        if (!active || metadataOnly || target==null) throw new InvalidOperationException("No subject");
        var aux = new LauncherKernelAudit(true);
        try { aux.Start(target); return aux; }
        catch { aux.Dispose(); throw; }
    }
    public void Flush() {
        var props = Properties();
        try { Check(ControlTraceW(session,null,props,3),"ControlTrace FLUSH"); }
        finally { Marshal.FreeHGlobal(props); }
    }
    public void Stop() {
        if (!active) return;
        var props = Properties();
        try {
            Check(ControlTraceW(session,null,props,1),"ControlTrace STOP");
            active = false;
            Finish();
            Lost = Marshal.ReadInt32(props,88) + Marshal.ReadInt32(props,96) + Marshal.ReadInt32(props,100);
            BuffersWritten = Marshal.ReadInt32(props,92);
        } finally { Marshal.FreeHGlobal(props); }
    }
    bool Owned(IntPtr hwnd) => hwnd != IntPtr.Zero &&
        GetWindowThreadProcessId(hwnd,out var pid) != 0 && pid == child.Pid;
    public void Run() {
        if (!active || ResumeThread(child.Thread)==uint.MaxValue)
            throw new InvalidOperationException("No active trace or resume failed");
        var clock = Stopwatch.StartNew();
        long next=0;
        const string main = "LANMinecraft.Rust.MainWindow";
        while (clock.Elapsed.TotalSeconds < 110) {
            if (WaitForSingleObject(child.Process,100) != 258)
                throw new InvalidOperationException("Launcher exited before its first window");
            if (clock.ElapsedMilliseconds>=next) {
                target.ObserveModules();
                next=clock.ElapsedMilliseconds+1000;
            }
            SawBootstrap |= Owned(FindWindowW("LANMinecraft.BootstrapPreparation",null));
            var window = FindWindowW(main,"LANMinecraft");
            if (!Owned(window)) continue;
            SawMain = true;
            target.ObserveModules();
            if (WaitForSingleObject(child.Process,8000) != 258 || !Owned(window) ||
                !PostMessageW(window,0x10,IntPtr.Zero,IntPtr.Zero))
                throw new InvalidOperationException("Unable to close owned window");
            if (WaitForSingleObject(child.Process,25000)!=0 ||
                !GetExitCodeProcess(child.Process,out uint exit) || exit!=0)
                throw new InvalidOperationException("Launcher did not exit normally");
            return;
        }
        throw new TimeoutException("No launcher window during bounded interval");
    }
    public void Dispose() {
        try {
            if (child.Process != IntPtr.Zero && WaitForSingleObject(child.Process,0)==258) {
                TerminateProcess(child.Process,1223);
                WaitForSingleObject(child.Process,5000);
            }
            Stop();
        } finally {
            if (loggerName!=IntPtr.Zero) {
                Marshal.FreeHGlobal(loggerName);
                loggerName=IntPtr.Zero;
            }
            if (child.Process!=IntPtr.Zero) CloseHandle(child.Process);
            if (child.Thread!=IntPtr.Zero) CloseHandle(child.Thread);
            child = default;
        }
    }
}

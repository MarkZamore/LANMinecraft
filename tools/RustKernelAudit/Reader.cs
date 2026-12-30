using System;
using System.Runtime.InteropServices;
using System.Collections.Generic;
using System.Diagnostics;
using System.Diagnostics.Eventing.Reader;
using System.IO;
using System.Linq;
using System.Text.RegularExpressions;

public sealed class KernelAuditReader {
    readonly int subject, control;
    readonly string root, token;
    readonly Dictionary<string,string> devices = new(StringComparer.OrdinalIgnoreCase);
    readonly Dictionary<(int,string),string> objects = new(), keys = new(), names = new();
    readonly Dictionary<string,int> opened = new();
    readonly Dictionary<string,List<int>> pending = new();
    int sequence;
    public int ResolvedByFileKey {get;private set;}
    public int PendingKeyWrites => pending.Values.Sum(items=>items.Count);
    readonly Dictionary<(Guid,int,int),Dictionary<string,int>> fields = new();
    readonly HashSet<string> probes = new();
    public Dictionary<string,int> Counts {get;} = new();
    public Dictionary<string,int> OutsideScope {get;} = new();
    public Dictionary<string,int> Diagnostics {get;} = new();
    public Dictionary<string,int> StackFamilies {get;} = new();
    public Dictionary<string,int> Evidence {get;} = new();
    readonly Dictionary<(int,int),Stack<(long start,List<(string category,long time)> writes)>> intervals = new();
    static string Activity(int id) => id switch { 10=>"chain",50=>"cache",52=>"wire",_=>"unknown" };
    static (int,int) Slot(int thread,int id) => (thread,id);
    void Capi(int thread,int id,long time) {
        if (id is not (10 or 11 or 50 or 51 or 52 or 53)) return;
        int start=id&~1;
        string family=Activity(start);
        var slot=Slot(thread,start);
        if (!intervals.TryGetValue(slot,out var stack)) intervals[slot]=stack=new();
        Add(Evidence,"capi/"+family+(id==start?"/start":"/stop"));
        if (id==start) { stack.Push((time,new())); return; }
        if (!stack.TryPop(out var interval)) { Add(Evidence,"capi/"+family+"/unmatched-end"); return; }
        foreach (var write in interval.writes) {
            if (interval.start<=write.time && write.time<=time)
                Add(Evidence,"bracket/"+family+"/"+write.category);
            else Add(Evidence,"capi/out-of-order");
        }
    }
    void Bracket(int thread,long time,string category) {
        foreach (int id in new[]{10,50,52})
            if (intervals.TryGetValue(Slot(thread,id),out var stack) && stack.TryPeek(out var span))
                span.writes.Add((category,time));
    }
    public int PendingIntervals => intervals.Values.Sum(s=>s.Count);
    readonly Dictionary<long,(int length,string family)> images = new();
    readonly HashSet<string> unknownObjects = new(), unknownKeys = new();
    readonly HashSet<(string,string)> controlPaging = new();
    readonly Dictionary<(string,string),int> subjectPaging = new();
    public int SharedPagingPairs => subjectPaging.Keys.Count(controlPaging.Contains);
    public int SharedPagingWrites => subjectPaging.Where(p=>controlPaging.Contains(p.Key)).Sum(p=>p.Value);
    public int UnknownObjects => unknownObjects.Count;
    public int UnknownKeys => unknownKeys.Count;
    public int ContextErrors {get;private set;}
    public int ContextProduct {get;private set;}
    public int RundownItems {get;private set;}
    public int MatchedMetadata {get;private set;}
    public Dictionary<string,int> ContextCounts {get;} = new();
    public int ModuleSamples {get;private set;}
    public bool ModuleSampleUnavailable {get;private set;}
    public string[] ProofNames => probes.OrderBy(s=>s).ToArray();
    public int OtherPid {get;private set;}
    public int UnknownSchema {get;private set;}
    public int SubjectEvents {get;private set;}
    public int SubjectFileWrites {get;private set;}
    public int SubjectRegistryEvents {get;private set;}
    public int ProductOutside {get;private set;}
    public int RequiresReview {get;private set;}
    public int Proofs => probes.Count;
    static readonly Guid fileIo = new("90cbdc39-4a3e-11d1-84f4-0000f80464e3");
    static readonly Guid registryIo = new("ae53722e-c863-11d2-8659-00c04fa321a1");
    readonly Dictionary<long,string> kcb = new();
    readonly Dictionary<long,string> openedKeys = new();
    readonly Dictionary<long,int> pendingKcb = new();
    // Separate lists for the two consumer threads. Read the joined evidence
    // only after both ETW sessions have drained. Pointers never leave memory.
    readonly List<(int thread,long time,string stack)> valueStacks = new();
    readonly List<(int thread,long time,long kcb,string category)> valueContext = new();
    public Dictionary<string,int> ValueOwners {
        get {
            // ProcessTrace converts both session clocks to 100 ns units.
            // Accept a unique pair in BOTH directions, same PID and thread,
            // within 10 ms. Ambiguity is explicit, never resolved by order.
            var result=new Dictionary<string,int>();
            foreach (var entry in valueContext) {
                var matches=valueStacks.Where(s=>s.thread==entry.thread &&
                    Math.Abs(s.time-entry.time)<=100000).ToArray();
                string label="no-match";
                if (matches.Length>0)
                    label=matches.Length==1 && valueContext.Count(c=>c.thread==entry.thread &&
                        Math.Abs(c.time-matches[0].time)<=100000)==1 ? matches[0].stack : "ambiguous";
                Add(result,entry.category+"/"+label);
            }
            return result;
        }
    }
    void FinishKcb(long id,string category) {
        for(int i=0;i<valueContext.Count;i++) {
            var item=valueContext[i];
            if (item.kcb==id && id!=0)
                valueContext[i]=(item.thread,item.time,0,category);
        }
    }
    readonly Dictionary<string,int> pendingKeyNames = new();
    readonly Dictionary<string,HashSet<string>> rundown = new();
    readonly Dictionary<(string,string),int> externalPairs = new();
    public Dictionary<string,int> PagingMatches => Matches(subjectPaging);
    readonly HashSet<string> expiredExternal = new();
    bool Expired((string,string) pair) =>
        expiredExternal.Contains(pair.Item1) || expiredExternal.Contains(pair.Item2);
    public Dictionary<string,int> ExternalMatches => Matches(externalPairs,true);
    public Dictionary<string,int> ExternalDetails {get;} = new();
    Dictionary<string,int> Matches(Dictionary<(string,string),int> requests,bool external=false) {
        var result=new Dictionary<string,int>();
        // Both FileObject and FileKey can have *the same* rundown
        // entry. Count each origin request only once, also on conflict.
        foreach (var pair in requests) {
            var families=new HashSet<string>();
            if (rundown.TryGetValue(pair.Key.Item1,out var a)) families.UnionWith(a);
            if (rundown.TryGetValue(pair.Key.Item2,out var b)) families.UnionWith(b);
            string label=families.Count switch {
                0 => "unmatched", 1 => families.First(), _ => "ambiguous"
            };
            if (external && Expired(pair.Key)) label="lifetime-ended";
            Add(result,label,pair.Value);
        }
        return result;
    }
    public int PendingKcb => pendingKcb.Values.Sum();
    readonly HashSet<string> evidence = new();
    volatile bool primaryDrained;
    public void PrepareRundown() {
        foreach (var pair in subjectPaging.Keys.Concat(externalPairs.Keys.Where(p=>!Expired(p)))) {
            if (Valid(pair.Item1)) evidence.Add(pair.Item1);
            if (Valid(pair.Item2)) evidence.Add(pair.Item2);
        }
        primaryDrained=true;
    }
    // Classic FileIo_Name has one pointer, then a UTF-16 name. Compare just
    // the pointer before accessing the name. Do not build a machine file map.
    static string PayloadName(IntPtr data,int size,int offset) {
        if (size<=offset) return "";
        return (Marshal.PtrToStringUni(data+offset,(size-offset)/2) ?? "").TrimEnd('\0').ToLowerInvariant();
    }
    static string MetadataCategory(string path) {
        string p = "\\"+path.Trim('\\')+"\\";
        foreach (var marker in new[]{@"$logfile",@"$mft",@"$mftmirr",@"$bitmap",@"$extend",
            @"$secure",@"$volume",@"$attrdef",@"$boot",@"$badclus",@"$upcase",@"$usnjrnl",
            @"$txflog",@"$objid",@"$quota",@"$reparse","pagefile.sys","swapfile.sys","ntuser.dat",
            "usrclass.dat",@"windows\system32\config"})
            if (p.Contains("\\"+marker+"\\") || p.Contains("\\"+marker+":")) return marker.Replace('\\','/');
        return "unclassified";
    }
    public void AcceptContext(IntPtr record) {
        try {
            Guid provider=Marshal.PtrToStructure<Guid>(record+24);
            int op=Marshal.ReadByte(record,45);
            if (provider==fileIo && op==36) {
                RundownItems++;
                if (!primaryDrained || evidence.Count==0) return;
                int length=(ushort)Marshal.ReadInt16(record,86);
                IntPtr buffer=Marshal.ReadIntPtr(record,96);
                if (length<=8 || buffer==IntPtr.Zero || (Marshal.ReadInt16(record,4)&32)!=0) return;
                string observed=unchecked((ulong)Marshal.ReadInt64(buffer)).ToString();
                if (!evidence.Contains(observed)) return;
                string name=PayloadName(buffer,length,8);
                var family=MetadataCategory(name);
                if (family=="unclassified" && name!="") family=Area(name)+"/"+PathClass(name);
                MatchedMetadata++;
                Add(ContextCounts,"rundown/"+family);
                if (!rundown.TryGetValue(observed,out var knownFamilies)) rundown[observed]=knownFamilies=new();
                knownFamilies.Add(family);
                return;
            }
            if (provider!=registryIo || op is not (10 or 11 or 14 or 22 or 23 or 24 or 25 or 27)) return;
            int owner=Marshal.ReadInt32(record,12);
            bool own=owner==subject;
            // The KCB rundown can use a system header. Inspect the fixed
            // identity only and require an earlier target SetValue before
            // consulting such metadata. Ignore ordinary non-target activity.
            if (!own && ((owner>0 && owner!=4 && owner!=control) ||
                op is not (22 or 23 or 24 or 25) || pendingKcb.Count==0)) return;
            int size=(ushort)Marshal.ReadInt16(record,86);
            IntPtr data=Marshal.ReadIntPtr(record,96);
            if (size<24 || data==IntPtr.Zero || Marshal.ReadByte(record,42)!=2 ||
                (Marshal.ReadInt16(record,4)&32)!=0) { ContextErrors++; return; }
            // Registry_TypeGroup1, version 2, native 64-bit handle.
            long id=Marshal.ReadInt64(data,16);
            if (!own && !pendingKcb.ContainsKey(id)) return;
            Add(ContextCounts,"registry/metadata/op-"+op);
            if (op==14) {
                // The string field on SetValue may denote a value rather
                // than a key. Never read it. Require a prior same-PID key.
                if (Marshal.ReadInt32(data,8)!=0) return;
                string mapped=kcb.TryGetValue(id,out var a) ? "kcb/"+a :
                    openedKeys.TryGetValue(id,out var b) ? "open/"+b : "unresolved";
                if (mapped.EndsWith("/product")) ContextProduct++;
                Add(ContextCounts,"registry/set-value/"+mapped);
                bool pending=mapped=="unresolved" || mapped.StartsWith("open/relative/");
                valueContext.Add((Marshal.ReadInt32(record,8),Marshal.ReadInt64(record,16),pending?id:0,mapped));
                if (id==0) Add(ContextCounts,"registry/null-kcb");
                else if (pending)
                    pendingKcb[id]=pendingKcb.GetValueOrDefault(id)+1;
                return;
            }
            if (id==0 || (op is 10 or 11 && Marshal.ReadInt32(data,8)!=0)) return;
            string path = PayloadName(data,size,24);
            bool absolute=path.StartsWith(@"\registry\");
            string category=Family(path);
            if ((path+"\\").Contains(@"\software\lanminecraft\") ||
                (path+"\\").Contains(@"\software\markzamore\lanminecraft\")) category="product";
            string scope=absolute ? "absolute" : path=="" ? "empty" : "relative";
            Add(ContextCounts,"registry/name/"+scope);
            if (pendingKcb.TryGetValue(id,out int waiting)) {
                if (absolute && op is 22 or 23 or 24 or 25 or 27) {
                    Add(ContextCounts,"registry/late-kcb/"+op+"/"+category,waiting);
                    FinishKcb(id,category);
                    if (category=="product") ContextProduct+=waiting;
                    pendingKcb.Remove(id);
                } else if (op==23) {
                    Add(ContextCounts,"registry/deleted-unresolved",waiting);
                    FinishKcb(id,"deleted-unresolved");
                    pendingKcb.Remove(id);
                }
            }
            if (op==23) { kcb.Remove(id); openedKeys.Remove(id); return; }
            if (op==27) { openedKeys.Remove(id); return; }
            if (!own || path=="") return;
            if (op is 22 or 24 or 25) {
                if (absolute) kcb[id]=category;
            } else openedKeys[id]=absolute ? category : "relative/"+category;
        } catch (Exception) {ContextErrors++;}
    }
    // Fixed names only. A stack frame indicates the presence of a module
    // in a request, never exclusive ownership of a path or its contents.
    static readonly string[] modules = {
        "cryptnet.dll","crypt32.dll","wintrust.dll","winhttp.dll","wininet.dll","schannel.dll",
        "steam_api64.dll","dwrite.dll","d2d1.dll","d3d11.dll","dxgi.dll","imm32.dll",
        "msctf.dll","combase.dll","ole32.dll","shell32.dll","shcore.dll","user32.dll",
        "gdi32full.dll","uxtheme.dll","ncrypt.dll","bcrypt.dll","ws2_32.dll","wsock32.dll",
        "dnsapi.dll","sechost.dll","profapi.dll","textinputframework.dll","inputhost.dll",
        "twinapi.appcore.dll","windows.storage.dll","apphelp.dll","acgenral.dll","userenv.dll",
        "comctl32.dll","directmanipulation.dll","dcomp.dll","explorerframe.dll","shlwapi.dll",
        "shfolder.dll","iertutil.dll","propsys.dll","mswsock.dll","netapi32.dll",
        "cryptsp.dll","rsaenh.dll","version.dll","clbcatq.dll","advapi32.dll","kernelbase.dll",
        "kernel32.dll","ntdll.dll","lanminecraft.exe"
    };
    public void ObserveModules() {
        try {
            using var process=Process.GetProcessById(subject);
            var table=new Dictionary<long,(int,string)>();
            foreach (ProcessModule m in process.Modules) {
                var family=Array.Find(modules,x=>String.Equals(x,m.ModuleName,StringComparison.OrdinalIgnoreCase));
                if (family!=null) table[m.BaseAddress.ToInt64()]=(m.ModuleMemorySize,family);
            }
            lock(images) foreach(var e in table) images[e.Key]=e.Value;
            ModuleSamples++;
        } catch (Exception) { ModuleSampleUnavailable=true; }
    }
    void SummarizeStack(IntPtr record,string category) {
        Bracket(Marshal.ReadInt32(record,8),Marshal.ReadInt64(record,16),category);
        int count=(ushort)Marshal.ReadInt16(record,84);
        var extra=Marshal.ReadIntPtr(record,88);
        var label="absent";
        if (count>0 && count<1024 && extra!=IntPtr.Zero) {
            for(int i=0;i<count;i++) {
                var item=extra+16*i;
                if (Marshal.ReadInt16(item,2)!=6) continue; // EVENT_HEADER_EXT_TYPE_STACK_TRACE64
                int size=(ushort)Marshal.ReadInt16(item,6);
                var addresses=Marshal.ReadIntPtr(item,8);
                if (addresses==IntPtr.Zero || size<16) continue;
                label="no-user-address";
                var frames=new HashSet<string>();
                lock (images) {
                    for(int j=8;j+8<=size;j+=8) {
                        long address=Marshal.ReadInt64(addresses,j);
                        if (address<=0) continue;
                        label="no-known-frame";
                        foreach(var e in images)
                            if (address>=e.Key && address-e.Key<e.Value.length) frames.Add(e.Value.family);
                    }
                }
                if (frames.Count>0) label=String.Join("+",modules.Where(frames.Contains));
                break;
            }
        }
        Add(StackFamilies,category+"/"+label);
        if (category.StartsWith("registry/"))
            valueStacks.Add((Marshal.ReadInt32(record,8),Marshal.ReadInt64(record,16),label));
    }
    public KernelAuditReader(int subjectPid, int controlPid, string install, string probeToken) {
        subject=subjectPid; control=controlPid;
        token=probeToken.ToLowerInvariant();
        root=install.ToLowerInvariant().TrimEnd('\\')+"\\";
        foreach (var drive in new[]{install.Substring(0,2), Environment.SystemDirectory.Substring(0,2)}) {
            string device = LauncherKernelAudit.Device(drive);
            if (device.Length>0) devices[device.ToLowerInvariant()+"\\"]=drive.ToLowerInvariant()+"\\";
        }
        Load("Microsoft-Windows-Kernel-File");
        Load("Microsoft-Windows-Kernel-Registry");
        Load("Microsoft-Windows-Kernel-Process");
    }
    void Load(string name) {
        using var metadata = new ProviderMetadata(name);
        foreach (var item in metadata.Events) {
            if (String.IsNullOrEmpty(item.Template)) continue;
            var index = new Dictionary<string,int>();
            foreach (Match match in Regex.Matches(item.Template,"\\bname=\"([\\w]+)\""))
                index[match.Groups[1].Value] = index.Count;
            fields[(metadata.Id,(int)item.Id,item.Version)] = index;
        }
    }
    [StructLayout(LayoutKind.Sequential)]
    struct PropertyAddress {
        public ulong Name;
        public uint ArrayIndex, Reserved;
    }
    [DllImport("tdh")]
    static extern uint TdhGetPropertySize(IntPtr record, uint contexts, IntPtr context,
        uint count, ref PropertyAddress field, out uint size);
    [DllImport("tdh")]
    static extern uint TdhGetProperty(IntPtr record, uint contexts, IntPtr context,
        uint count, ref PropertyAddress field, uint size, [Out] byte[] buffer);

    static string Value(IntPtr record, string name) {
        IntPtr n = Marshal.StringToHGlobalUni(name);
        try {
            var address = new PropertyAddress {Name=(ulong)n.ToInt64(),ArrayIndex=uint.MaxValue};
            uint code=TdhGetPropertySize(record,0,IntPtr.Zero,1,ref address,out var size);
            if (code!=0) throw new System.ComponentModel.Win32Exception((int)code);
            if (size>65536) throw new InvalidDataException("TDH size");
            if (size==0) return "";
            byte[] data = new byte[size];
            code=TdhGetProperty(record,0,IntPtr.Zero,1,ref address,size,data);
            if (code!=0) throw new System.ComponentModel.Win32Exception((int)code);
            if (name is "FileName" or "FilePath" or "KeyName" or "BaseName" or "RelativeName" or "ValueName" or "ImageName")
                return System.Text.Encoding.Unicode.GetString(data).TrimEnd('\0').ToLowerInvariant();
            return data.Length switch {
                4 => BitConverter.ToUInt32(data).ToString(),
                8 => BitConverter.ToUInt64(data).ToString(),
                _ => throw new InvalidDataException("TDH number")
            };
        } finally { Marshal.FreeHGlobal(n); }
    }
    public int DroppedHeaders {get;private set;}
    public int AcceptedHeaders {get;private set;}
    public int BadDecode {get;private set;}
    public void Accept(IntPtr record) {
        try {
            Guid provider = Marshal.PtrToStructure<Guid>(record+24);
            bool file = provider == LauncherKernelAudit.FileProvider;
            bool image = provider==LauncherKernelAudit.ImageProvider;
            bool capi = provider==LauncherKernelAudit.CapiProvider;
            if (!file && !image && !capi && provider != LauncherKernelAudit.RegistryProvider) return;
            int pid = Marshal.ReadInt32(record,12);
            int id = (ushort)Marshal.ReadInt16(record,40);
            if (pid != subject && (pid != control || image || capi)) {
                DroppedHeaders++;
                var scope = pid<=0 ? "no-pid" : pid==4 ? "system" : "other";
                Add(OutsideScope,(file ? "file/" : image ? "image/" : capi ? "capi/" : "registry/")+id+"/"+scope);
                return;
            }
            if (++AcceptedHeaders>500000) { BadDecode++; return; }
            Decode(record,provider,file,id);
        } catch (System.ComponentModel.Win32Exception error) {
            BadDecode++;
            Add(Diagnostics,"decode/Win32-"+error.NativeErrorCode);
        } catch (Exception error) {
            BadDecode++;
            Add(Diagnostics,"decode/"+error.GetType().Name);
        }
    }
    void Decode(IntPtr record, Guid provider, bool file, int id) {
        int pid = Marshal.ReadInt32(record,12);
        if (pid!=subject && pid!=control) { OtherPid++; return; }
        if (provider==LauncherKernelAudit.ImageProvider || provider==LauncherKernelAudit.CapiProvider) {
            if (pid!=subject) { OtherPid++; return; }
            if (provider==LauncherKernelAudit.CapiProvider) {
                // Deliberately do not decode the XML, URLs, certificates
                // or other data. Only PID, TID, type and timestamp matter.
                Capi(Marshal.ReadInt32(record,8),id,Marshal.ReadInt64(record,16));
            } else if (id is 5 or 6) {
                if (!fields.TryGetValue((provider,id,Marshal.ReadByte(record,42)),out var schema) ||
                    !schema.ContainsKey("ProcessID") || !schema.ContainsKey("ImageBase") ||
                    !schema.ContainsKey("ImageName") || !schema.ContainsKey("ImageSize")) {
                    UnknownSchema++; return;
                }
                if (Value(record,"ProcessID")!=subject.ToString()) { Add(Evidence,"image/foreign-body"); return; }
                long addr=long.Parse(Value(record,"ImageBase"));
                Add(Evidence,id==5?"image/load":"image/unload");
                lock(images) {
                    images.Remove(addr);
                    if (id==5) {
                        string name=Path.GetFileName(Value(record,"ImageName"));
                        if (Array.IndexOf(modules,name)>=0) {
                            images[addr]=(int.Parse(Value(record,"ImageSize")),name);
                            Add(Evidence,"image/known");
                        }
                    }
                }
            }
            return;
        }
        if (pid==subject) {
            SubjectEvents++;
            if (!file) SubjectRegistryEvents++;
        }
        if (file && id is not (10 or 11 or 12 or 13 or 14 or 16 or 17 or 18 or 19 or 26 or 27 or 28 or 29 or 30 or 31 or 33)) return;
        if (!file && id is not (1 or 2 or 3 or 4 or 5 or 6 or 7 or 11 or 13 or 15)) return;
        if (!fields.TryGetValue((provider,id,Marshal.ReadByte(record,42)),out var map)) {
            UnknownSchema++; return;
        }
        string Field(string n) => map.ContainsKey(n) ? Value(record,n) : "";
        if (file) {
            string name = Field("FileName");
            if (name=="") name=Field("FilePath");
            FileEvent(pid,id,Field("FileObject"),Field("FileKey"),name,Field("InfoClass"),Field("IOFlags"),record);
        } else {
            if (pid==subject && id==11) Add(Diagnostics,"registry/set-info/class-"+Field("InfoClass"));
            RegistryEvent(pid,id,Field("KeyObject"),Field("KeyName"),Field("BaseName"),
                Field("RelativeName"),pid==control && id==5 ? Field("ValueName") : "",Field("Status"),
                Field("Disposition"),Field("BaseObject"),record);
        }
    }
    static void Add(Dictionary<string,int> dict,string kind,int amount=1) {
        dict.TryGetValue(kind,out int n);
        dict[kind]=n+amount;
    }
    void Count(string kind) => Add(Counts,kind);
    static bool Valid(string id) => !String.IsNullOrEmpty(id) && id!="0" && id!="0x0";
    string Area(string path) {
        if (path.StartsWith(@"\??\")) path=path.Substring(4);
        else if (path.StartsWith(@"\\?\")) path=path.Substring(4);
        foreach (var d in devices)
            if (path.StartsWith(d.Key,StringComparison.Ordinal)) {path=d.Value+path.Substring(d.Key.Length);break;}
        if (path.StartsWith(root,StringComparison.Ordinal)) {
            var rest=path.Substring(root.Length);
            if (rest=="minecraft" || rest.StartsWith("minecraft\\")) {
                foreach (string section in new[]{"personal","launcher","packs","worlds"})
                    if ((rest+"\\").StartsWith("minecraft\\"+section+"\\")) return "Minecraft/"+section;
                return "Minecraft/other";
            }
            return "installation-outside-Minecraft";
        }
        if (path=="") return "unresolved";
        if (path.StartsWith(@"\device\namedpipe\") || path.StartsWith(@"\device\afd") ||
            path.StartsWith(@"\device\con") || path.StartsWith(@"\device\null")) return "device";
        if (path.Contains(@"\lanminecraft\") || path.EndsWith(@"\lanminecraft.exe")) return "external-product-name";
        if (path.Contains(@"\d3dscache\") || path.Contains(@"\nvidia\") || path.Contains(@"\amd\")) return "external-GPU";
        if (path.Contains(@"\temp\")) return "external-Temp";
        if (path.Contains(@"\programdata\")) return "external-ProgramData";
        if (path.Contains(@"\appdata\")) {
            var branch = path.Contains(@"\appdata\locallow\") ? "LocalLow" :
                path.Contains(@"\appdata\roaming\") ? "Roaming" : "Local";
            return "external-AppData/"+branch+"/"+Family(path);
        }
        if (path.Contains(@"\documents\")) return "external-Documents";
        if (path.Contains(@"\windows\")) return "external-Windows";
        return "external-other";
    }
    // Return only constant public component names, never a dynamic segment,
    // key, registry data, filename, SID or randomly named child directory.
    static readonly string[] known = {
        @"microsoft\cryptneturlcache\content", @"microsoft\cryptneturlcache\metadata",
        @"microsoft\cryptneturlcache", @"microsoft\crypto\rsa", @"microsoft\crypto",
        @"microsoft\systemcertificates", @"microsoft\windows\inetcache",
        @"microsoft\windows\inetcookies", @"microsoft\windows\webcache",
        @"microsoft\windows\explorer", @"microsoft\windows\caches",
        @"microsoft\windows\currentversion\internet settings",
        @"microsoft\windows\currentversion\explorer", @"microsoft\windows\currentversion\themes",
        @"microsoft\windows\currentversion\notifications",
        @"microsoft\windows nt\currentversion\ime",
        @"microsoft\windows nt\currentversion\windows",
        @"microsoft\windows nt\currentversion\font management",
        @"microsoft\windows nt\currentversion\fontlink",
        @"microsoft\windows nt\currentversion\fontsubstitutes",
        @"microsoft\windows nt\currentversion\appcompatflags\compatibility assistant",
        @"services\bam", @"services\dam", @"control\keyboard layouts",
        @"control\session manager", @"control\nls",
        @"microsoft\windows nt\currentversion\appcompatflags",
        @"microsoft\windows nt\currentversion\fonts", @"microsoft\windows nt",
        @"microsoft\windows", @"microsoft\directx", @"microsoft\input",
        @"microsoft\ctf", @"microsoft\internet explorer", @"microsoft\identitycrl",
        @"microsoft\credentials", @"microsoft\protect", @"microsoft\vault",
        @"microsoft\fontcache", @"microsoft", @"control panel\desktop",
        @"control panel", @"environment", @"volatile environment", @"keyboard layout",
        @"software\classes", @"classes", @"valve\steam", @"valve", @"steam",
        @"nvidia corporation", @"amd", @"intel", @"software", @"system", @"packages",
        @"connecteddevicesplatform", @"comms", @"microsoftedge", @"crashdumps",
        @"ctf", @"langbar", @"inputmethod", @"tip", @"ime", @"input", @"systemcertificates",
        @"appcompatflags", @"internet settings", @"explorer", @"muicache"
    };
    static string Family(string path) {
        string parts="\\"+path.Trim('\\')+"\\";
        foreach (var name in known)
            if (parts.Contains("\\"+name+"\\")) return name.Replace('\\','/');
        return path.Length==0 ? "unresolved" : "other";
    }
    // Never include a live path segment, extension, drive, user name, SID,
    // raw pointer, URL or hash in diagnostic labels. Do not suppress REVIEW.
    static string PathClass(string path) {
        string metadata=MetadataCategory(path);
        if (metadata!="unclassified") return "metadata/"+metadata;
        string parts="\\"+path.Trim('\\')+"\\";
        foreach (var marker in new[]{@"system volume information",@"$recycle.bin",@"program files",
            @"program files (x86)",@"microsoft\cryptneturlcache",@"artifacts\agent-runs",@"minecraft\personal",
            @"minecraft\launcher",@"minecraft\packs",@"minecraft",@"users",@"windowsapps",@"recovery",
            @"device\namedpipe",@"device\mailslot",@"device\mup",@"device\mountpointmanager",
            @"device\ksecdd",@"device\nsi",@"device\tcp",@"device\udp",@"device\condrv",@"device\afd"}) {
            if (parts.Contains("\\"+marker+"\\")) return marker.Replace('\\','/');
        }
        if (path.StartsWith(@"\device\harddiskvolume")) return "volume";
        if (path.StartsWith(@"\device\")) return "other-device";
        if (path.StartsWith(@"\??\") || path.StartsWith(@"\\?\")) return "dos-device";
        if (path.Length>=3 && path[1]==':' && path[2]=='\\') return "dos-absolute";
        if (path.StartsWith(@"\")) return "root-relative";
        return "relative";
    }
    void RecordExternal(string path,string origin,string obj,string key,string flags,bool mismatch) {
        string suffix=Path.GetExtension(path) switch {
            ".dll"=> "dll", ".exe"=>"exe", ".json"=>"json", ".tmp"=>"tmp", ".log"=>"log",
            ".dat"=>"dat", ".db"=>"db", ".etl"=>"etl", ".pf"=>"pf", ".lnk"=>"lnk",
            ".png"=>"png", ".zip"=>"zip", ".xml"=>"xml", ".txt"=>"txt", ".ini"=>"ini",
            ""=>"none", _=>"other"
        };
        Add(ExternalDetails,"source/"+origin);
        Add(ExternalDetails,"path/"+PathClass(path));
        Add(ExternalDetails,"suffix/"+suffix);
        if (mismatch) Add(ExternalDetails,"disagreement/object-vs-key");
        if (uint.TryParse(flags,out uint f)) Add(ExternalDetails,"io-flags/"+f);
        if (Valid(obj) || Valid(key))
            externalPairs[(obj,key)]=externalPairs.GetValueOrDefault((obj,key))+1;
    }
    public void FileEvent(int pid,int id,string obj,string key,string path,string detail,string flags="",IntPtr record=default) {
        sequence++;
        var file = (pid,obj);
        var fileKey = (pid,key);
        if (pid==subject && externalPairs.Count>0) {
            // A closed or reused pointer must not grant access to a different
            // object's final name. Keep the original request in the report.
            if (id is 10 or 11 && Valid(key)) expiredExternal.Add(key);
            if (id is 12 or 14 or 30 && Valid(obj)) expiredExternal.Add(obj);
        }
        if (id==10 || id==11) {
            if (pid==subject) pending.Remove(key); // file identity boundary
            if (id==10 && Valid(key)) names[fileKey]=path; else names.Remove(fileKey);
            return;
        }
        if (id==12 || id==30) {
            if (Valid(obj)) objects[file] = path;
            if (pid==subject && Valid(obj)) opened[obj]=sequence;
            if (pid==control && path.Contains(token)) Add(Diagnostics,"canary/file-open/"+id);
            if (id==12) return; // opening an existing file is not a mutation
        }
        bool externalCandidate=pid==subject && id==16;
        string origin="direct";
        bool mismatch=false;
        if (path=="" && objects.TryGetValue(file,out var found)) {
            path=found;
            origin="file-object";
            if (externalCandidate && names.TryGetValue(fileKey,out var before) && path!="" && before!="" && path!=before)
                mismatch=true;
            // Cached/paging I/O may use a different FileObject from the open.
            // Link only through a matching FileKey on a same-PID file object
            // whose observed lifetime spans the write. Never cross a name
            // deletion or assign an earlier write to a later reused object.
            if (pid==subject && path!="" && Valid(key) && pending.TryGetValue(key,out var waiting)
                && opened.TryGetValue(obj,out int began)) {
                int n=waiting.RemoveAll(s=>s>=began);
                if (waiting.Count==0) pending.Remove(key);
                if (n>0) {
                    ResolvedByFileKey+=n;
                    Counts["file/unresolved/write"]-=n;
                    RequiresReview-=n;
                    for (int i=0;i<n;i++) RecordMutation(Area(path),"write");
                }
            }
        }
        if (path!="" && Valid(key)) names[fileKey]=path;
        if (path=="" && names.TryGetValue(fileKey,out var byName)) {
            path=byName;
            origin="file-key";
        }
        if (id==14) { objects.Remove(file); if (pid==subject) opened.Remove(obj); return; }
        if (id==13) return;
        if (id==27 && path!="" && Valid(obj)) objects[file]=path;
        if (pid==control) {
            if (id==16) {
                foreach (string phase in new[]{"start","end"})
                    if (path.EndsWith("\\"+token+"-"+phase+".tmp")) probes.Add("file-"+phase);
                if (path=="") Add(Diagnostics,"controller/unresolved-write");
                if (Valid(obj) && Valid(key) && uint.TryParse(flags,out var bits) && (bits&2)!=0)
                    controlPaging.Add((obj,key));
            }
            return;
        }
        if (pid!=subject) return;
        var kind=id switch {
            16=>"write", 17=>"set-info", 18=>"set-delete", 19 or 29=>"rename", 26=>"delete-path",
            27=>"rename-path",28=>"link-path",30=>"create-new",31=>"set-security",33=>"set-ea",_=>null
        };
        if (kind==null) return;
        if (id==17 && (detail=="14" || detail=="16")) return; // handle position and mode
        string group=Area(path);
        if (externalCandidate && group=="external-other")
            RecordExternal(path,origin,obj,key,flags,mismatch);
        RecordMutation(group,kind);
        if (id==16 && record!=IntPtr.Zero && !group.StartsWith("Minecraft/"))
            SummarizeStack(record,group);
        if (group=="unresolved") {
            if (id==16 && Valid(key)) {
                if (!pending.TryGetValue(key,out var waiting)) pending[key]=waiting=new();
                waiting.Add(sequence);
                if (Valid(obj) && uint.TryParse(flags,out var p) && (p&2)!=0) {
                    subjectPaging.TryGetValue((obj,key),out int n);
                    subjectPaging[(obj,key)] = n+1;
                }
            }
            if (Valid(obj)) unknownObjects.Add(obj);
            if (Valid(key)) unknownKeys.Add(key);
            var state = !Valid(obj) ? "null-object" : objects.ContainsKey(file) ? "empty-name" : "missing-open";
            Add(Diagnostics,"unresolved/"+state+(Valid(key) ? "/key" : "/no-key"));
            if (uint.TryParse(flags,out uint f)) Add(Diagnostics,"unresolved/io-flags-"+f);
        }
    }
    void RecordMutation(string group, string kind) {
        Count("file/"+group+"/"+kind);
        if (kind=="write" && group.StartsWith("Minecraft/")) SubjectFileWrites++;
        if (group=="installation-outside-Minecraft" || group=="external-product-name") ProductOutside++;
        else if (group!="device" && !group.StartsWith("Minecraft/")) RequiresReview++;
    }
    public void RegistryEvent(int pid,int id,string obj,string path,string parent,string relative,
                              string value,string status,string disposition,string baseObj="",IntPtr record=default) {
        var handle=(pid,obj);
        if (pid==subject && pendingKeyNames.TryGetValue(obj,out int before)) {
            // A full KeyName on Query/Close corroborates an earlier write
            // with the same live KeyObject. Never cross a Close or reopen.
            if (id is not (1 or 2) && path.StartsWith(@"\registry\")) {
                Add(Diagnostics,"registry/late-key/"+Family(path),before);
                if ((path+"\\").Contains(@"\software\lanminecraft\") ||
                    (path+"\\").Contains(@"\software\markzamore\lanminecraft\")) ProductOutside+=before;
                pendingKeyNames.Remove(obj);
            } else if (id is 1 or 2 or 13) {
                Add(Diagnostics,"registry/late-key/unresolved",before);
                pendingKeyNames.Remove(obj);
            }
        }
        if (id==13) { keys.Remove(handle); return; }
        if (id==4 || id==7) {
            // Only KeyName is useful for aliasing. Query and previous-value
            // data are never retrieved, even when the query failed.
            if (Valid(obj) && path.StartsWith(@"\registry\")) keys[handle]=path;
            return;
        }
        if (status=="") {UnknownSchema++;return;}
        if (status!="0" && status!="0x0") {
            if (pid==subject && id!=2) Count("registry/failed-request");
            return;
        }
        if (id==1 || id==2) {
            if (parent=="" && keys.TryGetValue((pid,baseObj),out var basePath)) parent=basePath;
            path=relative.StartsWith(@"\registry\") ? relative :
                (parent.TrimEnd('\\')+"\\"+relative.TrimStart('\\')).TrimEnd('\\');
            if (path!="" && !path.StartsWith(@"\registry\") && keys.TryGetValue(handle,out var established)
                && established.EndsWith(path.TrimEnd('\\'))) path=established;
            if (pid==control && path.Contains(token)) Add(Diagnostics,"canary/registry-open/"+id);
            if (Valid(obj)) keys[handle]=path;
            if (id==2 || disposition=="2") return;
            if (disposition!="1") {UnknownSchema++;return;}
        }
        if (keys.TryGetValue(handle,out var prior) && (path=="" || path=="\\" || prior.EndsWith("\\"+path.Trim('\\')))) {
            path=prior;
            if (id==5 && pid==subject) Add(Diagnostics,"set-value/key-object-match");
        }
        if (Valid(obj) && path.StartsWith(@"\registry\")) keys[handle]=path;
        if (pid==control) {
            if (id==5) foreach (var phase in new[]{"start","end"}) {
                if (value!=token+"-"+phase) continue;
                if (path.EndsWith("\\"+token+"-"+phase)) probes.Add("registry-"+phase);
                else Add(Diagnostics,"canary/key-not-mapped/"+phase);
            }
            return;
        }
        if (pid!=subject) return;
        var kind = id switch {
            1=>"create-key", 3=>"delete-key",5=>"set-value",6=>"delete-value",11=>"set-info",15=>"set-security",_=>null
        };
        if (kind==null) return;
        bool product=(path+"\\").Contains(@"\software\lanminecraft\") ||
            (path+"\\").Contains(@"\software\markzamore\lanminecraft\");
        string category=product ? "product" : Family(path);
        if (path=="" || category=="other")
            Add(Diagnostics,"registry/"+kind+"/"+(Valid(obj) ? "has-object" : "no-object")+
                (path.StartsWith(@"\registry\user\") ? "/user" : path.StartsWith(@"\registry\machine\") ? "/machine" : "/relative"));
        Count("registry/"+category+"/"+kind);
        if (id==5 && record!=IntPtr.Zero) {
            if (Valid(obj) && !path.StartsWith(@"\registry\"))
                pendingKeyNames[obj]=pendingKeyNames.GetValueOrDefault(obj)+1;
            Add(Diagnostics,path=="" ? "set-value/empty" : path.StartsWith(@"\registry\") ?
                "set-value/absolute" : "set-value/relative");
            SummarizeStack(record,"registry/"+category);
        }
        if (product) ProductOutside++; else RequiresReview++;
    }
    void TestContext() {
        Capi(20,10,100);
        Bracket(21,101,"other-thread");
        Bracket(20,102,"same-thread");
        Capi(20,11,103);
        if (Evidence["bracket/chain/same-thread"]!=1 || Evidence.ContainsKey("bracket/chain/other-thread") ||
            PendingIntervals!=0) throw new InvalidOperationException("Activity mismatch");
        IntPtr record=Marshal.AllocHGlobal(512);
        try {
            Marshal.Copy(new byte[512],0,record,512);
            IntPtr data=record+112;
            Marshal.WriteIntPtr(record,96,data);
            Marshal.WriteByte(record,42,2);
            Marshal.WriteInt32(record,12,subject);
            Marshal.StructureToPtr(registryIo,record+24,false);
            void Event(byte op,string text,int offset) {
                byte[] payload=System.Text.Encoding.Unicode.GetBytes(text+"\0");
                Marshal.WriteInt16(record,86,checked((short)(offset+payload.Length)));
                Marshal.Copy(payload,0,data+offset,payload.Length);
                Marshal.WriteByte(record,45,op);
                AcceptContext(record);
            }
            Marshal.WriteInt64(data,16,456);
            Event(22,@"\REGISTRY\USER\fixture\Software\Microsoft\CTF",24);
            Event(14,@"\registry\user\fixture\software\lanminecraft",24);
            Event(23,"",24);
            Event(14,"",24);
            Marshal.WriteInt32(record,12,4);
            Event(14,"",24);
            Event(25,@"\REGISTRY\USER\fixture\Software\Microsoft\SystemCertificates",24);
            if (ContextCounts["registry/set-value/kcb/microsoft/ctf"]!=1 ||
                ContextCounts["registry/late-kcb/25/microsoft/systemcertificates"]!=1 || PendingKcb!=0 ||
                ContextCounts["registry/set-value/unresolved"]!=1 || ContextProduct!=0)
                throw new InvalidOperationException("Registry context mismatch");
            valueStacks.Add((0,0,"test"));
            if (ValueOwners["microsoft/systemcertificates/ambiguous"]!=1)
                throw new InvalidOperationException("Duplicate association");
            valueStacks.Add((20,1000,"test"));
            valueContext.Add((20,1800,0,"test-key"));
            if (ValueOwners["test-key/test"]!=1)
                throw new InvalidOperationException("Missing same-thread association");
            Marshal.StructureToPtr(fileIo,record+24,false);
            subjectPaging[("123","456")]=7;
            Marshal.WriteInt64(data,0,456);
            Event(36,@"\Device\example\$Mft",8);
            PrepareRundown();
            Event(36,@"\Device\example\$Mft",8);
            Marshal.WriteInt64(data,0,123);
            Event(36,@"\Device\example\$Mft",8);
            Marshal.WriteInt64(data,0,789);
            Event(36,@"\Device\example\$LogFile",8);
            if (RundownItems!=4 || MatchedMetadata!=2 || ContextErrors!=0 ||
                PagingMatches["$mft"]!=7)
                throw new InvalidOperationException("File context mismatch");
            RecordExternal(@"\device\volume\personal-name.private","file-key","987","789","2",false);
            PrepareRundown();
            Event(36,@"\device\volume\$logfile::$data",8);
            if (ExternalMatches["$logfile"]!=1 || ExternalDetails["suffix/other"]!=1 ||
                ExternalDetails["path/other-device"]!=1 || PagingMatches["$mft"]!=7)
                throw new InvalidOperationException("External request context mismatch");
            FileEvent(subject,14,"987","","","");
            if (ExternalMatches["lifetime-ended"]!=1)
                throw new InvalidOperationException("Closed external file misattributed");
        } finally { Marshal.FreeHGlobal(record); }
    }
    public void SelfTest() {
        TestContext();
        // A deliberately missing payload must never be accessed for other
        // processes. A caller bypassing the first filter also fails closed.
        var record = Marshal.AllocHGlobal(112);
        try {
            Marshal.WriteInt32(record,12,4);
            Marshal.WriteInt16(record,40,16);
            Marshal.StructureToPtr(LauncherKernelAudit.FileProvider,record+24,false);
            Accept(record);
            if (DroppedHeaders!=1 || AcceptedHeaders!=0 || BadDecode!=0 || OtherPid!=0)
                throw new InvalidOperationException("Ingress PID rejection failed");
            Decode(record,LauncherKernelAudit.FileProvider,true,16);
            if (OtherPid!=1 || BadDecode!=0 || SubjectEvents!=0)
                throw new InvalidOperationException("Independent PID check failed");
        } finally { Marshal.FreeHGlobal(record); }
        FileEvent(subject,12,"11","","c:\\test\\minecraft\\personal\\a","");
        FileEvent(subject,16,"11","","","");
        FileEvent(subject,14,"11","","","");
        FileEvent(subject,16,"11","","","");
        FileEvent(subject,30,"14","","c:\\test\\leak.tmp","");
        FileEvent(subject,16,"14","","","");
        FileEvent(subject,12,"16","","c:\\test\\minecraft\\launcher\\a","");
        FileEvent(subject,16,"17","123","","");
        FileEvent(subject,13,"16","123","","");
        if (ResolvedByFileKey!=1 || PendingKeyWrites!=0) throw new InvalidOperationException("Missing alias");
        FileEvent(subject,16,"18","456","","");
        FileEvent(subject,12,"19","","c:\\test\\minecraft\\launcher\\b","");
        FileEvent(subject,13,"19","456","","");
        if (ResolvedByFileKey!=1 || PendingKeyWrites!=1) throw new InvalidOperationException("Reused alias");
        RegistryEvent(subject,1,"42","",@"\registry\user\test\software","lanminecraft","","0","2");
        RegistryEvent(subject,5,"42","","","","a","0","");
        RegistryEvent(subject,5,"42","","","","a","5","");
        RegistryEvent(subject,2,"801","", @"\registry\user\example\software\microsoft","ctf","","0","2");
        RegistryEvent(subject,5,"801","ctf","","","","0","");
        foreach(string stage in new[]{"start","end"}) {
            FileEvent(control,12,"12","","d:\\"+token+"-"+stage+".tmp","");
            FileEvent(control,16,"12","","","");
            RegistryEvent(control,1,"45","",@"\registry\user\test\software",token+"-"+stage,"","0","1");
            RegistryEvent(control,5,"45","","","",token+"-"+stage,"0","");
        }
        if (Proofs!=4 || SubjectFileWrites!=2 || ProductOutside!=3 || RequiresReview!=3 ||
            Counts["registry/microsoft/ctf/set-value"]!=1 ||
            Counts["registry/failed-request"]!=1 || Counts["registry/product/set-value"]!=1 ||
            !Area(@"c:\users\example\appdata\locallow\microsoft\cryptneturlcache\content\private")
                .EndsWith("LocalLow/microsoft/cryptneturlcache/content") ||
            !fields[(LauncherKernelAudit.FileProvider,12,0)].ContainsKey("FileObject") ||
            !fields[(LauncherKernelAudit.RegistryProvider,5,0)].ContainsKey("Status"))
            throw new InvalidOperationException("Synthetic event test failed");
    }
}

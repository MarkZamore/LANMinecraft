using System;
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
    readonly Dictionary<(Guid,int,int),Dictionary<string,int>> fields = new();
    readonly HashSet<string> probes = new();
    public Dictionary<string,int> Counts {get;} = new();
    public Dictionary<string,int> OutsideScope {get;} = new();
    public Dictionary<string,int> Diagnostics {get;} = new();
    public string[] ProofNames => probes.OrderBy(s=>s).ToArray();
    public int OtherPid {get;private set;}
    public int UnknownSchema {get;private set;}
    public int SubjectEvents {get;private set;}
    public int SubjectFileWrites {get;private set;}
    public int SubjectRegistryEvents {get;private set;}
    public int ProductOutside {get;private set;}
    public int RequiresReview {get;private set;}
    public int Proofs => probes.Count;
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
    public void Read(string path) {
        var query = new EventLogQuery(path,PathType.FilePath,"*") {ReverseDirection=false};
        using var reader = new EventLogReader(query);
        var clock = Stopwatch.StartNew();
        for (int i=0; i<500000; i++) {
            if (clock.Elapsed.TotalSeconds>75) throw new TimeoutException("Event decoding cap");
            using var record = reader.ReadEvent();
            if (record == null) return;
            Guid provider = record.ProviderId.GetValueOrDefault();
            bool file = provider == LauncherKernelAudit.FileProvider;
            if (!file && provider != LauncherKernelAudit.RegistryProvider) continue;
            int pid = record.ProcessId.GetValueOrDefault();
            int id = record.Id;
            if (pid != subject && pid != control) {
                // Header metadata only. Never decode a different PID's payload.
                OtherPid++;
                var scope = pid<=0 ? "no-pid" : pid==4 ? "system" : "other";
                Add(OutsideScope,(file ? "file/" : "registry/")+id+"/"+scope);
                continue;
            }
            if (pid==subject) {
                SubjectEvents++;
                if (!file) SubjectRegistryEvents++;
            }
            if (file && id is not (10 or 11 or 12 or 13 or 14 or 16 or 17 or 18 or 19 or 26 or 27 or 28 or 29 or 30 or 31 or 33)) continue;
            if (!file && id is not (1 or 2 or 3 or 5 or 6 or 11 or 13 or 15)) continue;
            if (!fields.TryGetValue((provider,id,record.Version.GetValueOrDefault()),out var map)) {
                UnknownSchema++; continue;
            }
            var props = record.Properties;
            // Never format a complete record. No registry value data, SID,
            // command line, names of arbitrary files or full paths leave here.
            string Field(string n) => map.TryGetValue(n,out var j) && j < props.Count ?
                (props[j].Value?.ToString() ?? "").TrimEnd('\0').ToLowerInvariant() : "";
            if (file) {
                string name = Field("FileName");
                if (name=="") name=Field("FilePath");
                FileEvent(pid,id,Field("FileObject"),Field("FileKey"),name,Field("InfoClass"),Field("IOFlags"));
            } else {
                RegistryEvent(pid,id,Field("KeyObject"),Field("KeyName"),Field("BaseName"),
                    Field("RelativeName"),Field("ValueName"),Field("Status"),Field("Disposition"),Field("BaseObject"));
            }
        }
        throw new InvalidOperationException("Event count cap");
    }
    static void Add(Dictionary<string,int> dict,string kind) {
        dict.TryGetValue(kind,out int n);
        dict[kind]=n+1;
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
        @"microsoft\windows nt\currentversion\appcompatflags",
        @"microsoft\windows nt\currentversion\fonts", @"microsoft\windows nt",
        @"microsoft\windows", @"microsoft\directx", @"microsoft\input",
        @"microsoft\ctf", @"microsoft\internet explorer", @"microsoft\identitycrl",
        @"microsoft\credentials", @"microsoft\protect", @"microsoft\vault",
        @"microsoft\fontcache", @"microsoft", @"control panel\desktop",
        @"control panel", @"environment", @"volatile environment", @"keyboard layout",
        @"software\classes", @"classes", @"valve\steam", @"valve", @"steam",
        @"nvidia corporation", @"amd", @"intel", @"software", @"system", @"packages",
        @"connecteddevicesplatform", @"comms", @"microsoftedge", @"crashdumps"
    };
    static string Family(string path) {
        string parts="\\"+path.Trim('\\')+"\\";
        foreach (var name in known)
            if (parts.Contains("\\"+name+"\\")) return name.Replace('\\','/');
        return path.Length==0 ? "unresolved" : "other";
    }
    public void FileEvent(int pid,int id,string obj,string key,string path,string detail,string flags="") {
        var file = (pid,obj);
        var fileKey = (pid,key);
        if (id==10) { if (Valid(key)) names[fileKey]=path; return; }
        if (id==11) { names.Remove(fileKey); return; }
        if (id==12 || id==30) {
            if (Valid(obj)) objects[file] = path;
            if (pid==control && path.Contains(token)) Add(Diagnostics,"canary/file-open/"+id);
            if (id==12) return; // opening an existing file is not a mutation
        }
        if (path=="" && objects.TryGetValue(file,out var found)) path=found;
        if (path!="" && Valid(key)) names[fileKey]=path;
        if (path=="" && names.TryGetValue(fileKey,out var byName)) path=byName;
        if (id==14) { objects.Remove(file); return; }
        if (id==13) return;
        if (id==27 && path!="" && Valid(obj)) objects[file]=path;
        if (pid==control) {
            if (id==16) {
                foreach (string phase in new[]{"start","end"})
                    if (path.EndsWith("\\"+token+"-"+phase+".tmp")) probes.Add("file-"+phase);
                if (path=="") Add(Diagnostics,"controller/unresolved-write");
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
        Count("file/"+group+"/"+kind);
        if (group=="unresolved") {
            var state = !Valid(obj) ? "null-object" : objects.ContainsKey(file) ? "empty-name" : "missing-open";
            Add(Diagnostics,"unresolved/"+state+(Valid(key) ? "/key" : "/no-key"));
            if (uint.TryParse(flags,out uint f)) Add(Diagnostics,"unresolved/io-flags-"+f);
        }
        if (id==16 && group.StartsWith("Minecraft/")) SubjectFileWrites++;
        if (group=="installation-outside-Minecraft" || group=="external-product-name") ProductOutside++;
        else if (group!="device" && !group.StartsWith("Minecraft/")) RequiresReview++;
    }
    public void RegistryEvent(int pid,int id,string obj,string path,string parent,string relative,
                              string value,string status,string disposition,string baseObj="") {
        var handle=(pid,obj);
        if (id==13) { keys.Remove(handle); return; }
        if (status=="") {UnknownSchema++;return;}
        if (status!="0" && status!="0x0") {
            if (pid==subject && id!=2) Count("registry/failed-request");
            return;
        }
        if (id==1 || id==2) {
            if (parent=="" && keys.TryGetValue((pid,baseObj),out var basePath)) parent=basePath;
            path=relative.StartsWith(@"\registry\") ? relative : (parent.TrimEnd('\\')+"\\"+relative).TrimEnd('\\');
            if (pid==control && path.Contains(token)) Add(Diagnostics,"canary/registry-open/"+id);
            if (Valid(obj)) keys[handle]=path;
            if (id==2 || disposition=="2") return;
            if (disposition!="1") {UnknownSchema++;return;}
        }
        if (keys.TryGetValue(handle,out var prior) && (path=="" || path=="\\" || prior.EndsWith("\\"+path))) path=prior;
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
        if (product) ProductOutside++; else RequiresReview++;
    }
    public void SelfTest() {
        FileEvent(subject,12,"11","","c:\\test\\minecraft\\personal\\a","");
        FileEvent(subject,16,"11","","","");
        FileEvent(subject,14,"11","","","");
        FileEvent(subject,16,"11","","","");
        FileEvent(subject,30,"14","","c:\\test\\leak.tmp","");
        FileEvent(subject,16,"14","","","");
        RegistryEvent(subject,1,"42","",@"\registry\user\test\software","lanminecraft","","0","2");
        RegistryEvent(subject,5,"42","","","","a","0","");
        RegistryEvent(subject,5,"42","","","","a","5","");
        foreach(string stage in new[]{"start","end"}) {
            FileEvent(control,12,"12","","d:\\"+token+"-"+stage+".tmp","");
            FileEvent(control,16,"12","","","");
            RegistryEvent(control,1,"45","",@"\registry\user\test\software",token+"-"+stage,"","0","1");
            RegistryEvent(control,5,"45","","","",token+"-"+stage,"0","");
        }
        if (Proofs!=4 || SubjectFileWrites!=1 || ProductOutside!=3 || RequiresReview!=1 ||
            Counts["registry/failed-request"]!=1 || Counts["registry/product/set-value"]!=1 ||
            !Area(@"c:\users\example\appdata\locallow\microsoft\cryptneturlcache\content\private")
                .EndsWith("LocalLow/microsoft/cryptneturlcache/content") ||
            !fields[(LauncherKernelAudit.FileProvider,12,0)].ContainsKey("FileObject") ||
            !fields[(LauncherKernelAudit.RegistryProvider,5,0)].ContainsKey("Status"))
            throw new InvalidOperationException("Synthetic event test failed");
    }
}

# Test-only comparison. The product has no PowerShell, C# or WPF dependency.
param([Parameter(Mandatory)][string]$PublishedDll,[string]$RustTest,[int]$Rounds=6)
$ErrorActionPreference = 'Stop'
$qa = (Resolve-Path -LiteralPath $env:LM_PACK_QA_ROOT).Path
$allowed = (Resolve-Path -LiteralPath 'artifacts/agent-runs/rust-migration').Path
if ($qa -ne (Join-Path $allowed 'packs') -or (Get-Item -LiteralPath $qa).LinkType) { throw 'QA root mismatch' }
if ((Get-FileHash -LiteralPath $PublishedDll).Hash -ne '12C95A99774A32B86B987EB42DDB6CA5A425F3D472E1857C46BE10288C8D8C15') {throw 'Expected release 558'}
$oldTemp = $env:TEMP
$oldTmp = $env:TMP
$oldMode = $env:LM_PACK_BENCH
$bench = Join-Path $qa ('bench-' + [Guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($bench) | Out-Null
function Remove-BenchmarkPath([string]$Directory) {
    $full=[IO.Path]::GetFullPath($Directory)
    if($full -ne $bench -and !$full.StartsWith($bench+'\',[StringComparison]::OrdinalIgnoreCase)){throw 'Outside benchmark directory'}
    $dir=Get-Item -Force -LiteralPath $full
    if($dir.Attributes -band [IO.FileAttributes]::ReparsePoint){throw 'Refusing to traverse links'}
    foreach($child in Get-ChildItem -Force -LiteralPath $full) {
        if($child.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            if($child.Name -ne 'saves' -or $child.LinkType -ne 'Junction'){throw 'Unexpected reparse point'}
            [IO.Directory]::Delete($child.FullName)
        } elseif($child.PSIsContainer){Remove-BenchmarkPath $child.FullName}
        else{[IO.File]::Delete($child.FullName)}
    }
    [IO.Directory]::Delete($full)
}
try{
    $env:TMP=$bench
    $env:TEMP=$bench
    Add-Type -AssemblyName PresentationFramework
    $a=[Reflection.Assembly]::LoadFrom((Resolve-Path -LiteralPath $PublishedDll).Path)
    $handler = @'
using System;
using System.Collections.Generic;
using System.Net.Http;
using System.Threading;
using System.Threading.Tasks;
public sealed class RecordedPackReplies : HttpMessageHandler {
    public readonly Dictionary<string,byte[]> Files = new();
    public long Bytes, Count;
    protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken token) {
        string url = request.RequestUri.GetLeftPart(UriPartial.Path);
        if(!Files.TryGetValue(url,out var bytes)) throw new InvalidOperationException(url);
        await Task.Delay(10,token);
        Interlocked.Increment(ref Count);
        Interlocked.Add(ref Bytes,bytes.Length);
        return new HttpResponseMessage(System.Net.HttpStatusCode.OK){RequestMessage=request,Content=new ByteArrayContent(bytes)};
    }
}
'@
    Add-Type -TypeDefinition $handler
    $token=[Threading.CancellationToken]::None
    $flags=[Reflection.BindingFlags]'NonPublic, Static, Public'
    $entries=$a.GetType('Minecraft.PackCatalogIndex').GetMethod('ParseIndex',$flags).Invoke($null,@([IO.File]::ReadAllText("$qa/catalog.json"),$true))
    $rows=[IO.File]::ReadAllText("$qa/sync-baseline.json")|ConvertFrom-Json
    $componentPaths=[Minecraft.AppPaths]::new("$qa\Эталон 558")
    $ctx=[Minecraft.RuntimeComponentService]::new($componentPaths,[Minecraft.Logger]::new($componentPaths.LogFile),$null,$null,558).LoadAsync($false,$token).GetAwaiter().GetResult()
    $a.GetType('Minecraft.RuntimeComponentContext').GetMethod('SetDefault',$flags).Invoke($null,@($ctx))
    $recorded=[RecordedPackReplies]::new()
    foreach($row in $rows){
        $entry=$entries|Where-Object RelativePath -eq $row.name
        $source=$entry.Source
        if($source.Owner -ne 'MarkZamore' -or $source.Tag -ne 'pack-latest' -or $source.Repo -notin 'Minecraft-Java-Edition','Hide-and-Hunt'){throw 'Unexpected source'}
        $url="https://github.com/$($source.Owner)/$($source.Repo)/releases/download/$($source.Tag)"
        foreach($item in Get-ChildItem -LiteralPath "$qa/replay/$($source.Repo)" -File){
            $recorded.Files.Add("$url/$($item.Name)",[IO.File]::ReadAllBytes($item.FullName))
        }
    }
    $http=[Net.Http.HttpClient]::new($recorded)
    function Invoke-ReferencePass {
        $work=Join-Path $bench ([Guid]::NewGuid().ToString('N'))
        $paths=[Minecraft.AppPaths]::new($work)
        $paths.Ensure()
        $log=[Minecraft.Logger]::new($paths.LogFile)
        $sync=[Minecraft.PortablePackSyncService]::new($paths,$log,$http,$null)
        $hash=[Minecraft.PackHashService]::new($paths)
        $prepare=[Minecraft.PackInstanceService]::new($paths,$log)
        $save=[Minecraft.SavesFolderService]::new($log)
        $keys=[Minecraft.ControlsPresetService]::new($log)
        $opts=[Minecraft.OptionsDefaultsService]::new($log)
        $resources=[Minecraft.ResourcePackDefaultsService]::new($log)
        $map=[Minecraft.MinimapResetService]::new($log)
        $process=[Diagnostics.Process]::GetCurrentProcess()
        try{
            foreach($row in $rows) {
                $path=$row.name
                $entry=$entries|Where-Object RelativePath -eq $path
                $root=$paths.CombineUnderPacks($path)
                $game=$paths.CombineUnderInstances($path)
                [IO.Directory]::CreateDirectory($root)|Out-Null
                @{schemaVersion=1;owner=$entry.Source.Owner;repo=$entry.Source.Repo;tag=$entry.Source.Tag}|ConvertTo-Json|Set-Content -LiteralPath "$root/portable-pack-source.json" -Encoding utf8
                foreach($phase in 'install','warm','repair'){
                    if($phase -eq 'repair') {
                        $file=Get-Item -LiteralPath "$root/config/log4j2.xml"
                        $date=$file.LastWriteTimeUtc
                        [IO.File]::WriteAllBytes($file.FullName,[byte[]]::new($file.Length))
                        [IO.File]::SetLastWriteTimeUtc($file.FullName,$date)
                        [IO.File]::WriteAllText("$root/.portable-pack-apply.json",'{}')
                    }
                    $recorded.Count=0
                    $recorded.Bytes=0
                    $process.Refresh()
                    $before=$process.TotalProcessorTime
                    $clock=[Diagnostics.Stopwatch]::StartNew()
                    $outcome=$sync.SyncAsync($path,$null,$token).GetAwaiter().GetResult()
                    $descriptor=[Minecraft.PackManifestService]::Load($root)
                    $instance=$prepare.PrepareAsync($path,$token).GetAwaiter().GetResult()
                    $null=$keys.RemoveDuplicateMappings($game)
                    $null=$opts.Apply($root,$game,$descriptor.MinecraftVersion,$null)
                    $null=$resources.Apply($root,$game)
                    $null=$map.Apply($root,$game)
                    $null=$save.Prepare($paths.Worlds,$game,$path)
                    $actual=$hash.CalculateAsync($root,$token).GetAwaiter().GetResult()
                    $ms=$clock.Elapsed.TotalMilliseconds
                    $process.Refresh()
                    $cpu=($process.TotalProcessorTime-$before).TotalMilliseconds
                    if($actual -ne $row.hash -or $outcome.Revision -ne $row.revision){throw "Different snapshot $path $phase $actual $outcome"}
                    $r=[IO.File]::ReadAllText("$root/.portable-pack-sync.json")|ConvertFrom-Json -AsHashtable
                    foreach($name in $r.files.Keys){
                        $expected=$r.files[$name].sha256
                        if((Get-FileHash -LiteralPath "$root/$name").Hash -ne $expected){throw "File changed $name"}
                        if($name -notlike 'launcher/*' -and $name -ne 'portable-pack.json' -and (Get-FileHash -LiteralPath "$game/$name").Hash -ne $expected){throw "Instance changed $name"}
                    }
                    [ordered]@{mode='A';path=$path;phase=$phase;ms=$ms;cpuMs=$cpu;private=$process.PrivateMemorySize64;rss=$process.WorkingSet64;requests=$recorded.Count;bytes=$recorded.Bytes;hash=$actual;files=$r.files.Count}
                }
            }
        } finally {
            $hash.Dispose()
            $process.Dispose()
            Remove-BenchmarkPath $work
        }
    }
    function Invoke-RustPass([string]$mode){
        $env:LM_PACK_BENCH=$mode
        $measurements=& $RustTest --exact replay::compare --nocapture
        if($LASTEXITCODE -ne 0){throw "Rust failed $measurements"}
        $data=@($measurements|Where-Object { $_.StartsWith('PACK-QA ') }|ForEach-Object { $_.Substring(8)|ConvertFrom-Json -AsHashtable })
        if ($data.Count -ne 6){throw "Incomplete test output $measurements"}
        $data
    }
    if(!$RustTest){Invoke-ReferencePass|ConvertTo-Json -Depth 4;return}
    $null=Invoke-ReferencePass
    $warmups=1..3 | ForEach-Object {Invoke-ReferencePass}
    $warmups|ConvertTo-Json -Depth 4 |Set-Content "$qa/reference-repeat.json" -Encoding utf8
    $orders=@('ABCD','BCDA','CDAB','DABC','DCBA','CBAD','BADC','ADCB')
    $series=for($n=0;$n -lt $Rounds;$n++){
        foreach($mode in $orders[$n % $orders.Length].ToCharArray()){
            $pass=if($mode -eq 'A'){Invoke-ReferencePass}else{Invoke-RustPass $mode}
            foreach($sample in $pass){
                $sample['round']=$n
                $sample
            }
        }
    }
    $series|ConvertTo-Json -Depth 4|Set-Content "$qa/comparison.json" -Encoding utf8
    $series|ForEach-Object {[pscustomobject]$_}|Group-Object mode,phase|ForEach-Object { '{0}  n={1}  mean_ms={2:F2}' -f $_.Name,$_.Count,($_.Group|Measure-Object ms -Average).Average }
}finally{
    if($http){$http.Dispose()}
    $env:TMP=$oldTmp
    $env:TEMP=$oldTemp
    $env:LM_PACK_BENCH=$oldMode
    Remove-BenchmarkPath $bench
}

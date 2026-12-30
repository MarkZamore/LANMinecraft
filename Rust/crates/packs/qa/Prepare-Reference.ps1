# Run only in a dedicated, registered migration QA workspace.
param([Parameter(Mandatory)][string]$PublishedDll,[switch]$CheckImport)
$ErrorActionPreference='Stop'
$allowed=(Resolve-Path -LiteralPath '.').Path
foreach($part in 'artifacts','agent-runs','rust-migration'){
    $allowed=Join-Path $allowed $part
    if((Get-Item -LiteralPath $allowed -Force).Attributes -band [IO.FileAttributes]::ReparsePoint){throw 'QA workspace contains a link'}
}
if(!(Test-Path -LiteralPath "$allowed/RUN.json")){throw 'Missing QA workspace'}
$path=Join-Path $allowed 'packs'
if([IO.Path]::GetFullPath($env:LM_PACK_QA_ROOT) -ne $path){throw 'Set LM_PACK_QA_ROOT to the registered packs workspace'}
if((Get-FileHash -LiteralPath $PublishedDll).Hash -ne '12C95A99774A32B86B987EB42DDB6CA5A425F3D472E1857C46BE10288C8D8C15'){throw 'Expected published DLL 558'}
if((Test-Path -LiteralPath $path) -and ((Get-Item -LiteralPath $path).LinkType -or (Get-ChildItem -LiteralPath $path -Force -Recurse -Attributes ReparsePoint))){throw 'Use a clean workspace without links'}
if(!$CheckImport){
@'
import hashlib,urllib.request,time,io,json,concurrent.futures,os,zipfile,pathlib
P=pathlib.Path('artifacts/agent-runs/rust-migration/packs').resolve()
assert P.parent == pathlib.Path('artifacts/agent-runs/rust-migration').resolve() and P.name=='packs'
P.mkdir(exist_ok=True)
def fetch(url,path,*,size=None,sha=None,cache=False):
 if cache and path.is_file():
  b=path.read_bytes()
  if (size is None or len(b)==size) and (sha is None or hashlib.sha256(b).hexdigest()==sha):return b
 for i in range(3):
  try:
   r=urllib.request.Request(url+('' if sha else '?nocache='+str(time.time_ns())),headers={'User-Agent':'LANMinecraft-QA-558','Cache-Control':'no-cache,no-store'})
   with urllib.request.urlopen(r,timeout=20) as f:
    b=f.read(8*1024*1024+1)
    assert len(b)<=8*1024*1024 and (size is None or len(b)==size)
    if sha:assert hashlib.sha256(b).hexdigest()==sha
   path.write_bytes(b)
   return b
  except Exception as e:
   if i==2:raise
   time.sleep(1+i)
index=fetch('https://raw.githubusercontent.com/MarkZamore/LANMinecraft/pack-catalog/catalog.json',P/'catalog.json',cache=True)
assert hashlib.sha256(index).hexdigest()=='934723d902f865c41ed2d84178c62b85a1b6e828d444050550154333abc51424','New catalogue. Review test cases and collect new baselines.'
print('index sha256',hashlib.sha256(index).hexdigest(),flush=True)
def item(kv):
 n,row=kv;s=row['source']
 try:
  assert s['owner']=='MarkZamore' and s['tag']=='pack-latest' and s['repo'].replace('-','').replace('_','').isalnum()
  url="https://github.com/{owner}/{repo}/releases/download/{tag}/".format(**s)
  data=fetch(url+'pack-manifest.json',P/f'{n}.json',cache=True)
  m=json.loads(data); l=m['library']; size=l['sizeBytes'];sha=l['sha256'];assert len(sha)==64 and int(sha,16)>=0
  assert l['name']=='library-'+sha+'.zip'
  b=fetch(url+l['name'],P/f'{n}.zip',size=size,sha=sha,cache=True)
  with zipfile.ZipFile(io.BytesIO(b)) as z:
   assert z.getinfo('library.json').file_size<=8*1024*1024
   meta=json.loads(z.read('library.json'))
   assert (l['revision']==meta['revision']==m['revision'])
   assert ('preview.jpg' in z.namelist())
  print(n,s['repo'],len(data),len(b),len(m['files']),len(m['assets']),sum(a['sizeBytes'] for a in m['assets']),meta['id'],len(meta['mods']),flush=True)
 except Exception as e:
  raise
with concurrent.futures.ThreadPoolExecutor(max_workers=4) as ex:list(ex.map(item,enumerate(json.loads(index)['packs'])))
'@ | python -I -B -
if($LASTEXITCODE -ne 0){throw 'Catalog download failed'}
@'
import hashlib,urllib.request,time,json,concurrent.futures,pathlib
P=pathlib.Path('artifacts/agent-runs/rust-migration/packs').resolve()
assert P.parent == pathlib.Path('artifacts/agent-runs/rust-migration').resolve() and P.name=='packs'
c=json.loads((P/'catalog.json').read_bytes())
def fetch(job):
 url,path,sha,n=job
 if path.exists():
  b=path.read_bytes()
  if len(b)==n and hashlib.sha256(b).hexdigest()==sha:return n
 for i in range(3):
  try:
   req=urllib.request.Request(url,headers={'User-Agent':'LANMinecraft-QA-558'})
   with urllib.request.urlopen(req,timeout=30) as r:
    b=r.read(n+1)
    assert len(b)==n and hashlib.sha256(b).hexdigest()==sha
   path.write_bytes(b)
   return n
  except Exception:
   if i==2:raise
   time.sleep(1+i)
for i in 19,20:
 src=c['packs'][i]['source']
 assert src['owner']=='MarkZamore' and src['tag']=='pack-latest' and src['repo'] in {'Hide-and-Hunt','Minecraft-Java-Edition'}
 url='https://github.com/{owner}/{repo}/releases/download/{tag}/'.format(**src)
 folder=P/'replay'/src['repo'];folder.mkdir(exist_ok=True,parents=True)
 raw=(P/f'{i}.json').read_bytes()
 m=json.loads(raw)
 (folder/'pack-manifest.json').write_bytes(raw)
 jobs=[]
 for a in m['assets']:
  name=a['name'];assert name and all(c.isascii() and (c.isalnum() or c in '._-') for c in name) and '..' not in name
  assert 0<=a['sizeBytes']<32*1024**2
  jobs.append((url+name,folder/name,a['sha256'],a['sizeBytes']))
 assert sum(j[3] for j in jobs)<32*1024**2
 with concurrent.futures.ThreadPoolExecutor(max_workers=3) as p: print(i,len(raw),sum(p.map(fetch,jobs)),len(jobs),len(m['files']))
m=json.loads((P/'2.json').read_bytes())
src=c['packs'][2]['source']
assert src['owner']=='MarkZamore' and src['repo'].lower()=='all-the-mods-9-modified' and src['tag']=='pack-latest'
a=next(a for a in m['assets'] if 'launcher/local-ai.json' in a['covers'])
url='https://github.com/{owner}/{repo}/releases/download/{tag}/'.format(**src)
assert all(c.isascii() and (c.isalnum() or c in '._-') for c in a['name']) and 0<=a['sizeBytes']<1024*1024
fetch((url+a['name'],P/'ai-metadata.zip',a['sha256'],a['sizeBytes']))
'@ | python -I -B -
if($LASTEXITCODE -ne 0){throw 'Asset download failed'}
[Console]::OutputEncoding=[Text.Encoding]::UTF8; $ErrorActionPreference='Stop'; Add-Type -AssemblyName PresentationFramework; $dll=(Resolve-Path -LiteralPath $PublishedDll).Path; $a=[Reflection.Assembly]::LoadFrom($dll); $rd=(Resolve-Path artifacts/agent-runs/rust-migration/packs).Path; $flags=[Reflection.BindingFlags]'NonPublic, Static, Public';
$token=[Threading.CancellationToken]::None
$entries=$a.GetType('Minecraft.PackCatalogIndex').GetMethod('ParseIndex',$flags).Invoke($null, @([IO.File]::ReadAllText("$rd/catalog.json"), $true))
$decode=[Minecraft.PackCatalogService].GetMethod('DecodeBundle',$flags)
$root=Join-Path $rd 'Эталон 558'
$paths=[Minecraft.AppPaths]::new($root)
$paths.Ensure()
$log=[Minecraft.Logger]::new($paths.LogFile)
$reports=for($i=0;$i -lt $entries.Count;$i++){
 $entry=$entries[$i]
 $manifest=[IO.File]::ReadAllText("$rd/$i.json")
 [Minecraft.PortablePackSyncService]::ValidateSnapshot($manifest, $paths.CombineUnderPacks($entry.RelativePath),$token)
 $meta=$manifest|ConvertFrom-Json
 $bytes=[IO.File]::ReadAllBytes("$rd/$i.zip")
 $card=$decode.Invoke($null,@($entry,$bytes,$meta.revision,[int]$meta.modCount))
 [ordered]@{id=$entry.Id;path=$entry.RelativePath;source=$entry.Source.Repo;name=$card.Name;version=$card.VersionLabel;req=$card.Requirements.Level;mods=$card.ModCount;display=$card.DisplayModCount;roots=$card.Mods.Count;libraries=$card.Libraries.Count;groups=$card.ModGroups.Count;files=$meta.files.Count;assets=$meta.assets.Count;manifestSha256=(Get-FileHash "$rd/$i.json").Hash.ToLower();revision=$meta.revision;zipSha256=$meta.library.sha256}
}
$reports | ConvertTo-Json -Depth 5 | Set-Content "$rd/cards-baseline.json" -Encoding UTF8
$reports | ForEach-Object { "$($_.id) $($_.name) $($_.version) roots=$($_.roots) libraries=$($_.libraries)" }


$service=[Minecraft.PortablePackSyncService]::new($paths,$log,$null,$null)
$hash=[Minecraft.PackHashService]::new($paths)
$prepare=[Minecraft.PackInstanceService]::new($paths,$log)
$components=[Minecraft.RuntimeComponentService]::new($paths,$log,$null,$null,558)
$ctx=$components.LoadAsync($false,$token).GetAwaiter().GetResult()
$a.GetType('Minecraft.RuntimeComponentContext').GetMethod('SetDefault',$flags).Invoke($null,@($ctx))
$reports=foreach ($i in @(19,20)){
 $entry=$entries[$i]
 $pack=$paths.CombineUnderPacks($entry.RelativePath)
 [IO.Directory]::CreateDirectory($pack) | Out-Null
 $marker=Join-Path $pack 'portable-pack-source.json'
 if (!(Test-Path $marker)) { [ordered]@{schemaVersion=1;owner=$entry.Source.Owner;repo=$entry.Source.Repo;tag=$entry.Source.Tag} | ConvertTo-Json | Set-Content $marker -Encoding UTF8 }
 $t=[Diagnostics.Stopwatch]::StartNew()
 $result=$service.SyncAsync($entry.RelativePath,$null,$token).GetAwaiter().GetResult()
 $ms=$t.ElapsedMilliseconds
 $packHash=$hash.CalculateAsync($pack,$token).GetAwaiter().GetResult()
 $instance=$prepare.PrepareAsync($entry.RelativePath,$token).GetAwaiter().GetResult()
 $t.Restart()
 $second=$service.SyncAsync($entry.RelativePath,$null,$token).GetAwaiter().GetResult()
 $secondMs=$t.ElapsedMilliseconds
 [ordered]@{id=$entry.Id;source=$entry.Source.Repo;name=$entry.RelativePath;outcome=$result.Outcome.ToString();revision=$result.Revision;hash=$packHash;sync_ms=$ms;second=$second.Outcome.ToString();second_ms=$secondMs;descriptor=[Minecraft.PackManifestService]::Load($pack).DescriptorHash}
}
$reports | ConvertTo-Json -Depth 5 | Tee-Object -FilePath "$rd/sync-baseline.json"

}
[Console]::OutputEncoding=[Text.Encoding]::UTF8; $ErrorActionPreference='Stop'; Add-Type -AssemblyName PresentationFramework; $dll=(Resolve-Path -LiteralPath $PublishedDll).Path; $a=[Reflection.Assembly]::LoadFrom($dll); $rd=(Resolve-Path artifacts/agent-runs/rust-migration/packs).Path; $flags=[Reflection.BindingFlags]'NonPublic, Static, Public';
$paths=[Minecraft.AppPaths]::new((Join-Path $rd $(if($CheckImport){'Входящие 558'}else{'Эталон 558'})))
$paths.Ensure()
$token=[Threading.CancellationToken]::None
$flags=[Reflection.BindingFlags]'NonPublic,Public,Instance'
$t=$a.GetType('Minecraft.PackArchiveService')
$param=[Linq.Expressions.Expression]::Parameter([string],'s')
$trueFn=[Linq.Expressions.Expression]::Lambda[Func[string,bool]]([Linq.Expressions.Expression]::Constant($true),[Linq.Expressions.ParameterExpression[]]@($param)).Compile()
$falseFn=[Linq.Expressions.Expression]::Lambda[Func[string,bool]]([Linq.Expressions.Expression]::Constant($false),[Linq.Expressions.ParameterExpression[]]@($param)).Compile()
$archive=$t.GetConstructors($flags)[0].Invoke(@($paths,$trueFn,$falseFn,$falseFn,$null))

if($CheckImport){
    $result=$t.GetMethod('ImportAsync',$flags).Invoke($archive,@([string]"$rd/rust.lanpack",$null,$token,'Hide and Hunt (2)')).GetAwaiter().GetResult()
    $hash=[Minecraft.PackHashService]::new($paths)
    $actual=$hash.CalculateAsync($paths.CombineUnderPacks($result),$token).GetAwaiter().GetResult()
    $expected=([IO.File]::ReadAllText("$rd/sync-baseline.json")|ConvertFrom-Json)[0].hash
    if($actual -ne $expected){throw "Hash mismatch"}
    "$result=$actual"
}else{
    $dest="$rd/558.lanpack"
    if(!(Test-Path -LiteralPath $dest)){$t.GetMethod('ExportAsync',$flags).Invoke($archive,@('Hide and Hunt',[string]$dest,$null,$token)).GetAwaiter().GetResult()}
}

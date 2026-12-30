# Offline QA called only by replay::archives. No installed
# game, live user path or unrelated archive is passed to the 558 assembly.
#requires -Version 7.5
param(
    [Parameter(Mandatory)][string]$PublishedDll,
    [Parameter(Mandatory)][string]$Stage,
    [Parameter(Mandatory)][ValidateSet('Export','Import','Metadata')][string]$Operation
)
$ErrorActionPreference = 'Stop'
if ((Get-FileHash -LiteralPath $PublishedDll).Hash -ne '12C95A99774A32B86B987EB42DDB6CA5A425F3D472E1857C46BE10288C8D8C15') {
    throw 'Expected published DLL 558'
}
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../../../..')).Path
$run = Join-Path $repo 'artifacts/agent-runs/rust-migration'
$dir = Get-Item -LiteralPath $Stage -Force
if ($dir.Parent.FullName -ne (Join-Path $run 'packs') -or $dir.Name -notmatch '^\.pack-sync-stage-plan-[0-9a-f]{32}$' -or
    !(Test-Path -LiteralPath (Join-Path $run 'RUN.json') -PathType Leaf)) {
    throw 'Expected a registered stage'
}
for ($node=$dir; $node.FullName -ne $repo; $node=$node.Parent) {
    if (!$node -or ($node.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Unsafe stage' }
}
if (Get-ChildItem -LiteralPath $dir.FullName -Force -Recurse -Attributes ReparsePoint) { throw 'Unexpected link' }
Add-Type -AssemblyName PresentationFramework
$asm = [Reflection.Assembly]::LoadFrom((Resolve-Path -LiteralPath $PublishedDll).Path)
if ($Operation -eq 'Metadata') {
    $check = $asm.GetType('Minecraft.MinecraftProcessService', $true).GetMethod(
        'ValidatePackCompatibility', [Reflection.BindingFlags]'NonPublic,Static')
    foreach ($case in 'broken','description','valid','other') {
        $root = Join-Path $dir.FullName $case
        $blocked = $false
        try {
            $check.Invoke($null, (, [string]$root))
        } catch {
            if (!$_.Exception.GetBaseException().Message.Contains('unresolved pack.mcmeta placeholders')) { throw }
            $blocked = $true
        }
        if ($blocked -ne ($case -in 'broken','description')) { throw "Unexpected 558 result for $case" }
        "PASS $case blocked=$blocked"
    }
    return
}
$flags = [Reflection.BindingFlags]'NonPublic,Public,Instance'
$paths = [Minecraft.AppPaths]::new((Join-Path $dir.FullName $Operation))
$paths.Ensure()
$token = [Threading.CancellationToken]::None
$service = $asm.GetType('Minecraft.PackArchiveService', $true)
$arg = [Linq.Expressions.Expression]::Parameter([string], 's')
$yes = [Linq.Expressions.Expression]::Lambda[Func[string,bool]]([Linq.Expressions.Expression]::Constant($true), [Linq.Expressions.ParameterExpression[]]@($arg)).Compile()
$no = [Linq.Expressions.Expression]::Lambda[Func[string,bool]]([Linq.Expressions.Expression]::Constant($false), [Linq.Expressions.ParameterExpression[]]@($arg)).Compile()
$archive = $service.GetConstructors($flags)[0].Invoke(@($paths,$yes,$no,$no,$null))
if ($Operation -eq 'Export') {
    $name = 'Hide and Hunt'
    $dest = Join-Path $dir.FullName '558.lanpack'
    $service.GetMethod('ExportAsync',$flags).Invoke($archive,@($name,[string]$dest,$null,$token)).GetAwaiter().GetResult()
} else {
    $src = Join-Path $dir.FullName 'rust.lanpack'
    $name = $service.GetMethod('ImportAsync',$flags).Invoke($archive,@([string]$src,$null,$token,'Hide and Hunt (2)')).GetAwaiter().GetResult()
    if ($name -cne 'Hide and Hunt (2)') { throw 'Unexpected pack name' }
}
$hash = [Minecraft.PackHashService]::new($paths)
try {
    $result = $hash.CalculateAsync($paths.CombineUnderPacks($name),$token).GetAwaiter().GetResult()
    if ($result -cne '478886982531b3079f7a2100a3ba8e4619f63cb7b28de5285faf16525570343e') { throw 'Compatibility hash mismatch' }
    "PASS $Operation $name $result"
} finally {
    $hash.Dispose()
}

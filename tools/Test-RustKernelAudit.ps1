#requires -Version 7.4
# The live mode is for a disposable GitHub-hosted Windows VM only. It does
# not request elevation, alter an event channel, install a collector or use
# the shared NT Kernel Logger. Run -SelfTest to compile and test decoding only.
[CmdletBinding(DefaultParameterSetName='Run')]
param(
    [Parameter(Mandatory,ParameterSetName='Run')][string] $ExecutablePath,
    [Parameter(Mandatory,ParameterSetName='Run')][ValidatePattern('^[A-Za-z0-9_-]+$')][string] $TaskName,
    [Parameter(Mandatory,ParameterSetName='Test')][switch] $SelfTest
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (!$IsWindows -or ![Environment]::Is64BitProcess) { throw 'Requires x64 Windows PowerShell Core' }
if (!$SelfTest -and ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
    $env:RUNNER_OS -cne 'Windows' -or !$env:GITHUB_RUN_ID -or !$env:GITHUB_WORKSPACE)) {
    throw 'Kernel tracing is disabled outside a disposable GitHub-hosted Windows runner'
}

$refs = @((Get-ChildItem -Path "$PSHOME/ref" -Filter '*.dll').FullName) +
    @([Diagnostics.Eventing.Reader.EventLogReader].Assembly.Location)
Add-Type -Path @("$PSScriptRoot/RustKernelAudit/Trace.cs","$PSScriptRoot/RustKernelAudit/Reader.cs") -ReferencedAssemblies $refs
[LauncherKernelAudit]::CheckLayout()
$fixture = [KernelAuditReader]::new(101,202,'C:\test','probe')
$fixture.SelfTest()
function Assert-PlainPath([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force
    while ($null -ne $item) {
        if ($item.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) { throw 'Unexpected reparse point' }
        $item = if ($item -is [IO.DirectoryInfo]) { $item.Parent } else { $item.Directory }
    }
}

if ($SelfTest) {
    Assert-PlainPath $PSCommandPath
    Assert-PlainPath $PSScriptRoot
    Write-Output '{"mode":"synthetic","decoder":"PASS","traceStarted":false,"launcherStarted":false}'
    return
}

function Invoke-Control([string]$Phase) {
    # Associate each phase with its own newly opened file and volatile key.
    # Require the actual write and the unique name in both cases.
    $path = Join-Path $audit "$probe-$Phase.tmp"
    $file = [IO.FileStream]::new($path,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,
        [IO.FileShare]::None,1,[IO.FileOptions]::WriteThrough)
    try {
        $file.Write([byte[]]@(37),0,1)
        $file.Flush($true)
    } finally {
        $file.Dispose()
        [IO.File]::Delete($path)
    }
    $leaf = "$probe-$Phase"
    if ($parentKey.OpenSubKey($leaf)) { throw 'Canary key already exists' }
    $key = $parentKey.CreateSubKey($leaf,$true,[Microsoft.Win32.RegistryOptions]::Volatile)
    try {
        $key.SetValue($leaf,37,[Microsoft.Win32.RegistryValueKind]::DWord)
        $trace.Flush()
    } finally {
        $key.Dispose()
        $parentKey.DeleteSubKey($leaf,$false)
    }
}

function Remove-KernelSandbox {
    if ($audit -cne (Join-Path $run "kernel-$nonce") -or
        !(Resolve-Path -LiteralPath $audit).Path.StartsWith("$run\",[StringComparison]::OrdinalIgnoreCase)) {
        throw 'Unexpected audit directory'
    }
    Assert-PlainPath $audit
    $pending = [Collections.Generic.Stack[string]]::new()
    $pending.Push($audit)
    while ($pending.Count) {
        foreach ($item in Get-ChildItem -Force -LiteralPath $pending.Pop()) {
            if ($item.Name -eq '.git' -or $item.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
                throw 'Unexpected entry in disposable audit directory'
            }
            if ($item.PSIsContainer) { $pending.Push($item.FullName) }
        }
    }
    Remove-Item -LiteralPath $audit -Recurse -Force
}

$project = Split-Path $PSScriptRoot -Parent
if ($project -ine (Resolve-Path -LiteralPath $env:GITHUB_WORKSPACE).Path) { throw 'Wrong CI workspace' }
$run = (Resolve-Path -LiteralPath (Join-Path $project "artifacts/agent-runs/$TaskName")).Path
Assert-PlainPath "$run/RUN.json"
$source = (Resolve-Path -LiteralPath $ExecutablePath).Path
Assert-PlainPath $source
if ([IO.Path]::GetFileName($source) -cne 'LANMinecraft.exe') { throw 'Expected LANMinecraft.exe' }
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'The hosted token is not elevated. No tracing attempted.'
}
python "$PSScriptRoot/workspace_storage.py" --check | Out-Null
if ($LASTEXITCODE) { throw 'Workspace check failed before audit' }
$number = & "$project/Program/Get-ReleaseNumber.ps1"
$commit = if ($env:LANMINECRAFT_COMMIT) { $env:LANMINECRAFT_COMMIT } else { $env:GITHUB_SHA }
$pe = & "$PSScriptRoot/Test-RustRelease.ps1" -ExecutablePath $source -CommitSha $commit -ReleaseNumber $number
if ($pe.SelfUpdate) { throw 'This audit requires a launcher without online self-update' }

$nonce = [guid]::NewGuid().ToString('N')
$audit = Join-Path $run "kernel-$nonce"
$install = Join-Path $audit 'Лаунчер Rust'
$exe = Join-Path $install 'LANMinecraft.exe'
$probe = "lm-kernel-probe-$nonce"
$trace = $null
$context = $null
$reader = $null
$parentKey = $null
$stages = [Collections.Generic.List[string]]::new()
$report = [ordered]@{
    mode = 'Windows-ETW-real-time'; version = $pe.ProductVersion; sha256 = $pe.Sha256
    scenario = 'empty fixture, bootstrap, main window, 8 seconds idle, WM_CLOSE'
    scope = 'launcher PID only, controller PID for two canaries; no Java, Steam peer or updater'
    semantics = 'file requests and successful registry mutations; no inference for other PIDs'
    rawBytes = 0; maxBufferMiB = 16; traceStopped = $false; removed = $false
}
$stage = 'staging'
[void](New-Item -ItemType Directory -Path $audit)
try {
    [void][IO.Directory]::CreateDirectory($install)
    [IO.File]::Copy($source,$exe,$false)
    if ((Get-FileHash -LiteralPath $exe).Hash -ine $pe.Sha256) { throw 'Staged binary differs' }
    $stage = 'create suspended launcher'
    $trace = [LauncherKernelAudit]::new($exe)
    $report.launcherPid = $trace.Pid
    $reader = [KernelAuditReader]::new($trace.Pid,$PID,$install,$probe)
    $stage = 'enable ETW providers'
    try {
        $trace.Start($reader)
        $stage = 'start metadata context'
        try { $context = $trace.StartContext() }
        catch {
            $reason = $_.Exception.GetBaseException()
            $code = if ($reason -is [ComponentModel.Win32Exception]) { $reason.NativeErrorCode } else { $reason.HResult }
            $stages.Add("context session failed ($code)")
        }
        $stage = 'start canary'
        $parentKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Software',$true)
        if (!$parentKey) { throw 'Canary registry parent is unavailable' }
        Invoke-Control 'start'
        $stage = 'cold startup and close'
        try { $trace.Run() }
        catch { $stages.Add("$stage (line $($_.InvocationInfo.ScriptLineNumber))") }
        $stage = 'end canary'
        Invoke-Control 'end'
    } finally {
        if ($parentKey) { $parentKey.Dispose() }
        $trace.Stop()
        if ($context) {
            $reader.PrepareRundown()
            $context.Stop()
            $report.contextLoss = $context.Lost
            $report.contextBuffers = $context.BuffersWritten
            if ($context.Lost -or $context.Wrapped) { $stages.Add('context event loss or cap') }
        }
        $report.traceStopped = $true
        $report.bootstrapWindow = $trace.SawBootstrap
        $report.mainWindow = $trace.SawMain
        $report.eventsOrBuffersLost = $trace.Lost
        $report.buffers = $trace.BuffersWritten
        $report.throughputLimitReached = $trace.Wrapped
    }
    $stage = 'verify in-memory PID-filtered trace'
    $report.droppedHeaders = $reader.DroppedHeaders
    $report.acceptedHeaders = $reader.AcceptedHeaders
    $report.badDecodes = $reader.BadDecode
    $report.controlProofsOfFour = $reader.Proofs
    $report.proofs = $reader.ProofNames
    $report.outOfFilterCount = $reader.OtherPid
    $report.droppedHeaderKinds = $reader.OutsideScope
    $report.diagnostics = $reader.Diagnostics
    $report.stackProviders = $trace.StackProviders
    $report.moduleSamples = $reader.ModuleSamples
    $report.moduleSampleUnavailable = $reader.ModuleSampleUnavailable
    $report.stackFamilies = $reader.StackFamilies
    $report.componentEvidence = $reader.Evidence
    $report.pendingIntervals = $reader.PendingIntervals
    $report.initiallyUnresolvedObjects = $reader.UnknownObjects
    $report.initiallyUnresolvedKeys = $reader.UnknownKeys
    $report.resolvedByFileKey = $reader.ResolvedByFileKey
    $report.pendingKeyWrites = $reader.PendingKeyWrites
    $report.sharedPagingPairs = $reader.SharedPagingPairs
    $report.sharedPagingWrites = $reader.SharedPagingWrites
    $report.rundownItems = $reader.RundownItems
    $report.matchedMetadata = $reader.MatchedMetadata
    $report.pagingMatches = $reader.PagingMatches
    $report.pendingKcb = $reader.PendingKcb
    $report.contextCounts = $reader.ContextCounts
    $report.registryStackMatches = $reader.ValueOwners
    $report.contextErrors = $reader.ContextErrors
    $report.contextProduct = $reader.ContextProduct
    $report.unknownPayloads = $reader.UnknownSchema
    $report.eventsForLauncher = $reader.SubjectEvents
    $report.registryEventsForLauncher = $reader.SubjectRegistryEvents
    $report.minecraftWriteRequests = $reader.SubjectFileWrites
    $report.productOutside = $reader.ProductOutside
    $report.needsReview = $reader.RequiresReview
    $report.byCategory = $reader.Counts
    if ($trace.Lost -or $trace.Wrapped -or $reader.OtherPid -or $reader.BadDecode -or $reader.UnknownSchema -or
        $reader.Proofs -ne 4 -or !$reader.SubjectFileWrites -or !$reader.SubjectRegistryEvents) {
        $stages.Add('incomplete attribution or provider coverage')
    }
    if ($reader.ContextErrors) { $stages.Add('unsupported classic ETW context') }
    if ($reader.ProductOutside -or $reader.ContextProduct) { $stages.Add('observed product write outside Minecraft') }
    if ((Get-FileHash -LiteralPath $exe).Hash -ine $pe.Sha256) { $stages.Add('executable changed') }
} catch {
    # Do not print an event, payload, private file name or registry value.
    $reason = $_.Exception.GetBaseException()
    $code = if ($reason -is [ComponentModel.Win32Exception]) { $reason.NativeErrorCode } else { $reason.HResult }
    $stages.Add("$stage ($($reason.GetType().Name) $code, line $($_.InvocationInfo.ScriptLineNumber))")
} finally {
    try { if ($trace) { $trace.Dispose() } } catch { $stages.Add('cannot close owned trace') }
    try { if ($context) { $context.Dispose() } } catch { $stages.Add('cannot close metadata trace') }
    try {
        Remove-KernelSandbox
        $report.removed = $true
    } catch { $stages.Add('cannot remove isolated audit') }
    python "$PSScriptRoot/workspace_storage.py" --check | Out-Null
    if ($LASTEXITCODE) { $stages.Add('workspace check after audit') }
    $report.errors = $stages.ToArray()
    $report.status = if ($stages.Count) { 'FAIL' } elseif ($reader.RequiresReview) { 'REVIEW' } else { 'OBSERVED' }
    $report | ConvertTo-Json -Compress -Depth 5 | Write-Output
}
if ($stages.Count) { throw 'Kernel audit did not establish a clean result. See the bounded JSON summary.' }

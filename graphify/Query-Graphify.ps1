#requires -Version 7.1
param(
    [Parameter(Mandatory, Position=0)][ValidateNotNullOrEmpty()][string]$Query,
    [ValidateRange(1, 2147483647)][int]$Budget = 800
)

$ErrorActionPreference = 'Stop'
$update = Join-Path $PSScriptRoot 'Update-Graphify.ps1'
$graph = Join-Path $PSScriptRoot 'local/graph.json'

# A second agent waits for the first to publish both the graph and its metadata.
$key = [Text.Encoding]::UTF8.GetBytes($PSScriptRoot.ToUpperInvariant())
$id = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($key))
$mutex = [Threading.Mutex]::new($false, "LANMinecraft.Graphify.$id")
$owned = $false
try {
    try { $owned = $mutex.WaitOne([TimeSpan]::FromMinutes(10)) }
    catch [Threading.AbandonedMutexException] { $owned = $true }
    if (!$owned) { throw 'Timed out waiting for another Graphify query.' }

    try { & $update -WorkingTree -Check | Out-Null }
    catch {
        Write-Verbose "Rebuilding the Graphify map: $_"
        & $update -WorkingTree | Out-Null
        & $update -WorkingTree -Check | Out-Null
    }
    & graphify query $Query --graph $graph --budget $Budget
    if ($LASTEXITCODE -ne 0) { throw "Graphify query failed with exit code $LASTEXITCODE." }
}
finally {
    if ($owned) { $mutex.ReleaseMutex() }
    $mutex.Dispose()
}

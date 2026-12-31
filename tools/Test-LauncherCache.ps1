#requires -Version 7.2
$ErrorActionPreference='Stop'
. "$PSScriptRoot/LauncherCache.ps1"
foreach ($case in @(@(1,1GB,1),@(4,12GB,4),@(6,16GB,5),@(7,11GB,6),@(7,(11GB-1),5),@(16,16GB,8),@(8,5GB,2),@(32,2GB,1))) {
    if ((Get-LauncherBuildJobs $case[0] $case[1]) -ne $case[2]) {throw "Unexpected build limit: $case"}
}

function Test-CacheDecision($Changed,[bool]$Reset) {
    $base=@{a=@{hash='one';ticks=5}; b=@{hash='two';ticks=6}}
    # Exercise the on-disk representation too, including 64-bit timestamps.
    $old=($base | ConvertTo-Json -Depth 5 | ConvertFrom-Json -AsHashtable)
    if ((Test-LauncherPackageReset $old $Changed 10 20) -ne $Reset) {throw 'Invalid cache reuse decision'}
}
$same=@{hash='one';ticks=5}
$fresh=@{hash='new';ticks=11}
Test-CacheDecision @{a=$same;b=@{hash='two';ticks=6}} $false
Test-CacheDecision @{a=$same;b=$fresh} $false
Test-CacheDecision @{a=$same} $true
Test-CacheDecision @{a=$same;c=$fresh} $true
foreach ($ticks in 1,10,21) {
    Test-CacheDecision @{a=@{hash='bad';ticks=$ticks};b=$fresh} $true
}
$ticks=[DateTime]::UtcNow.Ticks
$changed=@{a=@{hash='new';ticks=$ticks}}
$prior=@{a=@{hash='old';ticks=($ticks-10)}}
if ((Test-LauncherPackageReset $prior $changed ($ticks-1) $ticks) -or
    !(Test-LauncherPackageReset $prior $changed 0 0)) {throw 'In-flight changes were not distinguished'}
Write-Host 'Launcher cache invalidation and build limits passed.'

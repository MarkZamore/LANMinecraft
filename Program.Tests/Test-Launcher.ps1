#requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet('Release', 'Full', 'Adapters', 'AdaptersFull')][string]$Profile = 'Release',
    [switch]$WithAdapters,
    [ValidateSet('Debug', 'Release')][string]$Configuration = 'Debug',
    [switch]$NoRestore,
    [switch]$NoBuild,
    [switch]$SkipPortableIdentityAdapter,
    [string]$ResultsDirectory,
    [string]$ValidateTrx,
    [string]$ReleaseImpactPlan
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'ReleaseProfile.ps1')
$repository = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$settingsPath = Join-Path $PSScriptRoot ($Profile + '.runsettings')
$testsProject = Join-Path $PSScriptRoot 'Program.Tests.csproj'
if ($WithAdapters -and $Profile -ne 'Release') { throw '-WithAdapters is supported only with -Profile Release.' }
if ($ReleaseImpactPlan -and ($Profile -ne 'Release' -or $WithAdapters)) {
    throw '-ReleaseImpactPlan requires -Profile Release without -WithAdapters.'
}
$caseBudget = if ($WithAdapters) { 154 } else { 93 }

function Invoke-Dotnet([string[]]$DotnetArguments) {
    & dotnet @DotnetArguments
    if ($LASTEXITCODE -ne 0) { throw ('dotnet failed with exit code ' + $LASTEXITCODE) }
}

function Read-ReleaseImpactPlan([string]$Path, [string[]]$StandardSelectors) {
    try {
        $plan = Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json -AsHashtable -NoEnumerate
        if ($plan -isnot [Collections.IDictionary] -or $plan.SchemaVersion -isnot [long] -or
            $plan.SchemaVersion -ne 1 -or $plan.Scope -isnot [string] -or
            $plan.Scope -cnotin @('Standard', 'Impact') -or $plan.Methods -isnot [array] -or
            $plan.Paths -isnot [array] -or $plan.Reason -isnot [string]) {
            throw 'Invalid release impact plan schema.'
        }
        if ($plan.Scope -ceq 'Standard') {
            if ($plan.Methods.Count -ne 0) { throw 'A standard release impact plan cannot select individual methods.' }
            return $null
        }
        if ($plan.BaseCommit -isnot [string] -or $plan.HeadCommit -isnot [string] -or
            $plan.BaseCommit -cnotmatch '^[a-f0-9]{40}$' -or $plan.HeadCommit -cnotmatch '^[a-f0-9]{40}$' -or
            $plan.Methods.Count -eq 0 -or $plan.Methods.Count -ge $StandardSelectors.Count) {
            throw 'An impact plan must specify exact commits and a nonempty, strict subset of Release.'
        }

        $allowed = [Collections.Generic.HashSet[string]]::new($StandardSelectors, [StringComparer]::Ordinal)
        $selected = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        foreach ($method in $plan.Methods) {
            if ($method -isnot [string] -or $method -cnotmatch '^[A-Za-z0-9_]+\.[A-Za-z0-9_]+$') {
                throw 'An impact test method must have the exact Class.Method form.'
            }
            $selector = 'Minecraft.Tests.' + $method
            if (!$allowed.Contains($selector) -or !$selected.Add($selector)) {
                throw "Unknown or duplicate release impact method: $method."
            }
        }

        $head = & git -C $repository rev-parse --verify HEAD
        if ($LASTEXITCODE -ne 0 -or $head -cne $plan.HeadCommit) { throw 'Release impact plan does not match HEAD.' }
        $pending = & git -C $repository status --porcelain=v1 --untracked-files=normal
        if ($LASTEXITCODE -ne 0 -or $pending) { throw 'Release impact requires a clean working tree.' }

        $confirmed = & (Join-Path $PSScriptRoot 'Get-ReleaseImpact.ps1') -RepositoryRoot $repository `
            -BaseCommit $plan.BaseCommit -HeadCommit $plan.HeadCommit
        if ($confirmed.Scope -cne 'Impact' -or $confirmed.BaseCommit -cne $plan.BaseCommit -or
            $confirmed.HeadCommit -cne $plan.HeadCommit -or
            !$selected.SetEquals([string[]]@($confirmed.Methods | ForEach-Object { 'Minecraft.Tests.' + $_ }))) {
            throw 'The current dependency rules do not confirm the release impact plan.'
        }
        return [pscustomobject]@{ Selectors = @($StandardSelectors | Where-Object { $selected.Contains($_) }) }
    }
    catch {
        Write-Warning ('Release impact plan could not be verified. Running full Release. ' + $_.Exception.Message)
        return $null
    }
}

function Assert-ReleaseResults([string]$TrxPath, [string[]]$Selectors, [int]$CaseBudget) {
    if (-not (Test-Path -LiteralPath $TrxPath -PathType Leaf)) { throw 'The release run produced no TRX.' }
    [xml]$trx = Get-Content -LiteralPath $TrxPath -Raw
    $counters = $trx.SelectSingleNode("//*[local-name()='Counters']")
    $results = @($trx.SelectNodes("//*[local-name()='UnitTestResult']"))
    if ($null -eq $counters -or [int]$counters.total -le 0 -or $results.Count -eq 0) {
        throw 'The release profile executed zero tests.'
    }
    if ([int]$counters.total -ne $results.Count -or [int]$counters.passed -ne $results.Count -or
        @($results | Where-Object outcome -ne 'Passed').Count -ne 0) {
        throw 'Every selected release case must pass; failures and skipped cases reject the release.'
    }
    # Keep the compact profile and the adapter union bounded.
    if ($results.Count -gt $CaseBudget) { throw ('The release profile exceeded its ' + $CaseBudget + '-case budget; review its selectors.') }
    $expected = [Collections.Generic.HashSet[string]]::new($Selectors, [StringComparer]::Ordinal)
    $definitions = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::Ordinal)
    foreach ($definition in $trx.SelectNodes("//*[local-name()='UnitTest']")) {
        $identifier = $definition.GetAttribute('id')
        $method = $definition.SelectSingleNode("*[local-name()='TestMethod']")
        if ([string]::IsNullOrWhiteSpace($identifier) -or $null -eq $method -or $definitions.ContainsKey($identifier)) {
            throw 'The release TRX contains an invalid or duplicate test definition.'
        }
        $definitions.Add($identifier, ([string]$method.className).Split(',')[0] + '.' + [string]$method.name)
    }
    $resolved = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $executedIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($result in $results) {
        $identifier = $result.GetAttribute('testId')
        if (-not $definitions.ContainsKey($identifier) -or -not $executedIds.Add($identifier)) {
            throw 'A passed release result has no matching definition or repeats a testId.'
        }
        $name = $definitions[$identifier]
        if (-not $expected.Contains($name)) { throw ('An unexpected release method was executed: ' + $name) }
        [void]$resolved.Add($name)
    }
    $missing = @($Selectors | Where-Object { -not $resolved.Contains($_) })
    if ($missing.Count -ne 0) { throw ('Unresolved release selectors: ' + ($missing -join ', ')) }
    $ran = [Collections.Generic.HashSet[string]]::new([string[]]$results.testName, [StringComparer]::Ordinal)
    foreach ($row in $contracts) {
        if ($expected.Contains($row.Method) -and !$ran.Contains($row.Case)) {
            throw "Missing audited case $($row.Case)"
        }
    }
    return [pscustomobject]@{ Passed = $results.Count; Selectors = $Selectors.Count; Profile = 'Release' }
}

$impact = $null
if ($Profile -eq 'Release' -or $ValidateTrx) {
    $selectors = @(Read-ReleaseSelectors)
    $contracts = @(Read-ReleaseContracts $selectors)
    if ($ReleaseImpactPlan) {
        $impact = Read-ReleaseImpactPlan $ReleaseImpactPlan $selectors
        if ($null -ne $impact) {
            $selectors = $impact.Selectors
        }
    }
    elseif ($WithAdapters) {
        $selectors = @($selectors + @(Read-ReleaseSelectors 'Adapters') | Select-Object -Unique)
    }
}

$releaseScope = if ($null -eq $impact) { 'Standard' } else { 'Impact' }
if ($ValidateTrx) {
    # Exercises the real guard against saved/synthetic results without a build,
    # process launch, environment override or test run.
    Assert-ReleaseResults ([IO.Path]::GetFullPath($ValidateTrx)) $selectors $caseBudget
    return
}

Push-Location -LiteralPath $repository
try {
    if (-not $ResultsDirectory) { $ResultsDirectory = Join-Path $PSScriptRoot 'TestResults' }
    $resultsBase = [IO.Path]::GetFullPath($ResultsDirectory)
    $session = Join-Path $resultsBase ($Profile + '-' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' + [Guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory($session)
    & (Join-Path $repository 'tools/Prepare-ComponentTests.ps1')
    $probeProperty = "-p:IncludeRenderingProbe=$($Profile -eq 'Full')"
    & (Join-Path $repository 'tools/Prepare-DesktopComponentTests.ps1') -TestAssetsOnly:($Profile -ne 'Full')
    $restoreArguments = if ($NoRestore) { @('--no-restore') } else { @() }
    if (-not $NoBuild) {
        # Component fixtures are checked separately from the production EXE.
        $launcherArguments = @('build', (Join-Path $repository 'Program/Minecraft.csproj'), '-c', $Configuration) + $restoreArguments
        if ($SkipPortableIdentityAdapter) { $launcherArguments += '-p:SkipPortableIdentityAdapter=true' }
        Invoke-Dotnet $launcherArguments
        Invoke-Dotnet (@('build', $testsProject, '-c', $Configuration, '-p:BuildProjectReferences=false', $probeProperty) + $restoreArguments)
    }

    if ($Profile -eq 'Release' -and ($WithAdapters -or $null -ne $impact)) {
        [xml]$combined = Get-Content -LiteralPath $settingsPath -Raw
        $combined.RunSettings.RunConfiguration.TestCaseFilter = ($selectors | ForEach-Object { 'FullyQualifiedName=' + $_ }) -join '|'
        $settingsName = if ($WithAdapters) { 'ReleaseWithAdapters.runsettings' } else { 'ReleaseImpact.runsettings' }
        $settingsPath = Join-Path $session $settingsName
        $combined.Save($settingsPath)
    }

    Invoke-Dotnet @('test', $testsProject, '-c', $Configuration, '--no-build', '--no-restore', $probeProperty,
        '--settings', $settingsPath, '--logger', 'trx;LogFileName=tests.trx', '--results-directory', $session)
    if ($Profile -eq 'Release') {
        $summary = Assert-ReleaseResults (Join-Path $session 'tests.trx') $selectors $caseBudget
        $summary | Add-Member -NotePropertyName Scope -NotePropertyValue $releaseScope
        $summary | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $session 'summary.json') -Encoding utf8
        Write-Host ("Release gate: {0} passed cases across {1} selected methods." -f $summary.Passed, $summary.Selectors)
    }
    Write-Host ('Test results: ' + $session)
}
finally {
    Pop-Location
}

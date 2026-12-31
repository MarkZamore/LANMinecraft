#requires -Version 7.2
# Run the existing bytecode matrix, then consumers of the pinned Java catalog
# outside AdaptersFull. Never trust dotnet test's exit code for an empty suite.
[CmdletBinding()]
param([string]$ResultsDirectory = (Join-Path $PSScriptRoot '../Program.Tests/TestResults'))
$ErrorActionPreference='Stop'
$tests=Join-Path $PSScriptRoot '../Program.Tests'
$session=Join-Path ([IO.Path]::GetFullPath($ResultsDirectory)) ('Components-'+[guid]::NewGuid().ToString('N'))
& "$tests/Test-Launcher.ps1" -Profile AdaptersFull -ResultsDirectory $session
if ($LASTEXITCODE) {throw 'Adapter validation failed'}
$classes=@('NoticeOverlayAgentTests','LegacyFabricRuntimeTests','LegacyOpenAlBootstrapTests',
    'PackRuntimeLoaderReuseTests','PortableJavaEnvironmentTests','RuntimeComponentServiceTests',
    'RuntimeComponentCleanupTests','ManagedComponentServiceTests','RuntimeCatalogJavaTests')
$filter=($classes | ForEach-Object {"FullyQualifiedName~Minecraft.Tests.$_."}) -join '|'
& dotnet test "$tests/Program.Tests.csproj" -c Debug --no-build --no-restore --filter $filter --logger 'trx;LogFileName=consumers.trx' --results-directory $session
if ($LASTEXITCODE) {throw 'Component consumers failed'}
$reports=@(Get-ChildItem -LiteralPath $session -File -Recurse -Filter '*.trx')
if ($reports.Count -ne 2) {throw 'Missing component test reports'}
foreach ($report in $reports) {
    [xml]$trx=Get-Content -Raw -LiteralPath $report.FullName
    $counts=$trx.TestRun.ResultSummary.Counters
    if ([int]$counts.passed -le 0 -or $counts.passed -ne $counts.total) {throw "Skipped or failed component test in $report"}
    if ($report.Name -eq 'consumers.trx') {
        $ran=@($trx.TestRun.TestDefinitions.UnitTest | ForEach-Object {$_.TestMethod.className.Split(',')[0]})
        foreach ($class in $classes) {
            if ("Minecraft.Tests.$class" -notin $ran) {throw "Missing component coverage for $class"}
        }
    }
}

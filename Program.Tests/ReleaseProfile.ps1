function Read-ReleaseSelectors([string]$ProfileName = 'Release') {
    [xml]$settings = Get-Content -LiteralPath (Join-Path $PSScriptRoot ($ProfileName + '.runsettings')) -Raw
    $filter = [string]$settings.RunSettings.RunConfiguration.TestCaseFilter
    if ([string]::IsNullOrWhiteSpace($filter)) { throw 'The release filter is empty.' }
    $selectors = @($filter.Split('|') | ForEach-Object {
        $part = $_.Trim()
        if ($part -notmatch '^FullyQualifiedName=(Minecraft\.Tests\.[A-Za-z0-9_]+\.[A-Za-z0-9_]+)$') {
            throw ('Unsupported release selector: ' + $part)
        }
        $matches[1]
    })
    if ($selectors.Count -eq 0 -or @($selectors | Select-Object -Unique).Count -ne $selectors.Count) {
        throw 'The release profile has no selectors or contains duplicates.'
    }
    return $selectors
}

# Freeze the audited baseline, including individual xUnit theory rows.
function Read-ReleaseContracts([string[]]$Standard) {
    $lines = [IO.File]::ReadAllLines((Join-Path $PSScriptRoot 'ReleaseAudit.tsv'))
    if ($lines.Count -ne 694 -or $lines[0] -cne "Area`tDecision`tCase") { throw 'Invalid Release audit inventory.' }
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $methods = @{}
    foreach ($line in $lines[1..693]) {
        $area, $decision, $case = $line.Split([char]9)
        if ($area -cnotin 'UI','Storage','Runtime','Steam','Packs','Updates' -or
            $decision -cnotin 'Contract','Reference','Rust' -or !$case -or !$seen.Add($case)) {
            throw "Invalid or duplicate Release audit row $line"
        }
        $method = 'Minecraft.Tests.' + $case.Split('(')[0]
        if (($decision -ceq 'Contract') -ne ($method -cin $Standard)) {
            throw "Release selector disagrees with the audit for $method"
        }
        $methods[$method] = $decision
        if ($decision -ceq 'Contract') {
            [pscustomobject]@{ Method = $method; Case = "Minecraft.Tests.$case" }
        }
    }
    if ($methods.Count -ne 456) { throw 'Incomplete Release audit.' }
}

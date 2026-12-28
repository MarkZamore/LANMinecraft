[CmdletBinding()]
param(
    [string]$ChangelogPath = (Join-Path $PSScriptRoot 'Changelog.md'),
    [ValidateRange(0, 65535)][int]$ExpectedNumber = 0
)

$ErrorActionPreference = 'Stop'
$history = Get-Content -LiteralPath $ChangelogPath -Raw -Encoding utf8
$headings = [regex]::Matches($history, '(?m)^##[ \t]+([^\r\n]*)')
if ($headings.Count -lt 1 -or $headings.Count -gt 65535) {
    throw 'Expected a launcher release history within the EXE version range.'
}

$latest = $headings.Count
for ($index = 0; $index -lt $latest; $index++) {
    $number = $latest - $index
    if ($headings[$index].Groups[1].Value.Trim() -cne [string]$number) {
        throw "Expected ## $number in the launcher history. Check for missing or duplicate releases."
    }
}
if ($ExpectedNumber -ne 0 -and $ExpectedNumber -ne $latest) {
    throw "Release $ExpectedNumber differs from the newest launcher entry ($latest)."
}
return $latest

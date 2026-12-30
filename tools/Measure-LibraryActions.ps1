#requires -Version 7.4
# Invoke just the two allowed navigation actions inside the measured process.
# No foreground activation, global mouse, keyboard, clipboard or desktop search.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][int] $SubjectId,
    [Parameter(Mandatory)][long] $Window,
    [Parameter(Mandatory)][string] $Executable
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$path = (Resolve-Path -LiteralPath $Executable).Path
$rootPath = (Resolve-Path -LiteralPath "$PSScriptRoot/../artifacts/agent-runs").Path
if (!$path.StartsWith("$rootPath\", [StringComparison]::OrdinalIgnoreCase) -or
    (Split-Path $path -Leaf) -cne 'LANMinecraft.exe') { throw 'Only isolated launcher fixtures are allowed' }
$process = Get-Process -Id $SubjectId
if ($process.Path -ne $path) { throw 'Process path mismatch' }
$root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr]$Window)
$element = [Windows.Automation.AutomationElement]
$condition = [Windows.Automation.PropertyCondition]
$button = $condition::new($element::ControlTypeProperty, [Windows.Automation.ControlType]::Button)
$visible = $condition::new($element::IsOffscreenProperty, $false)
$open = [Windows.Automation.AndCondition]::new($button, $visible,
    $condition::new($element::NameProperty, 'Библиотека'))
$back = [Windows.Automation.AndCondition]::new($button, $visible,
    $condition::new($element::NameProperty, 'Вернуться в лаунчер'))
$badges = [Windows.Automation.OrCondition]::new(
    $condition::new($element::HelpTextProperty, 'Низкие требования'),
    $condition::new($element::HelpTextProperty, 'Средние требования'),
    $condition::new($element::HelpTextProperty, 'Высокие требования'))
$cards = [Windows.Automation.AndCondition]::new($button, $badges)
$visibleCard = [Windows.Automation.AndCondition]::new($cards, $visible)
$scope = [Windows.Automation.TreeScope]::Descendants

function Assert-LibrarySubject {
    if ($process.HasExited -or $process.Path -ne $path -or
        $root.Current.ProcessId -ne $SubjectId -or $root.Current.NativeWindowHandle -ne $Window -or
        $root.Current.Name -cne 'LANMinecraft') {
        throw 'The original launcher window changed'
    }
}

function Wait-LibraryElement($Filter, [string] $Stage) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        try {
            $found = $root.FindFirst($scope, $Filter)
            if ($null -ne $found -and $found.Current.ProcessId -eq $SubjectId -and $found.Current.IsEnabled) {
                return $found
            }
        } catch [Windows.Automation.ElementNotAvailableException] {}
        Start-Sleep -Milliseconds 8
    } while ($timer.ElapsedMilliseconds -lt 7000)
    throw "Expected a visible, enabled element during $Stage"
}

function Get-LibraryAction($Node, [ValidateSet('Библиотека','Вернуться в лаунчер')][string] $Name) {
    Assert-LibrarySubject
    if ($Node.Current.ProcessId -ne $SubjectId -or $Node.Current.Name -cne $Name -or
        $Node.Current.ControlType -ne [Windows.Automation.ControlType]::Button -or
        !$Node.Current.IsEnabled -or $Node.Current.IsOffscreen) { throw 'Invalid navigation target' }
    $Node.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern)
}

Assert-LibrarySubject
$homeButton = Wait-LibraryElement $open 'initial screen'
$results = @()
foreach ($index in 1..6) {
    $action = Get-LibraryAction $homeButton 'Библиотека'
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $action.Invoke()
    $buttonBack = Wait-LibraryElement $back 'library header'
    $headerMs = $clock.Elapsed.TotalMilliseconds
    $first = Wait-LibraryElement $visibleCard 'first visible catalog card'
    $cardMs = $clock.Elapsed.TotalMilliseconds
    Start-Sleep -Milliseconds 300
    $count = $root.FindAll($scope, $cards).Count
    $visibleCount = $root.FindAll($scope, $visibleCard).Count
    $action = Get-LibraryAction $buttonBack 'Вернуться в лаунчер'
    $clock.Restart()
    $action.Invoke()
    $homeButton = Wait-LibraryElement $open 'home after library'
    $returnMs = $clock.Elapsed.TotalMilliseconds
    $results += [ordered]@{
        header = [math]::Round($headerMs, 2)
        card = [math]::Round($cardMs, 2)
        home = [math]::Round($returnMs, 2)
        cards = $count
        visible = $visibleCount
    }
    Start-Sleep -Milliseconds 300
}
Assert-LibrarySubject
$results | ConvertTo-Json -Compress

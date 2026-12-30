#requires -Version 7.4
# Called only by play.py inside the same private desktop as its owned window.
param(
    [Parameter(Mandatory)][int]$SubjectId,
    [Parameter(Mandatory)][long]$Birth,
    [Parameter(Mandatory)][long]$Window,
    [Parameter(Mandatory)][ValidatePattern('^LanMcQA[0-9a-f]{32}$')][string]$Desktop,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{64}$')][string]$Sha256,
    [Parameter(Mandatory)][ValidateSet('Play','Running','Idle')][string]$Mode
)
$ErrorActionPreference = 'Stop'
try {
    Add-Type -AssemblyName UIAutomationClient
    Add-Type -AssemblyName UIAutomationTypes
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class PrivateDesktop {
    [DllImport("kernel32")] static extern uint GetCurrentThreadId();
    [DllImport("user32")] static extern IntPtr GetThreadDesktop(uint thread);
    [DllImport("user32", CharSet=CharSet.Unicode)]
    static extern bool GetUserObjectInformation(IntPtr obj, int index, StringBuilder name, int size, out int length);
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    [DllImport("user32", CharSet=CharSet.Unicode)]
    static extern int GetClassName(IntPtr window, StringBuilder buffer, int size);
    static bool Named(uint thread, string expected) {
        var name = new StringBuilder(128);
        return GetUserObjectInformation(GetThreadDesktop(thread), 2, name, name.Capacity*2, out _)
            && name.ToString() == expected;
    }
    public static bool Matches(IntPtr window, uint pid, string desktop) {
        uint thread = GetWindowThreadProcessId(window, out uint owner);
        var name = new StringBuilder(128);
        return thread != 0 && owner == pid && GetClassName(window, name, name.Capacity) > 0
            && name.ToString() == "LANMinecraft.Rust.MainWindow"
            && Named(thread, desktop) && Named(GetCurrentThreadId(), desktop);
    }
}
'@
    $install = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../../artifacts/agent-runs/rust-migration/runtime/Игра QA'))
    $exe = Join-Path $install 'LANMinecraft.exe'
    $subject = Get-Process -Id $SubjectId
    function Assert-QAWindow {
        if ($subject.HasExited -or $subject.StartTime.ToFileTimeUtc() -ne $Birth -or
            $subject.Path -ne $exe -or ![PrivateDesktop]::Matches([IntPtr]$Window, $SubjectId, $Desktop)) { exit 12 }
    }
    Assert-QAWindow
    $element = [Windows.Automation.AutomationElement]
    $root = $element::FromHandle([IntPtr]$Window)
    $scope = [Windows.Automation.TreeScope]::Descendants
    function Find-QANode($Kind, [string]$Name) {
        $condition = [Windows.Automation.AndCondition]::new(
            [Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $Kind),
            [Windows.Automation.PropertyCondition]::new($element::NameProperty, $Name))
        $found = $root.FindAll($scope, $condition)
        if ($found.Count -eq 1 -and $found[0].Current.ProcessId -eq $SubjectId -and
            !$found[0].Current.IsOffscreen) { return $found[0] }
    }
    $caption = if ($Mode -eq 'Running') { 'Игра запущена' } else { 'Играть' }
    $kind = [Windows.Automation.ControlType]
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        Assert-QAWindow
        if ($root.Current.ProcessId -ne $SubjectId -or $root.Current.NativeWindowHandle -ne $Window -or
            $root.Current.Name -cne 'LANMinecraft') { exit 13 }
        try {
            $button = Find-QANode $kind::Button $caption
            if ($button -and $button.Current.IsEnabled -eq ($Mode -ne 'Running') -and
                ((Find-QANode $kind::ComboBox 'Сборка Minecraft Java Edition*') -or
                    (Find-QANode $kind::ComboBox 'Сборка Minecraft Java Edition')) -and
                (Find-QANode $kind::Edit 'Имя ExamplePlayer') -and (Find-QANode $kind::Edit 'Память 4 ГБ')) {
                break
            }
        } catch [Windows.Automation.ElementNotAvailableException] {}
        if ($clock.Elapsed.TotalSeconds -ge 80) { exit 14 }
        Start-Sleep -Milliseconds 300
    } while ($true)
    if ($Mode -ne 'Play') { exit 0 }
    if ((Get-FileHash -LiteralPath $exe).Hash -ine $Sha256 -or
        [IO.File]::ReadAllText("$install/.runtime-qa") -cne 'lm-runtime-qa' -or
        [IO.File]::ReadAllText("$install/.desktop-qa") -cne 'lm-desktop-qa') { exit 15 }
    $profile = Get-Content -Raw -LiteralPath "$install/Minecraft/Personal/settings.json" | ConvertFrom-Json
    if ($profile.playerName -cne 'ExamplePlayer' -or $profile.maxMemoryGb -ne 4 -or
        $profile.clientRelativePath -cne 'Minecraft Java Edition' -or
        $profile.addedPackRelativePaths.Count -ne 1 -or $profile.addedPackRelativePaths[0] -cne 'Minecraft Java Edition') { exit 16 }
    $action = $button.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern)
    Assert-QAWindow
    if ($button.Current.Name -cne 'Играть' -or $button.Current.ProcessId -ne $SubjectId -or
        $button.Current.ControlType -ne $kind::Button -or !$button.Current.IsEnabled -or
        $button.Current.IsOffscreen -or !$root.Current.IsEnabled) { exit 17 }
    # The one invocation is never retried, including after a COM failure.
    $action.Invoke()
    exit 0
} catch {
    # Do not expose the Windows profile, process command lines or player data.
    exit 18
}

param(
    [Parameter(Mandatory)][int]$AppProcessId,
    [Parameter(Mandatory)][string]$ResultPath
)

$ErrorActionPreference = 'Stop'
$result = [ordered]@{
    step = 'Locate shell.window'
    expected = 'Visible UIA Window owned by the launched process'
    actual = ''
    error = ''
}
$code = 1

try {
    Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
    $pidCondition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ProcessIdProperty, $AppProcessId)
    $roleCondition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ControlTypeProperty,
        [Windows.Automation.ControlType]::Window)
    $condition = [Windows.Automation.AndCondition]::new($pidCondition, $roleCondition)
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    do {
        $window = [Windows.Automation.AutomationElement]::RootElement.FindFirst(
            [Windows.Automation.TreeScope]::Children, $condition)
        if ($window -and -not $window.Current.IsOffscreen) { break }
        $window = $null
        Start-Sleep -Milliseconds 100
    } while ($deadline.Elapsed.TotalSeconds -lt 20)
    if (-not $window) { throw 'Timed out waiting for a visible UIA Window.' }

    $result.step = 'Read shell.title'
    $result.expected = 'Sqarvo'
    $result.actual = $window.Current.Name
    if ($result.actual -cne $result.expected) { throw 'Unexpected accessible window title.' }

    $result.step = 'Close shell.window'
    $result.expected = 'UIA WindowPattern.Close returns'
    $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).Close()
    $result.actual = 'Accessible title Sqarvo; UIA close returned'
    $code = 0
} catch {
    $result.error = $_.Exception.Message
} finally {
    $result | ConvertTo-Json | Set-Content -LiteralPath $ResultPath -Encoding UTF8
}
exit $code

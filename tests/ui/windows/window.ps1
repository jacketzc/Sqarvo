# shell.window: discover the application's own window, then request normal close.
param([Parameter(Mandatory)][string]$Exe, [switch]$IsolatedDesktop)
$ErrorActionPreference = 'Stop'
$timer = [Diagnostics.Stopwatch]::StartNew()
$root = Join-Path ([IO.Path]::GetTempPath()) ("sqarvo-uia-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $root | Out-Null
$case = [ordered]@{test='shell.window'; outcome='BLOCKED'; step='environment'; expected='isolated desktop and executable'; actual='unavailable'; duration=0}
$process = $null
function Wait-MainWindow($process) {
    $condition = New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::ProcessIdProperty, $process.Id)
    while ($timer.Elapsed.TotalSeconds -lt 20 -and !$process.HasExited) {
        $window = [Windows.Automation.AutomationElement]::RootElement.FindFirst([Windows.Automation.TreeScope]::Children, $condition)
        if ($window -and $window.Current.AutomationId -eq 'shell.window' -and
            $window.Current.ControlType -eq [Windows.Automation.ControlType]::Window -and
            $window.Current.Name -match 'Sqarvo') { return $window }
        Start-Sleep -Milliseconds 100
    }
    throw 'Window unavailable'
}
try {
    if ($IsolatedDesktop -and [Environment]::UserInteractive -and (Test-Path -LiteralPath $Exe -PathType Leaf) -and
        !(Get-Process -Name Sqarvo,sqarvo-backend -ErrorAction SilentlyContinue)) {
        Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
        $case.outcome = 'FAIL'
        $case.step = 'start'
        $case.expected = 'Sqarvo window'
        $process = Start-Process -FilePath $Exe -WorkingDirectory $root -PassThru -ArgumentList @(
            '--theme=dark', '--lang=zh', '--qa-tier=compact')
        $window = Wait-MainWindow $process
        $case.step = 'close'
        $case.expected = 'exit 0 without companion'
        $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).Close()
        if (!$process.WaitForExit(15000) -or $process.ExitCode -ne 0 -or
            (Get-Process -Name sqarvo-backend -ErrorAction SilentlyContinue)) { throw 'Exit failed' }
        $case.actual = $case.expected
        $case.outcome = 'PASS'
    }
} catch { $case.actual = $_.Exception.GetType().Name }
finally {
    if ($process -and !$process.HasExited) { $process.Kill(); $null = $process.WaitForExit(5000) }
    $case.duration = $timer.Elapsed.TotalSeconds
    ConvertTo-Json -InputObject @($case) | Set-Content -Encoding UTF8 (Join-Path $root 'report.json')
}
"UI TEST: $($case.outcome)"
"Passed: $([int]($case.outcome -eq 'PASS'))"
"Failed: $([int]($case.outcome -eq 'FAIL'))"
"Skipped: $([int]($case.outcome -eq 'BLOCKED'))"
"Duration: $($case.duration)s"
if ($case.outcome -eq 'BLOCKED') { exit 3 }
if ($case.outcome -eq 'FAIL') {
    "Test: shell.window | Step: $($case.step) | Expected: $($case.expected) | Actual: $($case.actual) | Error: window lifecycle | Diagnostic: $root"
    exit 1
}
exit 0

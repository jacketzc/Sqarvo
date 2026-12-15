param([Parameter(Mandatory)][string]$AppPath)

$ErrorActionPreference = 'Stop'
$run = Join-Path $PSScriptRoot "results/run.$([guid]::NewGuid())"
New-Item -ItemType Directory -Path $run | Out-Null
$timer = [Diagnostics.Stopwatch]::StartNew()
$window = $null
$app = $null
$case = [ordered]@{
    test = 'shell.start-close'
    components = @('shell.window', 'shell.title')
    outcome = 'BLOCKED'
    step = 'Check prerequisites'
    expected = 'Interactive Windows desktop, app executable, and UI Automation'
    actual = ''
    error = ''
    diagnostic = ''
    duration = 0
}
$code = 3

function Wait-ForWindow($Process) {
    $pidCondition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ProcessIdProperty, $Process.Id)
    $roleCondition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ControlTypeProperty,
        [Windows.Automation.ControlType]::Window)
    $condition = [Windows.Automation.AndCondition]::new($pidCondition, $roleCondition)
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ($Process.HasExited) { throw "App exited during startup ($($Process.ExitCode))." }
        $element = [Windows.Automation.AutomationElement]::RootElement.FindFirst(
            [Windows.Automation.TreeScope]::Children, $condition)
        if ($element -and -not $element.Current.IsOffscreen) { return $element }
        Start-Sleep -Milliseconds 100
    } while ($deadline.Elapsed.TotalSeconds -lt 20)
    throw 'Timed out waiting for a visible UIA Window owned by the app.'
}

try {
    if (-not [Environment]::UserInteractive -or (Get-Process -Id $PID).SessionId -eq 0) {
        throw 'Interactive Windows desktop required.'
    }
    $exe = Get-Item -LiteralPath $AppPath
    if ($exe.PSIsContainer -or $exe.Extension -ne '.exe') { throw 'AppPath must be an executable file.' }
    Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes

    $case.step = 'Launch and locate shell.window'
    $case.expected = 'Visible UIA Window owned by the launched process'
    $code = 1
    $case.outcome = 'FAIL'
    $start = [Diagnostics.ProcessStartInfo]::new($exe.FullName)
    $start.UseShellExecute = $false
    $start.WorkingDirectory = $run
    foreach ($key in 'APPDATA', 'LOCALAPPDATA', 'TEMP', 'TMP') {
        $directory = Join-Path $run $key
        New-Item -ItemType Directory -Path $directory | Out-Null
        $start.EnvironmentVariables[$key] = $directory
    }
    $app = [Diagnostics.Process]::Start($start)
    $window = Wait-ForWindow $app

    $case.step = 'Read shell.title'
    $case.expected = 'Sqarvo'
    $case.actual = $window.Current.Name
    if ($case.actual -cne $case.expected) { throw 'Unexpected accessible window title.' }

    $case.step = 'Close shell.window and wait for process exit'
    $case.expected = 'UIA WindowPattern.Close, followed by process exit code 0'
    $case.actual = 'App still running'
    $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).Close()
    if (-not $app.WaitForExit(10000)) { throw 'App did not exit after UIA close.' }
    $case.actual = "Accessible title Sqarvo, process exit code $($app.ExitCode)"
    if ($app.ExitCode -ne 0) { throw 'App exited unsuccessfully.' }
    $case.outcome = 'PASS'
    $code = 0
} catch {
    $case.error = $_.Exception.Message
    if (-not $case.actual) { $case.actual = $case.error }
    New-Item -ItemType Directory -Path (Join-Path $run 'logs') | Out-Null
    $case.diagnostic = Join-Path $run 'logs/shell.txt'
    $_ | Out-String | Set-Content -LiteralPath $case.diagnostic
} finally {
    if ($app) {
        try {
            if (-not $app.HasExited) {
                $app.Kill()
                if (-not $app.WaitForExit(5000)) { throw 'Test app survived cleanup.' }
            }
        } catch {
            $case.error = "$($case.error) Cleanup: $($_.Exception.Message)"
            $case.outcome = 'FAIL'
            $code = 1
        } finally {
            $app.Dispose()
        }
    }
    $case.duration = [Math]::Round($timer.Elapsed.TotalSeconds, 3)
    @{ outcome = $case.outcome; cases = @($case) } |
        ConvertTo-Json -Depth 5 | Set-Content -Encoding UTF8 -LiteralPath (Join-Path $run 'report.json')
}

"UI TEST: $($case.outcome)"
"Passed: $([int]($code -eq 0))"
"Failed: $([int]($code -eq 1))"
if ($code -eq 3) { 'Skipped: 1' }
"Duration: $($case.duration.ToString('0.0', [Globalization.CultureInfo]::InvariantCulture))s"
if ($code -ne 0) {
    foreach ($key in 'Test', 'Step', 'Expected', 'Actual', 'Error', 'Diagnostic') {
        "${key}: $($case[$key.ToLowerInvariant()])"
    }
}
exit $code

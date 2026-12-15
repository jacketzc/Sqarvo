param(
    [Parameter(Mandatory)][string]$AppPath,
    [ValidateSet('Shell', 'Editor', 'EditorInput', 'Grid')][string]$Scenario = 'Shell'
)

$probeName = if ($Scenario -eq 'EditorInput') { 'editor' } else { $Scenario.ToLowerInvariant() }
$scenarios = @{
    Shell = @{ test = 'shell.start-close'; components = @('shell.window', 'shell.title') }
    Editor = @{ test = 'editor.input-restore-close'; components = @('tabs.query.editor') }
    EditorInput = @{ test = 'editor.targeted-input-close'; components = @('tabs.query.editor') }
    Grid = @{ test = 'grid.recycle-selection-draft'; components = @('data_page.grid', 'data_page.grid.header', 'data_page.grid.cell') }
}

$ErrorActionPreference = 'Stop'
$run = Join-Path $PSScriptRoot "results/run.$([guid]::NewGuid())"
New-Item -ItemType Directory -Path $run | Out-Null
$timer = [Diagnostics.Stopwatch]::StartNew()
$probe = $null
$app = $null
$case = [ordered]@{
    test = $scenarios[$Scenario].test
    components = $scenarios[$Scenario].components
    outcome = 'BLOCKED'
    step = 'Check prerequisites'
    expected = 'Interactive Windows desktop, app executable, and UI Automation'
    actual = ''
    error = ''
    diagnostic = ''
    duration = 0
}
$code = 3

function Test-InteractiveDesktop {
    if (-not [Environment]::UserInteractive -or (Get-Process -Id $PID).SessionId -eq 0) {
        return $false
    }

    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class ShellTestDesktop
{
    [DllImport("wtsapi32.dll", CharSet = CharSet.Unicode)]
    private static extern bool WTSQuerySessionInformation(
        IntPtr server, int session, int informationClass, out IntPtr buffer, out int bytes);
    [DllImport("wtsapi32.dll")]
    private static extern void WTSFreeMemory(IntPtr buffer);
    [DllImport("user32.dll")]
    private static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
    [DllImport("user32.dll")]
    private static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern bool GetUserObjectInformation(
        IntPtr handle, int index, StringBuilder buffer, int bytes, out int needed);

    public static bool IsDefaultInputDesktop()
    {
        IntPtr state;
        int bytes;
        // Query WTSConnectState for the current session. WTSActive is zero.
        if (!WTSQuerySessionInformation(IntPtr.Zero, -1, 8, out state, out bytes)) return false;
        try
        {
            if (bytes < sizeof(int) || Marshal.ReadInt32(state) != 0) return false;
        }
        finally
        {
            WTSFreeMemory(state);
        }

        var desktop = OpenInputDesktop(0, false, 1); // DESKTOP_READOBJECTS
        if (desktop == IntPtr.Zero) return false;
        try
        {
            var name = new StringBuilder(256);
            int needed;
            return GetUserObjectInformation(desktop, 2, name, name.Capacity * 2, out needed) &&
                String.Equals(name.ToString(), "Default", StringComparison.OrdinalIgnoreCase);
        }
        finally
        {
            CloseDesktop(desktop);
        }
    }
}
"@
    return [ShellTestDesktop]::IsDefaultInputDesktop()
}

try {
    if (-not (Test-InteractiveDesktop)) {
        throw 'An unlocked interactive Windows desktop is required.'
    }
    $exe = Get-Item -LiteralPath $AppPath
    if ($exe.PSIsContainer -or $exe.Extension -ne '.exe') { throw 'AppPath must be an executable file.' }
    Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes

    $case.step = 'Launch app'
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
    $case.step = 'Run UIA watchdog'
    $case.expected = 'Selected UIA scenario completes within 35 seconds'
    $probeResult = Join-Path $run 'uia.json'
    $probeScript = Join-Path $PSScriptRoot "$probeName-probe.ps1"
    $probeStart = [Diagnostics.ProcessStartInfo]::new((Join-Path $PSHOME 'powershell.exe'))
    $probeStart.UseShellExecute = $false
    $probeStart.CreateNoWindow = $true
    $probeStart.WorkingDirectory = $run
    $probeStart.Arguments = "-NoProfile -NonInteractive -Mta -File `"$probeScript`" -AppProcessId $($app.Id) -ResultPath `"$probeResult`""
    if ($Scenario -eq 'EditorInput') { $probeStart.Arguments += ' -InputOnly' }
    $probe = [Diagnostics.Process]::Start($probeStart)
    if (-not $probe.WaitForExit(35000)) { throw 'UIA worker exceeded the 35-second deadline.' }
    if (-not (Test-Path -LiteralPath $probeResult -PathType Leaf)) {
        throw "UIA worker exited with code $($probe.ExitCode) without a result."
    }
    $result = Get-Content -Raw -LiteralPath $probeResult | ConvertFrom-Json
    if ($Scenario -eq 'EditorInput' -and $result.test -cne $case.test) {
        throw 'Unexpected editor probe scenario.'
    }
    # A deferred focus block still requires a clean exit after the editor closed.
    $blockedAfterClose = $Scenario -eq 'Editor' -and $probe.ExitCode -eq 3 -and $result.editorHwndDestroyed
    if ($probe.ExitCode -eq 0 -or $blockedAfterClose) {
        $case.step = 'Wait for process exit'
        $case.expected = 'UIA WindowPattern.Close, followed by process exit code 0'
        if ($Scenario -eq 'EditorInput') {
            $case.expected = 'Targeted Unicode input, selection, undo/redo, editor HWND destruction and process exit code 0'
        }
        $case.actual = 'App still running'
        if (-not $app.WaitForExit(10000)) { throw 'App did not exit after UIA close.' }
        $case.actual = "$($result.actual), process exit code $($app.ExitCode)"
        if ($app.ExitCode -ne 0) { throw 'App exited unsuccessfully.' }
    }
    if ($probe.ExitCode -ne 0) {
        $case.step = $result.step
        $case.expected = $result.expected
        if (-not $blockedAfterClose) { $case.actual = $result.actual }
        if ($probe.ExitCode -eq 3 -and $Scenario -ne 'Shell') {
            $case.outcome = 'BLOCKED'
            $code = 3
        }
        throw $result.error
    }
    $case.outcome = 'PASS'
    $code = 0
} catch {
    $case.error = $_.Exception.Message
    if (-not $case.actual) { $case.actual = $case.error }
    New-Item -ItemType Directory -Path (Join-Path $run 'logs') | Out-Null
    $case.diagnostic = Join-Path $run "logs/$probeName.txt"
    $_ | Out-String | Set-Content -LiteralPath $case.diagnostic
} finally {
    foreach ($process in @($probe, $app)) {
        if (-not $process) { continue }
        try {
            if (-not $process.HasExited) {
                $process.Kill()
                if (-not $process.WaitForExit(5000)) { throw "Test process $($process.Id) survived cleanup." }
            }
        } catch {
            $case.error = "$($case.error) Cleanup: $($_.Exception.Message)"
            $case.outcome = 'FAIL'
            $code = 1
        } finally {
            $process.Dispose()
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

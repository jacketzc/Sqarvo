# tabs.query.editor - two independent buffers, keyboard focus, undo and restore.
param([Parameter(Mandatory)][string]$Exe, [switch]$IsolatedDesktop)
$ErrorActionPreference = 'Stop'
$timer = [Diagnostics.Stopwatch]::StartNew()
$root = Join-Path ([IO.Path]::GetTempPath()) ("sqarvo-editor-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $root | Out-Null
$case = [ordered]@{test='tabs.query.editor'; outcome='BLOCKED'; step='environment'
    expected='isolated desktop, STA and EditorHost'; actual='unavailable'; duration=0}
$process = $null

function Wait-EditorState($step, $expected, [scriptblock]$probe) {
    $case.step = $step
    $case.expected = $expected
    $deadline = $timer.Elapsed.TotalSeconds + 8
    do {
        if ($process.HasExited) { throw 'Host exited' }
        try { if (& $probe) { return } }
        catch [Windows.Automation.ElementNotAvailableException] { }
        Start-Sleep -Milliseconds 80
    } while ($timer.Elapsed.TotalSeconds -lt $deadline)
    throw 'Condition timed out'
}

function Find-EditorElement($parent, $id) {
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::AutomationIdProperty, $id)
    $parent.FindFirst([Windows.Automation.TreeScope]::Descendants, $condition)
}

function Test-EditorFocus {
    $focus = [Windows.Automation.AutomationElement]::FocusedElement
    $focus -and $focus.Current.ProcessId -eq $process.Id -and
        $focus.Current.AutomationId -eq 'tabs.query.editor.input' -and
        $focus.Current.Name -ceq $editorName
}

function Assert-EditorText($step, $text) {
    Wait-EditorState $step 'focused SQL editor with exact synthetic text' {
        $control = Find-EditorElement $window 'tabs.query.editor'
        $control -and $control.Current.Name -ceq $editorName -and
            $control.Current.IsEnabled -and !$control.Current.IsOffscreen -and
            $control.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value -ceq $text -and
            (Test-EditorFocus)
    }
}

function Send-EditorKeys($keys) {
    if (!(Test-EditorFocus)) { throw 'Lost editor focus' }
    [Windows.Forms.SendKeys]::SendWait($keys)
}

try {
    if ($IsolatedDesktop -and [Environment]::UserInteractive -and
        [Threading.Thread]::CurrentThread.ApartmentState -eq 'STA' -and
        (Test-Path -LiteralPath $Exe -PathType Leaf) -and
        [IO.Path]::GetFileName($Exe) -eq 'EditorHost.exe' -and
        !(Get-Process -Name EditorHost,Sqarvo,sqarvo-backend -ErrorAction SilentlyContinue)) {
        Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes,System.Windows.Forms
        $editorName = "SQL $([char]0x7f16)$([char]0x8f91)$([char]0x5668)"
        $launch = [Diagnostics.ProcessStartInfo]::new((Resolve-Path -LiteralPath $Exe).Path, '--isolated-ui')
        $launch.UseShellExecute = $false
        $launch.WorkingDirectory = $root
        foreach ($name in 'APPDATA','LOCALAPPDATA','DOTNET_CLI_HOME') {
            $path = Join-Path $root $name
            New-Item -ItemType Directory -Path $path | Out-Null
            $launch.EnvironmentVariables[$name] = $path
        }
        $case.outcome = 'FAIL'
        $process = [Diagnostics.Process]::Start($launch)
        $pidCondition = [Windows.Automation.PropertyCondition]::new(
            [Windows.Automation.AutomationElement]::ProcessIdProperty, $process.Id)
        Wait-EditorState 'start' 'editor test window' {
            $script:window = [Windows.Automation.AutomationElement]::RootElement.FindFirst(
                [Windows.Automation.TreeScope]::Children, $pidCondition)
            $window -and $window.Current.AutomationId -eq 'editor.host' -and
                $window.Current.ControlType -eq [Windows.Automation.ControlType]::Window
        }
        $first = "a'$([char]0x4e2d)'$([char]13)$([char]10)b$([char]10)c$([char]13)d"
        Assert-EditorText 'initial focus' $first
        Send-EditorKeys '^{ENTER}'
        Wait-EditorState 'execution route' 'one permitted gesture without executing SQL' {
            $window.Current.Name -ceq 'EditorHost 1'
        }
        Assert-EditorText 'execution leaves input intact' $first
        Send-EditorKeys 'x'
        Assert-EditorText 'input' "x$first"
        Send-EditorKeys '{F6}'
        Assert-EditorText 'switch' 'second'
        Send-EditorKeys '{TAB}'
        Assert-EditorText 'indent' '    second'
        Send-EditorKeys '{F6}'
        Assert-EditorText 'return' "x$first"
        Send-EditorKeys '^z'
        Assert-EditorText 'undo' $first
        Send-EditorKeys '^+z'
        Assert-EditorText 'redo' "x$first"
        Send-EditorKeys '{F6}'
        Assert-EditorText 'independent history' '    second'
        Send-EditorKeys '^z'
        Assert-EditorText 'peer undo' 'second'
        $pattern = $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern)
        $pattern.SetWindowVisualState([Windows.Automation.WindowVisualState]::Minimized)
        Wait-EditorState 'minimize' 'minimized' { $pattern.Current.WindowVisualState -eq 'Minimized' }
        $pattern.SetWindowVisualState([Windows.Automation.WindowVisualState]::Normal)
        Assert-EditorText 'restore' 'second'
        $case.step = 'close'
        $case.expected = 'exit 0'
        $pattern.Close()
        if (!$process.WaitForExit(5000) -or $process.ExitCode -ne 0) { throw 'Exit failed' }
        $case.actual = $case.expected
        $case.outcome = 'PASS'
    }
} catch { $case.actual = $_.Exception.GetType().Name }
finally {
    if ($process -and !$process.HasExited) {
        $process.Kill()
        if (!$process.WaitForExit(5000)) { $case.actual = 'Cleanup failed'; $case.outcome = 'FAIL' }
    }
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
    "Test: $($case.test) | Step: $($case.step) | Expected: $($case.expected) | Actual: $($case.actual) | Error: editor interaction | Diagnostic: $root"
    exit 1
}
exit 0

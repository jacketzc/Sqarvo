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
    $case.actual = 'condition not yet observed'
    $deadline = $timer.Elapsed.TotalSeconds + 8
    do {
        if ($process.HasExited) {
            $case.actual = "host exited, code=$($process.ExitCode)"
            throw 'Host exited'
        }
        try { if (& $probe) { return } }
        catch [Windows.Automation.ElementNotAvailableException] { $case.actual = 'element unavailable' }
        Start-Sleep -Milliseconds 80
    } while ($timer.Elapsed.TotalSeconds -lt $deadline)
    $case.actual = "timeout after 8s, $($case.actual)"
    throw 'Condition timed out'
}

function Get-TextShape([string]$value) {
    $pairs = [regex]::Matches($value, "\r\n").Count
    $cr = [regex]::Matches($value, "\r").Count - $pairs
    $lf = [regex]::Matches($value, "\n").Count - $pairs
    "units=$($value.Length) CRLF=$pairs CR=$cr LF=$lf"
}

function Test-EditorFocus([string]$expectedText, [switch]$VerifyValue) {
    $foreground = [EditorChecks.EditorWindow]::GetForegroundWindow().ToInt64()
    $case.actual = "host not foreground, no foreground=$($foreground -eq 0)"
    if (!$foreground -or $foreground -ne $hostHandle) { return $false }
    # Query the host's own provider. Global UIA focus may refer to another provider.
    $inputId = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::AutomationIdProperty, 'tabs.query.editor.input')
    $inputs = $window.FindAll([Windows.Automation.TreeScope]::Descendants, $inputId)
    $focused = @($inputs | Where-Object { $_.Current.HasKeyboardFocus })
    $case.actual = "input count=$($inputs.Count) focused=$($focused.Count)"
    if ($focused.Count -ne 1) { return $false }
    $focus = $focused[0]
    if ($focus.Current.ProcessId -ne $process.Id) {
        $case.actual = 'focus outside test process'
        return $false
    }
    $idMatches = $focus.Current.AutomationId -ceq 'tabs.query.editor.input'
    $nameMatches = $focus.Current.Name -ceq $editorName
    $hasFocus = $focus.Current.HasKeyboardFocus
    $role = $focus.Current.ControlType
    $case.actual = "input role=$($role.ProgrammaticName) idMatch=$idMatches nameMatch=$nameMatches keyboardFocus=$hasFocus"
    if (!$idMatches -or !$nameMatches -or !$hasFocus -or $role -ne [Windows.Automation.ControlType]::Document) {
        return $false
    }

    # Follow the focused input to its own editor. Both tabs legitimately use the same ID.
    $walker = [Windows.Automation.TreeWalker]::RawViewWalker
    $control = $walker.GetParent($focus)
    while ($control -and $control.Current.ProcessId -eq $process.Id -and
           $control.Current.AutomationId -cne 'tabs.query.editor') {
        $control = $walker.GetParent($control)
    }
    if (!$control -or $control.Current.ProcessId -ne $process.Id) {
        $case.actual = 'focused input has no SQL editor ancestor'
        return $false
    }
    $ancestor = $walker.GetParent($control)
    while ($ancestor -and $ancestor.Current.ProcessId -eq $process.Id -and
           $ancestor.Current.ControlType -ne [Windows.Automation.ControlType]::Window) {
        $ancestor = $walker.GetParent($ancestor)
    }
    if (!$ancestor -or ![Windows.Automation.Automation]::Compare($ancestor, $window)) {
        $case.actual = 'focused editor outside host window'
        return $false
    }
    $nameMatches = $control.Current.Name -ceq $editorName
    $enabled = $control.Current.IsEnabled
    $offscreen = $control.Current.IsOffscreen
    $case.actual = "editor nameMatch=$nameMatches enabled=$enabled offscreen=$offscreen"
    if (!$nameMatches -or !$enabled -or $offscreen) { return $false }
    if (!$VerifyValue) { return $true }

    foreach ($provider in @($control, $focus)) {
        $case.actual = 'checking TextPattern document and selection'
        $text = $provider.GetCurrentPattern([Windows.Automation.TextPattern]::Pattern)
        if ($text.DocumentRange.GetText(-1) -cne $expectedText -or $text.GetSelection().Length -ne 1) {
            return $false
        }
    }

    $case.actual = 'reading editor ValuePattern'
    $value = $control.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value
    if (![string]::Equals($value, $expectedText, [StringComparison]::Ordinal)) {
        $i = 0
        while ($i -lt $value.Length -and $i -lt $expectedText.Length -and $value[$i] -ceq $expectedText[$i]) { $i++ }
        $case.actual = "value mismatch at UTF-16 index $i, expected $(Get-TextShape $expectedText), observed $(Get-TextShape $value)"
        return $false
    }
    return $true
}

function Assert-EditorText($step, $text) {
    Wait-EditorState $step 'focused SQL editor with exact synthetic text' {
        Test-EditorFocus -ExpectedText $text -VerifyValue
    }
}

function Send-EditorKeys($keys) {
    if (!(Test-EditorFocus)) { throw 'Lost editor focus' }
    if ([EditorChecks.EditorWindow]::GetForegroundWindow().ToInt64() -ne $hostHandle) { throw 'Host deactivated' }
    [Windows.Forms.SendKeys]::SendWait($keys)
}

try {
    if ($IsolatedDesktop -and [Environment]::UserInteractive -and
        [Threading.Thread]::CurrentThread.ApartmentState -eq 'STA' -and
        (Test-Path -LiteralPath $Exe -PathType Leaf) -and
        [IO.Path]::GetFileName($Exe) -eq 'EditorHost.exe' -and
        !(Get-Process -Name EditorHost,Sqarvo,sqarvo-backend -ErrorAction SilentlyContinue)) {
        Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes,System.Windows.Forms
        Add-Type -Name EditorWindow -Namespace EditorChecks -MemberDefinition @'
            [System.Runtime.InteropServices.DllImport("user32.dll")]
            public static extern System.IntPtr GetForegroundWindow();
'@
        $editorName = "SQL $([char]0x7f16)$([char]0x8f91)$([char]0x5668)"
        $launch = [Diagnostics.ProcessStartInfo]::new((Resolve-Path -LiteralPath $Exe).Path, '--isolated-ui')
        $launch.UseShellExecute = $false
        # EditorHost also supports console checks. Do not create a competing console for UIA.
        $launch.CreateNoWindow = $true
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
            $case.actual = 'test window not found by process, ID and Window role'
            $script:window = [Windows.Automation.AutomationElement]::RootElement.FindFirst(
                [Windows.Automation.TreeScope]::Children, $pidCondition)
            $window -and $window.Current.AutomationId -eq 'editor.host' -and
                $window.Current.ControlType -eq [Windows.Automation.ControlType]::Window
        }
        $hostHandle = $window.Current.NativeWindowHandle
        if (!$hostHandle) { throw 'No host HWND' }
        # Request activation of this test window once. Never reactivate between keystrokes.
        if ([EditorChecks.EditorWindow]::GetForegroundWindow().ToInt64() -ne $hostHandle) {
            $window.SetFocus()
        }
        $first = "a'$([char]0x4e2d)'$([char]13)$([char]10)b$([char]10)c$([char]13)d"
        Assert-EditorText 'initial focus' $first
        Send-EditorKeys '^{ENTER}'
        Wait-EditorState 'execution route' 'one permitted gesture without executing SQL' {
            $case.actual = 'gesture counter did not advance to one'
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
        Wait-EditorState 'minimize' 'minimized' {
            $case.actual = [string]$pattern.Current.WindowVisualState
            $case.actual -eq 'Minimized'
        }
        $pattern.SetWindowVisualState([Windows.Automation.WindowVisualState]::Normal)
        Assert-EditorText 'restore' 'second'
        Send-EditorKeys '{F6}'
        Assert-EditorText 'return before delete' "x$first"
        Send-EditorKeys '^{HOME}'
        Send-EditorKeys '{END}'
        Send-EditorKeys '{DEL}'
        Assert-EditorText 'delete CRLF' ("x" + $first.Remove(4, 2))
        Send-EditorKeys '^z'
        Assert-EditorText 'undo CRLF deletion' "x$first"
        $case.step = 'close'
        $case.expected = 'exit 0'
        $pattern.Close()
        if (!$process.WaitForExit(5000) -or $process.ExitCode -ne 0) { throw 'Exit failed' }
        $case.actual = $case.expected
        $case.outcome = 'PASS'
    }
} catch {
    # Never log UIA values, titles, foreign process details, exception messages or paths.
    $errorType = $_.Exception.GetBaseException().GetType().Name
    $case.actual = "$($case.actual), exception=$errorType line=$($_.InvocationInfo.ScriptLineNumber)"
    if ($window -and $process -and !$process.HasExited) {
        try {
            $state = $window.Current.ItemStatus
            if ($state -cmatch '\Aactive=(True|False) tab=[01] visible=(True|False) within=(True|False) composing=(True|False)\z') {
                $case.actual += ", $state"
            }
        } catch { $case.actual += ', host status unavailable' }
    }
}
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
    "Test: $($case.test) | Step: $($case.step) | Expected: $($case.expected) | Actual: $($case.actual) | Error: editor interaction | Diagnostic: $([IO.Path]::GetFileName($root))/report.json"
    exit 1
}
exit 0

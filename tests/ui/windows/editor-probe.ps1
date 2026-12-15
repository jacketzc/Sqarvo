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

    $result.step = 'Locate tabs.query.editor'
    $result.expected = 'Visible enabled UIA Edit named SQL editor within Sqarvo'
    $name = 'SQL ' + [string][char]0x7f16 + [char]0x8f91 + [char]0x5668
    $condition = [Windows.Automation.AndCondition]::new(
        [Windows.Automation.PropertyCondition]::new(
            [Windows.Automation.AutomationElement]::NameProperty, $name),
        [Windows.Automation.PropertyCondition]::new(
            [Windows.Automation.AutomationElement]::ControlTypeProperty,
            [Windows.Automation.ControlType]::Edit))
    $ready = [Diagnostics.Stopwatch]::StartNew()
    do {
        $editor = $window.FindFirst([Windows.Automation.TreeScope]::Descendants, $condition)
        if ($editor -and -not $editor.Current.IsOffscreen -and $editor.Current.IsEnabled) { break }
        Start-Sleep -Milliseconds 50
    } while ($ready.ElapsedMilliseconds -lt 3000)
    if (-not $editor -or $editor.Current.IsOffscreen -or -not $editor.Current.IsEnabled) {
        throw 'The editor is unavailable.'
    }
    $handle = [IntPtr]$editor.Current.NativeWindowHandle
    if ($handle -eq [IntPtr]::Zero) { throw 'Editor has no native window.' }

    Add-Type -AssemblyName System.Windows.Forms
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class EditorProbe {
    [DllImport("user32.dll")]
    public static extern bool IsWindow(IntPtr window);

    [DllImport("user32.dll")]
    public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr SendMessageTimeout(IntPtr window, uint message,
        IntPtr capacity, StringBuilder text, uint flags, uint timeout, out IntPtr count);

    public static string ReadText(IntPtr window) {
        var text = new StringBuilder(256);
        IntPtr count;
        if (SendMessageTimeout(window, 0x000D, (IntPtr)text.Capacity,
            text, 2, 1000, out count) == IntPtr.Zero)
            throw new System.ComponentModel.Win32Exception();
        return text.ToString();
    }
}
"@
    $result.step = 'Focus and type into tabs.query.editor'
    $result.expected = 'Editor owns keyboard focus and contains SELECT 1'
    $editor.SetFocus()
    $focus = [Windows.Automation.AutomationElement]::FocusedElement
    if (-not $focus -or $focus.Current.NativeWindowHandle -ne $handle.ToInt64()) {
        throw 'Keyboard focus did not reach the editor HWND.'
    }
    function Send-EditorKeys([string]$Keys) {
        $focused = [Windows.Automation.AutomationElement]::FocusedElement
        if ([EditorProbe]::GetForegroundWindow().ToInt64() -ne $window.Current.NativeWindowHandle -or
            -not $focused -or $focused.Current.NativeWindowHandle -ne $handle.ToInt64()) {
            throw 'The launched editor must own foreground keyboard focus.'
        }
        [Windows.Forms.SendKeys]::SendWait($Keys)
    }
    Send-EditorKeys 'SELECT 1'
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        $result.actual = [EditorProbe]::ReadText($handle)
        if ($result.actual -ceq 'SELECT 1') { break }
        Start-Sleep -Milliseconds 50
    } while ($timer.ElapsedMilliseconds -lt 3000)
    if ($result.actual -cne 'SELECT 1') { throw 'Keyboard text mismatch.' }

    $result.step = 'Undo deletion in tabs.query.editor'
    $result.expected = 'Ctrl+A and Delete clear the buffer, Ctrl+Z restores SELECT 1'
    foreach ($edit in @(@{ keys = '^a{DELETE}'; text = '' }, @{ keys = '^z'; text = 'SELECT 1' })) {
        Send-EditorKeys $edit.keys
        $timer.Restart()
        do {
            $result.actual = [EditorProbe]::ReadText($handle)
            if ($result.actual -ceq $edit.text) { break }
            Start-Sleep -Milliseconds 50
        } while ($timer.ElapsedMilliseconds -lt 3000)
        if ($result.actual -cne $edit.text) { throw 'Unexpected buffer after keyboard command.' }
    }
    $result.step = 'Close shell.window'
    $result.expected = 'UIA WindowPattern.Close destroys the editor HWND'
    $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).Close()
    $timer.Restart()
    while ([EditorProbe]::IsWindow($handle) -and $timer.ElapsedMilliseconds -lt 3000) {
        Start-Sleep -Milliseconds 50
    }
    if ([EditorProbe]::IsWindow($handle)) { throw 'Editor HWND survived window closure.' }
    $result.actual = 'Native Edit focused, typing and undo verified, editor HWND destroyed'
    $code = 0
} catch {
    $result.error = $_.Exception.Message
} finally {
    $result | ConvertTo-Json | Set-Content -LiteralPath $ResultPath -Encoding UTF8
}
exit $code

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

    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class EditorProbe {
    [DllImport("user32.dll")]
    public static extern bool IsWindow(IntPtr window);
    [DllImport("user32.dll")]
    public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr window, out int processId);
    [DllImport("user32.dll")]
    private static extern IntPtr GetAncestor(IntPtr window, uint flags);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetClassName(IntPtr window, StringBuilder name, int capacity);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr SendMessageTimeout(IntPtr window, uint message,
        IntPtr first, IntPtr second, uint flags, uint timeout, out IntPtr result);
    [DllImport("user32.dll", EntryPoint = "SendMessageTimeoutW", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr ReadMessage(IntPtr window, uint message,
        IntPtr capacity, StringBuilder text, uint flags, uint timeout, out IntPtr result);

    public static void CheckOwner(IntPtr child, IntPtr root, int expectedPid) {
        int childPid, rootPid;
        var className = new StringBuilder(64);
        if (child == IntPtr.Zero || root == IntPtr.Zero || child == root ||
            GetWindowThreadProcessId(child, out childPid) == 0 || childPid != expectedPid ||
            GetWindowThreadProcessId(root, out rootPid) == 0 || rootPid != expectedPid ||
            GetAncestor(child, 2) != root ||
            GetClassName(child, className, className.Capacity) == 0 ||
            className.ToString() != "Scintilla")
            throw new InvalidOperationException("The UIA element is not the launched app's Scintilla child.");
    }

    public static string ReadText(IntPtr child, IntPtr root, int pid) {
        CheckOwner(child, root, pid);
        var text = new StringBuilder(64);
        IntPtr count;
        if (ReadMessage(child, 0x000D, (IntPtr)text.Capacity, text, 0x22, 250, out count) == IntPtr.Zero)
            throw new System.ComponentModel.Win32Exception();
        return text.ToString();
    }

    public static void Edit(IntPtr child, IntPtr root, int pid, bool undo) {
        CheckOwner(child, root, pid);
        IntPtr result;
        // WM_CHAR inserts one synthetic digit. WM_UNDO reverses that edit.
        if (SendMessageTimeout(child, undo ? 0x0304u : 0x0102u,
            undo ? IntPtr.Zero : (IntPtr)'1', undo ? IntPtr.Zero : (IntPtr)1,
            0x22, 250, out result) == IntPtr.Zero)
            throw new System.ComponentModel.Win32Exception();
    }
}
"@
    $root = [IntPtr]$window.Current.NativeWindowHandle
    if ($editor.Current.ProcessId -ne $AppProcessId -or $window.Current.ProcessId -ne $AppProcessId) {
        throw 'UIA reported an unexpected process owner.'
    }
    [EditorProbe]::CheckOwner($handle, $root, $AppProcessId)
    $pattern = $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern)
    $timer = [Diagnostics.Stopwatch]::new()
    function Wait-EditorFocus {
        $timer.Restart()
        do {
            if ([EditorProbe]::GetForegroundWindow() -eq $root) {
                $focused = [Windows.Automation.AutomationElement]::FocusedElement
                if ($focused -and $focused.Current.ProcessId -eq $AppProcessId -and
                    $focused.Current.NativeWindowHandle -eq $handle.ToInt64()) { return }
            }
            Start-Sleep -Milliseconds 50
        } while ($timer.ElapsedMilliseconds -lt 3000)
        if ([EditorProbe]::GetForegroundWindow() -ne $root) { $script:code = 3 }
        if ([EditorProbe]::GetForegroundWindow() -eq $root) {
            $focused = [Windows.Automation.AutomationElement]::FocusedElement
            if ($focused -and $focused.Current.ProcessId -eq $AppProcessId) {
                throw "The launched editor did not acquire focus. App focus type: $($focused.Current.ControlType.ProgrammaticName)."
            }
        }
        throw 'The launched editor did not acquire foreground keyboard focus.'
    }

    $result.step = 'Observe initial editor focus'
    $result.expected = 'Launched editor owns foreground keyboard focus'
    Wait-EditorFocus
    $result.step = 'Minimize and restore tabs.query.editor'
    $result.expected = 'WindowPattern minimizes and restores the window and focus returns to the same editor'
    if (-not $pattern.Current.CanMinimize) {
        $code = 3
        throw 'The window provider cannot minimize this window.'
    }
    $pattern.SetWindowVisualState([Windows.Automation.WindowVisualState]::Minimized)
    $timer.Restart()
    while ($pattern.Current.WindowVisualState -ne [Windows.Automation.WindowVisualState]::Minimized -and
        $timer.ElapsedMilliseconds -lt 3000) { Start-Sleep -Milliseconds 50 }
    if ($pattern.Current.WindowVisualState -ne [Windows.Automation.WindowVisualState]::Minimized) {
        throw 'The window did not minimize.'
    }
    $pattern.SetWindowVisualState([Windows.Automation.WindowVisualState]::Normal)
    Wait-EditorFocus
    if ($pattern.Current.WindowVisualState -ne [Windows.Automation.WindowVisualState]::Normal) {
        throw 'The window did not return to its normal visual state.'
    }

    $result.step = 'Send bounded native editor input and undo'
    $result.expected = 'WM_CHAR inserts 1 and WM_UNDO restores the empty buffer'
    foreach ($edit in @(@{ undo = $false; before = ''; after = '1' }, @{ undo = $true; before = '1'; after = '' })) {
        if ([EditorProbe]::ReadText($handle, $root, $AppProcessId) -cne $edit.before) {
            throw 'Unexpected buffer before native editor message.'
        }
        [EditorProbe]::Edit($handle, $root, $AppProcessId, $edit.undo)
        $result.actual = [EditorProbe]::ReadText($handle, $root, $AppProcessId)
        if ($result.actual -cne $edit.after) { throw 'Unexpected buffer after native editor message.' }
    }
    $result.step = 'Close shell.window'
    $result.expected = 'UIA WindowPattern.Close destroys the editor HWND'
    $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).Close()
    $timer.Restart()
    while ([EditorProbe]::IsWindow($handle) -and $timer.ElapsedMilliseconds -lt 3000) {
        Start-Sleep -Milliseconds 50
    }
    if ([EditorProbe]::IsWindow($handle)) { throw 'Editor HWND survived window closure.' }
    $result.actual = 'Focus restored, targeted input and undo verified, editor HWND destroyed'
    $code = 0
} catch {
    $result.error = $_.Exception.Message
} finally {
    $result | ConvertTo-Json | Set-Content -LiteralPath $ResultPath -Encoding UTF8
}
exit $code

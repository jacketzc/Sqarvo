param(
    [Parameter(Mandatory)][int]$AppProcessId,
    [Parameter(Mandatory)][string]$ResultPath,
    [switch]$InputOnly
)

$ErrorActionPreference = 'Stop'
$result = [ordered]@{
    test = if ($InputOnly) { 'editor.targeted-input-close' } else { 'editor.input-restore-close' }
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
    function Find-Editor {
        $ready = [Diagnostics.Stopwatch]::StartNew()
        do {
            $element = $window.FindFirst([Windows.Automation.TreeScope]::Descendants, $condition)
            if ($element -and -not $element.Current.IsOffscreen -and $element.Current.IsEnabled) {
                if (-not $element.Current.IsKeyboardFocusable -or -not $element.Current.IsControlElement -or
                    -not $element.Current.IsContentElement) {
                    throw 'The named Edit must be keyboard focusable and exposed as control and content.'
                }
                return $element
            }
            Start-Sleep -Milliseconds 50
        } while ($ready.ElapsedMilliseconds -lt 3000)
        throw 'The editor is unavailable.'
    }
    $editor = Find-Editor
    $handle = [IntPtr]$editor.Current.NativeWindowHandle
    if ($handle -eq [IntPtr]::Zero) { throw 'Editor has no native window.' }

    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;

public sealed class EditorProbe {
    private readonly IntPtr child, root;
    private readonly int pid;

    public EditorProbe(IntPtr child, IntPtr root, int pid) {
        this.child = child;
        this.root = root;
        this.pid = pid;
        CheckOwner();
    }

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

    private void CheckOwner() {
        int childPid, rootPid;
        var className = new StringBuilder(64);
        if (child == IntPtr.Zero || root == IntPtr.Zero || child == root ||
            GetWindowThreadProcessId(child, out childPid) == 0 || childPid != pid ||
            GetWindowThreadProcessId(root, out rootPid) == 0 || rootPid != pid ||
            GetAncestor(child, 2) != root ||
            GetClassName(child, className, className.Capacity) == 0 ||
            className.ToString() != "Scintilla")
            throw new InvalidOperationException("The UIA element is not the launched app's Scintilla child.");
    }

    private string ReadText() {
        var text = new StringBuilder(64);
        IntPtr count;
        CheckOwner();
        if (ReadMessage(child, 0x000D, (IntPtr)text.Capacity, text, 0x22, 250, out count) == IntPtr.Zero)
            throw new System.ComponentModel.Win32Exception();
        return text.ToString();
    }

    // Only scalar parameters cross the process boundary for Scintilla messages.
    private const uint WM_CHAR = 0x0102, WM_UNDO = 0x0304;
    private const uint SCI_GETLENGTH = 2006, SCI_GETCURRENTPOS = 2008, SCI_GETANCHOR = 2009;
    private const uint SCI_REDO = 2011, SCI_SETSEL = 2160;
    private const uint SCI_POSITIONBEFORE = 2417, SCI_POSITIONAFTER = 2418;

    private long Send(uint message, int first = 0, int second = 0) {
        IntPtr result;
        CheckOwner();
        if (SendMessageTimeout(child, message, (IntPtr)first, (IntPtr)second,
            0x22, 250, out result) == IntPtr.Zero)
            throw new System.ComponentModel.Win32Exception();
        return result.ToInt64();
    }

    public void Input(string text) {
        // WM_CHAR takes one UTF-16 code unit, including each half of a surrogate pair.
        foreach (char unit in text) Send(WM_CHAR, unit, 1);
    }

    public void Undo() { Send(WM_UNDO); }
    public void Redo() { Send(SCI_REDO); }
    public void SelectRange(int start, int end) { Send(SCI_SETSEL, start, end); }

    public void AssertBuffer(string expected) {
        string actual = ReadText();
        long bytes = Send(SCI_GETLENGTH);
        if (!String.Equals(actual, expected, StringComparison.Ordinal) ||
            bytes != Encoding.UTF8.GetByteCount(expected))
            throw new InvalidOperationException(String.Format(
                "Unexpected buffer ({0} UTF-16 units, {1} UTF-8 bytes).", actual.Length, bytes));
    }

    public void AssertSelection(int start, int end) {
        long anchor = Send(SCI_GETANCHOR);
        long caret = Send(SCI_GETCURRENTPOS);
        if (anchor != start || caret != end)
            throw new InvalidOperationException(String.Format(
                "Expected anchor/caret {0}/{1} bytes, got {2}/{3}.", start, end, anchor, caret));
    }

    public void AssertCharacter(int start, int end) {
        if (Send(SCI_POSITIONAFTER, start) != end || Send(SCI_POSITIONBEFORE, end) != start)
            throw new InvalidOperationException(String.Format(
                "Expected one character between UTF-8 offsets {0} and {1}.", start, end));
    }
}
"@
    $root = [IntPtr]$window.Current.NativeWindowHandle
    if ($editor.Current.ProcessId -ne $AppProcessId -or $window.Current.ProcessId -ne $AppProcessId) {
        throw 'UIA reported an unexpected process owner.'
    }
    $probe = [EditorProbe]::new($handle, $root, $AppProcessId)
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

    $blockedFocus = $null
    if (-not $InputOnly) {
        $result.step = 'Observe initial editor focus'
        $result.expected = 'Launched editor owns foreground keyboard focus'
        try {
            Wait-EditorFocus
        } catch {
            if ($code -ne 3) { throw }
            # Preserve the initial observation. A later input or close failure must
            # still fail the run even when the foreground was unavailable.
            $blockedFocus = $result + @{}
            $blockedFocus.error = $_.Exception.Message
            $code = 1
        }
    }

    $result.step = 'Send bounded native editor input and undo'
    $result.expected = 'WM_CHAR inserts 1 and WM_UNDO restores the empty buffer'
    $probe.AssertBuffer('')
    $probe.Input('1')
    $probe.AssertBuffer('1')
    $probe.Undo()
    $probe.AssertBuffer('')

    $result.step = 'Insert mixed synthetic WM_CHAR input'
    $result.expected = 'Exact ASCII, Chinese and non-BMP text with the caret at the UTF-8 byte length'
    # Keep the script ASCII for Windows PowerShell 5.1. Scintilla positions count bytes.
    $prefix = 'A' + [char]0x4E2D
    $symbol = [char]::ConvertFromUtf32(0x1F642)
    $suffix = [string][char]0x6587 + 'Z'
    $mixed = $prefix + $symbol + $suffix
    $start = [Text.Encoding]::UTF8.GetByteCount($prefix)
    $end = $start + [Text.Encoding]::UTF8.GetByteCount($symbol)
    $length = [Text.Encoding]::UTF8.GetByteCount($mixed)
    $probe.Input($mixed)
    $probe.AssertBuffer($mixed)
    $probe.AssertSelection($length, $length)

    $result.step = 'Select the non-BMP character between Chinese characters'
    $result.expected = 'Forward and backward character positions agree with each UTF-8 boundary'
    $probe.AssertCharacter(1, $start)
    $probe.AssertCharacter($start, $end)
    $probe.AssertCharacter($end, $length - 1)
    $probe.SelectRange($start, $end)
    $probe.AssertSelection($start, $end)

    $verifyRestore = -not $InputOnly -and -not $blockedFocus
    if ($verifyRestore) {
        $result.step = 'Minimize and restore tabs.query.editor'
        $result.expected = 'WindowPattern minimizes and restores the window and focus returns to the same editor'
        $pattern = $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern)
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

        $result.step = 'Recheck tabs.query.editor after restore'
        $result.expected = 'Same named, focusable UIA Edit and child HWND with text and selection intact'
        $restored = Find-Editor
        if ($restored.Current.ProcessId -ne $AppProcessId -or
            [IntPtr]$restored.Current.NativeWindowHandle -ne $handle) {
            throw 'The restored Edit does not match the original editor.'
        }
        $probe.AssertBuffer($mixed)
        $probe.AssertSelection($start, $end)
    }

    $result.step = 'Replace the selected character'
    $result.expected = 'Only the non-BMP character changes to B and the selection collapses after B'
    $replacement = $prefix + 'B' + $suffix
    $probe.Input('B')
    $probe.AssertBuffer($replacement)
    $probe.AssertSelection($start + 1, $start + 1)

    # Check a single selection replacement, independent of how typing is grouped.
    $result.step = 'Undo selection replacement'
    $result.expected = 'WM_UNDO restores the original mixed text'
    $probe.Undo()
    $probe.AssertBuffer($mixed)
    $result.step = 'Redo selection replacement'
    $result.expected = 'SCI_REDO restores the replacement'
    $probe.Redo()
    $probe.AssertBuffer($replacement)
    if ($verifyRestore) {
        $result.step = 'Observe editor focus after redo'
        $result.expected = 'The same editor still has foreground keyboard focus'
        Wait-EditorFocus
    }

    $result.step = 'Close shell.window'
    $result.expected = 'UIA WindowPattern.Close destroys the editor HWND'
    $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).Close()
    $timer.Restart()
    while ([EditorProbe]::IsWindow($handle) -and $timer.ElapsedMilliseconds -lt 3000) {
        Start-Sleep -Milliseconds 50
    }
    if ([EditorProbe]::IsWindow($handle)) { throw 'Editor HWND survived window closure.' }
    $verified = 'Editor ownership, targeted synthetic Unicode input, UTF-8 boundaries, selection, undo and redo verified, editor HWND destroyed'
    if ($blockedFocus) {
        $result = $blockedFocus
        $result['editorHwndDestroyed'] = $true
        $result.actual = "$verified. Initial foreground unavailable, restore and post-redo focus checks blocked."
        $code = 3
    } else {
        $result.actual = $verified
        if (-not $InputOnly) { $result.actual += '. UIA identity, focus and selection restored' }
        $code = 0
    }
} catch {
    $result.error = $_.Exception.Message
    if ($blockedFocus) {
        $result.actual = "$($result.error) Initial focus check was blocked: $($blockedFocus.error)"
    }
} finally {
    $result | ConvertTo-Json | Set-Content -LiteralPath $ResultPath -Encoding UTF8
}
exit $code

using System.IO;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Automation.Peers;
using System.Windows.Automation.Provider;
using System.Windows.Input;
using ICSharpCode.AvalonEdit;
using Sqarvo.Core.Documents;
using Sqarvo.Core.Editor;
using Sqarvo.Desktop.Controls.Editor;

internal static partial class Checks
{
    private static void Require(bool passed, string step)
    {
        if (!passed) throw new InvalidOperationException(step);
        Console.WriteLine($"PASS {step}");
    }

    // tabs.query.editor — R9 mixed EOL / UTF-16 fixtures, using production adapter code.
    internal static async Task RunAsync()
    {
        using var page = new SqlEditor(SqlEditorMode.Query, Program.EditorName);
        using var peer = new SqlEditor(SqlEditorMode.View, Program.EditorName);
        using var readOnly = new SqlEditor(SqlEditorMode.ReadOnly, Program.EditorName);
        const string selection = "🙂中\r\n行\n尾\r🙂e\u0301";
        const string original = "SELECT '" + selection + "';\r\n";
        const string second = "SELECT 2;\n";
        const string replacement = "a\nb\r\nc";
        Require(await page.LoadAsync(original) == EditorResult.Applied &&
            await peer.LoadAsync(second) == EditorResult.Applied, "load");
        var initial = page.Capture();
        var other = peer.Capture();
        Require(initial.Raw == original && other.Raw == second &&
            initial.Position.Id != other.Position.Id && !page.IsCurrent(other.Position) &&
            !page.Undo() && !peer.Undo(), "independent buffers");
        var control = (TextEditor)page.View;
        control.ApplyTemplate();
        var peerControl = UIElementAutomationPeer.CreatePeerForElement(control);
        var peerArea = UIElementAutomationPeer.CreatePeerForElement(control.TextArea);
        Require(peerControl.GetAutomationId() == "tabs.query.editor" && peerControl.GetName() == Program.EditorName &&
            peerControl.GetPattern(PatternInterface.Value) is IValueProvider value && value.Value == original &&
            peerArea.GetAutomationControlType() == AutomationControlType.Document &&
            peerArea.GetPattern(PatternInterface.Value) is IValueProvider input && input.Value == original &&
            peerArea.GetAutomationId() == "tabs.query.editor.input" && peerArea.GetName() == Program.EditorName,
            "detached automation peers and exact Value");
        page.Select(8, selection.Length);
        var selected = page.Position;
        Require(selected.Start == 8 && selected.Length == selection.Length &&
            selected.Caret == 8 + selection.Length && selected.Version == initial.Position.Version &&
            !page.IsCurrent(initial.Position), "UTF-16 selection and stale caret");
        foreach (int offset in new[] { 9, 12 })
        {
            try { page.Select(offset, 0); throw new InvalidOperationException("split pair"); }
            catch (ArgumentOutOfRangeException) { }
        }
        Require(await page.PasteAsync("\ud800") == EditorResult.InvalidText &&
            await page.PasteAsync("a\0b") == EditorResult.InvalidText &&
            page.IsCurrent(selected) && !page.Undo(), "reject partial scalars and NUL");
        Require(await page.PasteAsync(replacement) == EditorResult.Applied, "paste");
        var edited = page.Capture();
        Require(edited.Raw == "SELECT 'a\nb\r\nc';\r\n" && edited.Position.Length == 0 &&
            initial.Raw == original && edited.Position.Version > selected.Version && peer.IsCurrent(other.Position),
            "exact mixed newlines and immutable snapshot");
        Require(await peer.PasteAsync("-- ") == EditorResult.Applied &&
            page.Undo() && page.Capture().Raw == original && !page.IsCurrent(selected) && !page.Undo() &&
            peer.Capture().Raw == "-- " + second, "single undo per edit");
        Require(peer.Undo() && peer.Capture().Raw == second && page.Redo() &&
            page.Capture().Raw == edited.Raw && !page.IsCurrent(edited.Position), "independent redo");
        var beforeReload = page.Position;
        Require(await page.LoadAsync(edited.Raw) == EditorResult.Applied && !page.IsCurrent(beforeReload) &&
            !page.Undo() && !page.Redo() && peer.Redo(), "identical reload retires history");

        Require(await readOnly.LoadAsync(original) == EditorResult.Applied &&
            await readOnly.PasteAsync("x") == EditorResult.ReadOnly && !readOnly.Undo() &&
            !readOnly.Redo() && readOnly.Capture().Raw == original, "read only");
        Require(!page.CanComplete && !page.CanExecuteQuery, "no command without focus");
        await CheckResourceSwitch();
        await CheckComposition(page);
        await CheckPreflight(page);
        await CheckPasteBudget(page);
        await CheckStale(page);
        await CheckNativeEdits();
    }

    // tabs.query.editor / inspector.object.ddl — change resources on detached controls.
    private static async Task CheckResourceSwitch()
    {
        using var page = new SqlEditor(SqlEditorMode.Query, Program.EditorName);
        using var readOnly = new SqlEditor(SqlEditorMode.ReadOnly, Program.EditorName);
        const string original = "SELECT '🙂中';\r\n";
        Require(await page.LoadAsync(original) == EditorResult.Applied &&
            await readOnly.LoadAsync("CREATE TABLE t (i INT);") == EditorResult.Applied &&
            await page.PasteAsync("-- ") == EditorResult.Applied, "edit before resource switch");
        readOnly.ConfigureDefinition("inspector.synthesized_ddl_text", segmented: false);
        page.Select(3, 6);
        readOnly.Select(0, 6);
        var draft = page.Capture();
        var ddl = readOnly.Capture();
        page.View.ApplyTemplate();
        readOnly.View.ApplyTemplate();
        foreach (bool contrast in new[] { false, true, false })
        {
            foreach (var view in new[] { page.View, readOnly.View })
            {
                view.Resources = new ResourceDictionary
                {
                    ["display.highContrast"] = contrast,
                    ["display.monoFamily"] = SystemFonts.MessageFontFamily,
                    ["font_data_cell"] = SystemFonts.MessageFontSize,
                    ["display.foreground"] = SystemColors.WindowTextBrush,
                    ["display.secondary"] = SystemColors.GrayTextBrush,
                    ["display.background"] = SystemColors.WindowBrush,
                    ["display.neutral"] = contrast ? SystemColors.WindowBrush : SystemColors.ControlBrush,
                    ["brand.hover"] = contrast ? SystemColors.HighlightBrush : SystemColors.ControlBrush,
                    ["brand.onHover"] = contrast ? SystemColors.HighlightTextBrush : SystemColors.ControlTextBrush
                };
            }
            Require(page.Capture() == draft && readOnly.Capture() == ddl &&
                !page.CanExecuteQuery && !readOnly.CanExecuteQuery, "resource switch preserves both selections and text");
        }
        Require(page.Undo() && page.Capture().Raw == original && page.Redo() &&
            page.Capture().Raw == draft.Raw && !readOnly.Undo() &&
            await readOnly.PasteAsync("x") == EditorResult.ReadOnly && readOnly.Capture() == ddl,
            "resource switch preserves history and read-only guard");
    }

    private static async Task CheckComposition(SqlEditor page)
    {
        var area = ((TextEditor)page.View).TextArea;
        var input = new TextComposition(InputManager.Current, area, "", TextCompositionAutoComplete.Off);
        void Raise(System.Windows.RoutedEvent phase) => area.RaiseEvent(
            new TextCompositionEventArgs(Keyboard.PrimaryDevice, input) { RoutedEvent = phase });
        var before = page.Position;
        Raise(TextCompositionManager.PreviewTextInputStartEvent);
        Raise(TextCompositionManager.PreviewTextInputUpdateEvent);
        Require(page.IsComposing && !page.CanComplete && !page.CanExecuteQuery &&
            page.BlocksExecution(Key.Enter, ModifierKeys.Control) && page.BlocksExecution(Key.F5, ModifierKeys.None) &&
            !page.BlocksExecution(Key.Enter, ModifierKeys.None) && !page.BlocksExecution(Key.Escape, ModifierKeys.None) &&
            await page.PasteAsync("x") == EditorResult.Composing && !page.Undo(), "synthetic routed IME guard");
        Raise(TextCompositionManager.PreviewTextInputEvent);
        Require(!page.IsComposing && page.IsCurrent(before), "composition end without duplicate insert");
        bool handled = false;
        page.ObserveMessage(0, 0x010D, 0, 0, ref handled);
        Raise(TextCompositionManager.PreviewTextInputStartEvent);
        Raise(TextCompositionManager.PreviewTextInputEvent);
        Require(!handled && page.IsComposing && page.BlocksExecution(Key.F5, ModifierKeys.None),
            "native composition outlives routed commit");
        page.ObserveMessage(0, 0x010E, 0, 0, ref handled);
        Require(!handled && !page.IsComposing && page.IsCurrent(before), "native composition end");
        page.ObserveMessage(0, 0x010D, 0, 0, ref handled);
        area.RaiseEvent(new KeyboardFocusChangedEventArgs(Keyboard.PrimaryDevice, 0, area, null)
            { RoutedEvent = Keyboard.LostKeyboardFocusEvent });
        Require(!page.IsComposing && !page.CanExecuteQuery && !page.CanComplete, "composition reset on blur");
    }

    private static async Task CheckPreflight(SqlEditor page)
    {
        await page.LoadAsync("a\nb");
        page.Select(1, 0);
        Require(await page.PasteAsync("\r") == EditorResult.Applied && page.Capture().Raw == "a\r\nb" &&
            page.Position.Caret == 3 && page.Undo() && page.Capture().Raw == "a\nb",
            "paste across CRLF boundary");
        var initial = page.Position;
        string longLine = new('x', 102400);
        Require(await page.LoadAsync(longLine) == EditorResult.PreviewRequired &&
            await page.LoadAsync("\ud800") == EditorResult.InvalidText && page.IsCurrent(initial),
            "preflight rejection preserves old page");
        using var input = new StringReader(longLine);
        string segment = SqlDocument.Segments(input, default).First();
        using var preview = new SqlEditor(SqlEditorMode.ReadOnly, Program.EditorName);
        Require(segment.Length < longLine.Length && await preview.LoadAsync(segment) == EditorResult.Applied &&
            preview.Capture().Raw == segment && !preview.CanExecuteQuery, "bounded read-only preview");
        Require(await page.LoadAsync(longLine, acceptLongLines: true) == EditorResult.Applied &&
            page.DocumentMode == DocumentMode.Lightweight && page.Capture().Raw == longLine, "explicit full edit");
        string half = new('x', 51200);
        string split = half + "\r\n" + half;
        await page.LoadAsync(split);
        page.Select(half.Length, 2);
        var target = page.Position;
        Require(await page.PasteAsync("x") == EditorResult.PreviewRequired && page.IsCurrent(target) &&
            page.Capture().Raw == split && !page.Undo(), "joined line preflight");
        var joined = page.PendingPaste!;
        Require(string.Concat(joined.Segments(default)) == half + "x" + half &&
            page.AcceptPaste(joined) == EditorResult.Applied && page.Capture().Raw == half + "x" + half &&
            page.DocumentMode == DocumentMode.Lightweight && page.Undo() && page.Capture().Raw == split &&
            page.DocumentMode == DocumentMode.Standard, "explicit preview acceptance and undo");
        string large = string.Concat(Enumerable.Repeat(new string('中', 1024) + "\n", 341));
        Require(await page.LoadAsync(large) == EditorResult.Applied && page.DocumentMode == DocumentMode.Standard &&
            await page.PasteAsync(new string('中', 228)) == EditorResult.Applied &&
            page.DocumentMode == DocumentMode.Lightweight && page.Capture().Raw == new string('中', 228) + large &&
            page.Undo() && page.DocumentMode == DocumentMode.Standard && page.Redo() &&
            page.DocumentMode == DocumentMode.Lightweight, "UTF-8 paste threshold and native history");
        Require(await page.LoadAsync(large + new string('中', 228)) == EditorResult.Applied &&
            page.DocumentMode == DocumentMode.Lightweight, "UTF-8 lightweight load");
    }

    private static async Task CheckPasteBudget(SqlEditor page)
    {
        await page.LoadAsync("abc");
        string normal = new string('x', 32769) + "🙂\r\n中\n尾\r";
        Require(await page.PasteAsync(normal) == EditorResult.Applied &&
            page.Capture().Raw == normal + "abc" && page.Undo(), "above experimental cap, exact paste and undo");
        page.Select(0, 0);
        var target = page.Position;
        string longLine = new('x', 102400);
        Require(await page.PasteAsync(longLine) == EditorResult.PreviewRequired &&
            page.IsCurrent(target), "long clipboard line awaits explicit choice");
        var preview = page.PendingPaste!;
        page.CancelPaste();
        Require(page.AcceptPaste(preview) == EditorResult.Stale && page.IsCurrent(target) && !page.Undo(),
            "cancel preview never mutates document");
        await page.PasteAsync(longLine);
        preview = page.PendingPaste!;
        page.Select(1, 0);
        Require(page.AcceptPaste(preview) == EditorResult.Stale && page.Capture().Raw == "abc",
            "changed preview target rejected");

        // ACCEPTANCE: 5 MiB ASCII pressure sample. Measure API work only, including native undo.
        string block = new string('x', 1022) + "\r\n";
        string payload = string.Concat(Enumerable.Repeat(block, 5120));
        // Emulate a locked CF_UNICODETEXT block. Do not access the system clipboard.
        nint memory = Marshal.StringToHGlobalUni(payload + "x");
        try
        {
            Require(EditorClipboard.ReadPayload(memory, payload.Length + 2) == null,
                "clipboard terminator beyond budget rejects entire block");
            Marshal.WriteInt16(memory, payload.Length * sizeof(char), 0);
            Require(EditorClipboard.ReadPayload(memory, payload.Length + 1) == payload,
                "clipboard terminator at budget preserves entire block");
        }
        finally { Marshal.FreeHGlobal(memory); }
        var allocated = GC.GetTotalAllocatedBytes(true);
        var timer = System.Diagnostics.Stopwatch.StartNew();
        Require(await page.PasteAsync(payload) == EditorResult.Applied && page.DocumentMode == DocumentMode.Lightweight &&
            page.Capture().Raw == "a" + payload + "bc" && page.Undo() && page.Capture().Raw == "abc",
            "5 MiB mixed buffer exact insertion and undo");
        Console.WriteLine($"paste-api units={payload.Length} elapsedMs={timer.ElapsedMilliseconds} allocatedBytes={GC.GetTotalAllocatedBytes(true) - allocated}");
        target = page.Position;
        Require(await page.PasteAsync(payload + "x") == EditorResult.PasteTooLarge &&
            page.IsCurrent(target) && page.Redo() && page.Capture().Raw == "a" + payload + "bc",
            "over budget never truncates or clears redo");
        page.Select(0, 0);
        Require(await page.PasteAsync("🙂") == EditorResult.Applied && page.Capture().Raw == "🙂a" + payload + "bc",
            "paste into existing lightweight document");
    }

    private static async Task CheckStale(SqlEditor page)
    {
        await page.LoadAsync("abc");
        var paste = page.PasteAsync("test");
        Require(await page.LoadAsync("busy") == EditorResult.Busy, "only one preflight per page");
        page.Select(1, 0);
        Require(await paste == EditorResult.Stale && page.Capture().Raw == "abc", "late paste");
        var load = page.LoadAsync("replacement");
        ((TextEditor)page.View).Document.Insert(0, "x");
        Require(await load == EditorResult.Stale && page.Capture().Raw == "xabc", "edit during load");
        using var cancel = new CancellationTokenSource();
        var target = page.Position;
        var cancelled = page.LoadAsync("ignored", token: cancel.Token);
        cancel.Cancel();
        try { await cancelled; throw new InvalidOperationException("cancellation"); }
        catch (OperationCanceledException) { }
        Require(page.IsCurrent(target) && page.Undo() && page.Capture().Raw == "abc", "cancel preserves history");
        var pending = page.PasteAsync("ignored");
        var view = (TextEditor)page.View;
        page.Dispose();
        try { await pending; throw new InvalidOperationException("disposal"); }
        catch (OperationCanceledException) { }
        Require(!page.IsCurrent(target) && view.Document == null, "dispose detaches and cancels");
    }
}

using System.IO;
using System.Windows.Automation.Peers;
using System.Windows.Automation.Provider;
using System.Windows.Input;
using ICSharpCode.AvalonEdit;
using Sqarvo.Core.Documents;
using Sqarvo.Core.Editor;
using Sqarvo.Desktop.Controls.Editor;

internal static class Checks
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
        var peerControl = UIElementAutomationPeer.CreatePeerForElement(control);
        var peerArea = UIElementAutomationPeer.CreatePeerForElement(control.TextArea);
        Require(peerControl.GetAutomationId() == "tabs.query.editor" && peerControl.GetName() == Program.EditorName &&
            peerControl.GetPattern(PatternInterface.Value) is IValueProvider value && value.Value == original &&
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
            await page.PasteAsync(new string('x', 32769)) == EditorResult.PasteTooLarge &&
            page.IsCurrent(selected) && !page.Undo(), "reject partial scalars, NUL and oversized paste");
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
        await CheckComposition(page);
        await CheckPreflight(page);
        await CheckStale(page);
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
        string large = string.Concat(Enumerable.Repeat(new string('中', 1024) + "\n", 341));
        Require(await page.LoadAsync(large) == EditorResult.Applied && page.DocumentMode == DocumentMode.Standard &&
            await page.PasteAsync(new string('中', 228)) == EditorResult.LightweightRequired &&
            page.Capture().Raw == large, "UTF-8 paste threshold");
        Require(await page.LoadAsync(large + new string('中', 228)) == EditorResult.Applied &&
            page.DocumentMode == DocumentMode.Lightweight, "UTF-8 lightweight load");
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

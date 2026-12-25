using System.Runtime.InteropServices;
using System.Text;
using System.Windows.Automation.Peers;
using System.Windows.Automation.Provider;
using System.Windows.Documents;
using System.Windows.Input;
using ICSharpCode.AvalonEdit;
using Sqarvo.Core.Documents;
using Sqarvo.Core.Editor;
using Sqarvo.Desktop.Controls.Editor;

internal static partial class Checks
{
    // tabs.query.editor — actual AvalonEdit changes and routed commands, no HWND.
    private static async Task CheckNativeEdits()
    {
        using var page = new SqlEditor(SqlEditorMode.Query, Program.EditorName);
        var control = (TextEditor)page.View;
        var area = control.TextArea;
        control.ApplyTemplate();
        await CheckSeparators(page, control);
        await page.LoadAsync("SELECT 1;");
        area.PerformTextInput(" ");
        Require(page.Capture().Raw == " SELECT 1;" && page.Undo() && page.Capture().Raw == "SELECT 1;" &&
            page.Redo() && page.Capture().Raw == " SELECT 1;", "native input and history");
        await CheckAutomationWrites(page);
        await CheckRoutedHistory(page);
        await CheckNativeLimits(page, control);
        await CheckPreviewOrder(page, control);
        await CheckClipboardCommands();
    }

    // R9 CheckSeparators: after joining CRLF, exercise both code units and the single caret stop.
    private static async Task CheckSeparators(SqlEditor page, TextEditor control)
    {
        const string source = "a\rX\nb";
        bool Exact(string expected, int lines)
        {
            string raw = page.Capture().Raw;
            return raw == expected && control.LineCount == lines &&
                Encoding.UTF8.GetBytes(raw).AsSpan().SequenceEqual(Encoding.UTF8.GetBytes(expected));
        }
        foreach (var (offset, count, expected) in new[] { (1, 1, "a\nb"), (2, 1, "a\rb"), (1, 2, "ab") })
        {
            await page.LoadAsync(source);
            page.Select(2, 1);
            control.SelectedText = "";
            Require(Exact("a\r\nb", 2), "delete between CR and LF");
            if (count == 1) control.Document.Remove(offset, count);
            else
            {
                page.Select(offset, count);
                control.SelectedText = "";
            }
            Require(Exact(expected, 3 - count) && page.Undo() && Exact("a\r\nb", 2) &&
                page.Undo() && Exact(source, 3) && !page.Undo() && page.Redo() && Exact("a\r\nb", 2) &&
                page.Redo() && Exact(expected, 3 - count) && !page.Redo(),
                $"separator {offset}/{count} text, lines and UTF-8 through undo/redo");
        }
    }

    private static async Task CheckAutomationWrites(SqlEditor page)
    {
        using var readOnly = new SqlEditor(SqlEditorMode.ReadOnly, Program.EditorName);
        await readOnly.LoadAsync("中\r\nX\nY\r");
        foreach (var instance in new[] { page, readOnly })
        {
            var editor = (TextEditor)instance.View;
            var before = instance.Capture();
            foreach (var element in new System.Windows.UIElement[] { editor, editor.TextArea })
            {
                var peer = UIElementAutomationPeer.CreatePeerForElement(element);
                var text = (ITextProvider)peer.GetPattern(PatternInterface.Text);
                Require(text.DocumentRange.GetText(-1) == before.Raw && text.GetSelection().Length == 1,
                    $"TextPattern preserves text and selection {instance.Mode} {peer.GetAutomationId()}");
                var value = (IValueProvider)peer.GetPattern(PatternInterface.Value);
                bool rejected = false;
                try { value.SetValue(new string('x', 102400)); }
                catch (InvalidOperationException) { rejected = true; }
                Require(rejected && value.IsReadOnly && value.Value == before.Raw && instance.IsCurrent(before.Position),
                    $"ValuePattern blocks unchecked writes {instance.Mode} {peer.GetAutomationId()}");
            }
        }
        Require(page.Undo() && page.Capture().Raw == "SELECT 1;", "automation leaves native history intact");
    }

    private static async Task CheckPreviewOrder(SqlEditor page, TextEditor editor)
    {
        var area = editor.TextArea;
        var line = new string('x', 102399);
        string raw = "    aX\r\n" + line;
        await page.LoadAsync(raw);
        page.Select(5, 3);
        area.PerformTextInput("\r");
        Require(page.PendingPaste != null && page.Capture().Raw == raw, "guard inherited indentation");
        page.CancelPaste();
        Require(page.Capture().Raw == raw && !page.Undo(), "cancel inherited indentation");
        area.PerformTextInput("\r");
        Require(page.PendingPaste is { } indent && page.AcceptPaste(indent) == EditorResult.Applied &&
            page.Capture().Raw == "    a\r\n    " + line && page.Undo() && page.Capture().Raw == raw,
            "accept and undo inherited indentation");

        // Compare with an unattached native control. It uses the caret line's
        // delimiter and replaces, rather than prepends to, existing indentation.
        foreach (var (spaces, count, guarded) in new[] { ("    ", 102395, false), (" \t", 102396, true) })
        {
            string mixed = "    aX\r\n" + spaces + new string('x', count) + "\ntail";
            var native = new TextEditor { Text = mixed };
            native.Select(5, 3);
            native.TextArea.PerformTextInput("\r");
            await page.LoadAsync(mixed);
            page.Select(5, 3);
            area.PerformTextInput("\r");
            if (guarded)
            {
                Require(page.PendingPaste is { } preview &&
                    string.Concat(preview.Segments(default)) == native.Text, "native mixed EOL preview");
                page.CancelPaste();
                Require(page.Capture().Raw == mixed && !page.Undo(), "cancel mixed EOL indentation");
                area.PerformTextInput("\r");
                Require(page.PendingPaste is { } retry && page.AcceptPaste(retry) == EditorResult.Applied,
                    "accept mixed EOL indentation");
            }
            Require(page.PendingPaste == null && page.Capture().Raw == native.Text &&
                page.Undo() && page.Capture().Raw == mixed, $"native indent replacement and undo {guarded}");
        }
        foreach (string previous in new[] { "\r", "\n", "\r\n" })
        foreach (string next in new[] { "\r", "\n", "\r\n" })
        {
            string prefix = "    a" + previous;
            string adjacent = prefix + line + next + "tail";
            var native = new TextEditor { Text = adjacent };
            native.Select(prefix.Length, 0);
            native.TextArea.PerformTextInput("\r");
            await page.LoadAsync(adjacent);
            page.Select(prefix.Length, 0);
            area.PerformTextInput("\r");
            bool guard = native.Document.Lines.Any(item => item.Length >= 102400);
            Require(guard == (page.PendingPaste != null), "adjacent newline guard matches AvalonEdit");
            if (guard)
            {
                Require(string.Concat(page.PendingPaste!.Segments(default)) == native.Text,
                    "adjacent newline exact preview");
                page.CancelPaste();
                Require(page.Capture().Raw == adjacent && !page.Undo(), "cancel adjacent newline");
                area.PerformTextInput("\r");
                Require(page.AcceptPaste(page.PendingPaste!) == EditorResult.Applied, "accept adjacent newline");
            }
            Require(page.Capture().Raw == native.Text && page.Undo() && page.Capture().Raw == adjacent,
                "adjacent newline text and undo");
        }
        foreach (bool load in new[] { false, true })
        {
            await page.LoadAsync(line);
            var previous = load ? page.LoadAsync("obsolete") : page.PasteAsync("\n");
            area.PerformTextInput("x");
            var preview = page.PendingPaste;
            Require(await previous == EditorResult.Stale && preview != null &&
                ReferenceEquals(page.PendingPaste, preview) && page.Capture().Raw == line &&
                page.AcceptPaste(preview) == EditorResult.Applied && page.Capture().Raw == "x" + line,
                $"native preview supersedes in-flight {(load ? "load" : "paste")}");
        }
    }

    private static async Task CheckRoutedHistory(SqlEditor page)
    {
        var area = ((TextEditor)page.View).TextArea;
        await page.LoadAsync("abc");
        area.Document.Insert(0, "1");
        area.Document.Insert(1, "2");
        Require(page.Undo() && area.Document.UndoStack.CanUndo && area.Document.UndoStack.CanRedo,
            "prepare both history directions");
        var before = page.Capture();
        bool handled = false;
        page.ObserveMessage(0, 0x010D, 0, 0, ref handled);
        foreach (var command in new[] { ApplicationCommands.Undo, ApplicationCommands.Redo })
        {
            bool enabled = command.CanExecute(null, area);
            command.Execute(null, area);
            Require(!enabled && page.IsCurrent(before.Position) && page.Capture().Raw == before.Raw,
                $"IME blocks routed {command.Name}");
        }
        page.ObserveMessage(0, 0x010E, 0, 0, ref handled);
        ApplicationCommands.Redo.Execute(null, area);
        Require(page.Capture().Raw == "12abc", "native redo resumes after composition");
    }

    private static async Task CheckNativeLimits(SqlEditor page, TextEditor control)
    {
        var area = control.TextArea;
        string half = new('x', 51200);
        string split = half + "\r\n" + half;
        await page.LoadAsync(split);
        page.Select(half.Length, 2);
        ApplicationCommands.Delete.Execute(null, area);
        Require(page.Capture().Raw == split && page.PendingPaste != null && !page.Undo(),
            "selection deletion cannot join oversized line");
        page.CancelPaste();
        page.Select(half.Length + 2, 0);
        EditingCommands.Backspace.Execute(null, area);
        Require(page.Capture().Raw == split && page.PendingPaste != null && !page.Undo(),
            "backspace cannot join oversized line");
        page.CancelPaste();
        page.Select(half.Length, 0);
        EditingCommands.Delete.Execute(null, area);
        Require(page.Capture().Raw == split && page.PendingPaste != null && !page.Undo(),
            "delete cannot join oversized line");
        page.CancelPaste();
        string line = new('x', 102399);
        await page.LoadAsync(line);
        area.PerformTextInput("x");
        Require(page.Capture().Raw == line && page.PendingPaste != null && !page.Undo(),
            "typing at long-line boundary requires preview");
        page.CancelPaste();
        EditingCommands.TabForward.Execute(null, area);
        Require(page.Capture().Raw == line && page.PendingPaste != null && !page.Undo(),
            "tab at long-line boundary requires preview");
        page.CancelPaste();
        bool handled = false;
        page.ObserveMessage(0, 0x010D, 0, 0, ref handled);
        area.PerformTextInput("中文");
        page.ObserveMessage(0, 0x010E, 0, 0, ref handled);
        Require(page.Capture().Raw == line && page.PendingPaste is { } preview &&
            page.AcceptPaste(preview) == EditorResult.Applied && page.Capture().Raw == "中文" + line &&
            page.DocumentMode == DocumentMode.Lightweight && page.Undo() && page.DocumentMode == DocumentMode.Standard,
            "IME result requires explicit acceptance, one undo");
        await page.LoadAsync("a\r\n" + line);
        page.Select(0, 3 + line.Length);
        EditingCommands.TabForward.Execute(null, area);
        Require(page.Capture().Raw == "a\r\n" + line && !page.Undo() && page.PendingPaste is { } indent &&
            string.Concat(indent.Segments(default)) == "    a\r\n    " + line,
            "multi-line indent preview cannot partially apply");
        page.CancelPaste();
        string large = string.Concat(Enumerable.Repeat(new string('x', 1023) + "\n", 1023)) + new string('x', 1021);
        await page.LoadAsync(large);
        area.PerformTextInput("中");
        Require(page.DocumentMode == DocumentMode.Lightweight && page.Undo() &&
            page.DocumentMode == DocumentMode.Standard && page.Redo() && page.DocumentMode == DocumentMode.Lightweight,
            "native UTF-8 mode threshold, undo, redo");
        control.Document.Remove(0, 1);
        Require(page.DocumentMode == DocumentMode.Standard, "native deletion restores standard mode");
        await page.LoadAsync(split);
        control.Document.Remove(half.Length, 2);
        Require(page.DocumentMode == DocumentMode.Lightweight && page.Undo() &&
            page.DocumentMode == DocumentMode.Standard, "direct document mutation still updates long-line count");
        string block = new string('x', 8191) + "🙂\n";
        await page.LoadAsync(string.Concat(Enumerable.Repeat(new string('x', 1023) + "\n", 1015)) +
            new string('x', 1019));
        Require(await page.PasteAsync(block) == EditorResult.Applied && page.DocumentMode == DocumentMode.Standard &&
            page.Undo() && page.Redo() && page.DocumentMode == DocumentMode.Standard,
            "UTF-8 accounting across a split surrogate pair");
        area.PerformTextInput("x");
        Require(page.DocumentMode == DocumentMode.Lightweight, "UTF-8 byte just above split surrogate fixture");
    }

    private static async Task CheckClipboardCommands()
    {
        const string raw = "中🙂\r\nX\nY\r尾";
        string? written = null;
        using var page = new SqlEditor(SqlEditorMode.Query, Program.EditorName, text => written = text);
        var area = ((TextEditor)page.View).TextArea;
        await page.LoadAsync(raw);
        page.Select(0, raw.Length);
        ApplicationCommands.Copy.Execute(null, area);
        Require(written == raw && page.Capture().Raw == raw && !page.Undo(), "routed copy exact mixed endings");
        using var destination = new SqlEditor(SqlEditorMode.Query, Program.EditorName);
        Require(await destination.PasteAsync(written!) == EditorResult.Applied && destination.Capture().Raw == raw,
            "copied raw selection round trips through paste preflight");
        written = null;
        ApplicationCommands.Cut.Execute(null, area);
        Require(written == raw && page.Capture().Raw == "" && page.Undo() && page.Capture().Raw == raw,
            "routed cut exact mixed endings and one undo");
        string half = new('a', 51200);
        await page.LoadAsync(half + "\r\n" + half);
        page.Select(half.Length, 2);
        ApplicationCommands.Cut.Execute(null, area);
        Require(written == "\r\n" && page.Capture().Raw == half + "\r\n" + half &&
            page.PendingPaste is { } deletion && !page.Undo() && page.AcceptPaste(deletion) == EditorResult.Applied &&
            page.Capture().Raw == half + half && page.DocumentMode == DocumentMode.Lightweight &&
            page.Undo() && page.DocumentMode == DocumentMode.Standard,
            "cut across line boundary waits for preview before deletion");
        using var failed = new SqlEditor(SqlEditorMode.Query, Program.EditorName, _ => throw new ExternalException());
        await failed.LoadAsync(raw);
        failed.Select(0, raw.Length);
        var before = failed.Position;
        EditorResult? error = null;
        failed.ClipboardFailed += result => error = result;
        ApplicationCommands.Cut.Execute(null, ((TextEditor)failed.View).TextArea);
        Require(error == EditorResult.ClipboardUnavailable && failed.IsCurrent(before) &&
            failed.Capture().Raw == raw && !failed.Undo(), "failed clipboard write cannot delete selection");
        Action<string>? changeTarget = null;
        using var reentrant = new SqlEditor(SqlEditorMode.Query, Program.EditorName, text => changeTarget!(text));
        await reentrant.LoadAsync(raw);
        reentrant.Select(0, raw.Length);
        changeTarget = _ => reentrant.Select(0, 1);
        ApplicationCommands.Cut.Execute(null, ((TextEditor)reentrant.View).TextArea);
        Require(reentrant.Capture().Raw == raw && !reentrant.Undo(), "reentrant clipboard write cannot delete changed target");
        using var readOnly = new SqlEditor(SqlEditorMode.ReadOnly, Program.EditorName, text => written = text);
        // inspector.object.ddl and inspector.object.ddl.snapshot use this same routed Copy path.
        const string ddl = "CREATE TABLE t_first (\r\n    id INTEGER PRIMARY KEY,\n    label TEXT NOT NULL\n);";
        await readOnly.LoadAsync(ddl);
        readOnly.ConfigureDefinition("inspector.synthesized_ddl_text", segmented: false);
        var preview = (TextEditor)readOnly.View;
        preview.ApplyTemplate();
        var input = preview.TextArea;
        Require(readOnly.Position.Length == 0 && !ApplicationCommands.Copy.CanExecute(null, input),
            "no implicit first-line copy");
        EditingCommands.MoveRightByCharacter.Execute(null, input);
        EditingCommands.SelectRightByCharacter.Execute(null, input);
        Require(preview.SelectedText == "R", "read-only DDL supports caret movement and keyboard selection");
        readOnly.Select(ddl.IndexOf("id", StringComparison.Ordinal), "id INTEGER PRIMARY KEY,\n    label".Length);
        var selected = readOnly.Position;
        written = null;
        ApplicationCommands.Copy.Execute(null, input);
        Require(written == "id INTEGER PRIMARY KEY,\n    label" && readOnly.IsCurrent(selected) &&
            readOnly.Capture().Raw == ddl, "copy only selected DDL and preserve selection");
        await readOnly.LoadAsync(raw);
        Require(readOnly.Position.Length == 0, "replacement definition starts unselected");
        readOnly.Select(0, raw.Length);
        written = null;
        ApplicationCommands.Cut.Execute(null, input);
        Require(written == null && readOnly.Capture().Raw == raw, "read-only cut denied");
        ApplicationCommands.Copy.Execute(null, input);
        Require(written == raw && readOnly.Capture().Raw == raw, "read-only copy preserves exact text");
    }
}

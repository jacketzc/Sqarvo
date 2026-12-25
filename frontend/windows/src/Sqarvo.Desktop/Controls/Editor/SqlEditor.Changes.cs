using System.Text;
using System.Windows.Documents;
using System.Windows.Input;
using ICSharpCode.AvalonEdit.Document;
using Sqarvo.Core.Documents;
using Sqarvo.Core.Editor;

namespace Sqarvo.Desktop.Controls.Editor;

public sealed partial class SqlEditor
{
    private long utf8Bytes;
    private int longLineCount;

    private static bool IsLong(long length) => new DocumentSize(0, length).Mode == DocumentMode.Preview;

    // Include one unchanged code unit on both sides. Removing X from CR X LF
    // can move the change offset inside a delimiter and change its owning line.
    private static int CountLongLines(TextDocument document, int start, int length)
    {
        var line = document.GetLineByOffset(Math.Max(0, start - 1));
        int end = start + length;
        if (end < document.TextLength) end++;
        int count = 0;
        for (; line != null && line.Offset <= end; line = line.NextLine)
            if (IsLong(line.Length)) count++;
        return count;
    }

    private static long Bytes(ITextSource part)
    {
        if (part.TextLength <= 8192) return Encoding.UTF8.GetByteCount(part.Text);
        using var reader = part.CreateReader();
        var block = new char[8192];
        var output = new byte[Encoding.UTF8.GetMaxByteCount(block.Length)];
        var encoder = Encoding.UTF8.GetEncoder();
        long bytes = 0;
        int count;
        do
        {
            count = reader.Read(block, 0, block.Length);
            // GetBytes carries a trailing high surrogate across reads. Repeated
            // GetByteCount calls alone do not advance the encoder state.
            bytes += encoder.GetBytes(block, 0, count, output, 0, flush: count == 0);
        } while (count != 0);
        return bytes;
    }

    private void OnChanging(object? sender, DocumentChangeEventArgs e)
    {
        if (longLineCount != 0)
            longLineCount -= CountLongLines(editor.Document, e.Offset, e.RemovalLength);
    }

    // All native changes, including undo/redo, use the same incremental accounting.
    private void OnChanged(object? sender, DocumentChangeEventArgs e)
    {
        version++;
        PendingPaste = null;
        utf8Bytes += Bytes(e.InsertedText) - Bytes(e.RemovedText);
        longLineCount += CountLongLines(editor.Document, e.Offset, e.InsertionLength);
        var mode = longLineCount > 0 ? DocumentMode.Lightweight : new DocumentSize(utf8Bytes, 0).Mode;
        if (DocumentMode == mode) return;
        DocumentMode = mode;
        InputStateChanged?.Invoke(this, EventArgs.Empty);
    }

    // Check the two surviving line fragments plus the new input. No whole-document
    // snapshot is needed on the common path. A preview freezes the original target
    // separately from the edit range (Backspace/Delete can have no selection).
    private bool NeedsPreview(int start, int length, string text)
    {
        var document = editor.Document;
        var first = document.GetLineByOffset(start);
        var last = document.GetLineByOffset(start + length);
        long line = start - first.Offset;
        long longest = 0;
        foreach (char c in text)
        {
            if (c is '\r' or '\n')
            {
                longest = Math.Max(longest, line);
                line = 0;
            }
            else line++;
        }
        longest = Math.Max(longest, line + last.EndOffset - start - length);
        if (!IsLong(longest)) return false;
        // Let an already accepted long line be shortened in place.
        if (first == last && longest <= first.Length) return false;
        // The document version and selection are unchanged, but older work
        // must never commit over this newer edit intent.
        inputEpoch++;
        PendingPaste = new PastePreview(document.CreateSnapshot(), Position, text, start, length);
        PasteRejected?.Invoke(EditorResult.PreviewRequired);
        return true;
    }

    private void OnTextEntering(object? sender, TextCompositionEventArgs e)
    {
        // AvalonEdit calls TextEntering for ordinary typing and the final IME result.
        // Do not discard committed text just because the native IME has yet to end.
        if (e.Handled || e.Text.Length == 0) return;
        if (editor.IsReadOnly) { e.Handled = true; return; }
        int start = editor.SelectionStart;
        int length = editor.SelectionLength;
        string input = e.Text;
        if (input is "\r" or "\n" or "\r\n")
        {
            // AvalonEdit applies the default indentation after TextEntering.
            // Only the prefix surviving the selection can supply indentation.
            var doc = editor.Document;
            var first = doc.GetLineByOffset(start);
            var delimiter = TextUtilities.GetNewLineFromDocument(doc, editor.TextArea.Caret.Line);
            // An inserted LF can complete the preceding stand-alone CR. This
            // leaves no empty line between the old line and the caret.
            if (delimiter == "\n" && first.Offset == start && start > 0 &&
                doc.GetCharAt(start - 1) == '\r')
                first = first.PreviousLine;
            int indent = Math.Min(start - first.Offset,
                TextUtilities.GetLeadingWhitespace(doc, first).Length);
            // ReplaceSelectionWithNewLine takes the delimiter from the caret
            // (not always the selection start). DefaultIndentationStrategy
            // replaces the new line's leading spaces/tabs in the surviving tail.
            length += TextUtilities.GetWhitespaceAfter(doc, start + length).Length;
            input = delimiter + doc.GetText(first.Offset, indent);
        }
        if (NeedsPreview(start, length, input))
            e.Handled = true;
    }

    private bool GuardTab()
    {
        var area = editor.TextArea;
        if (!area.Selection.IsMultiline)
            return NeedsPreview(editor.SelectionStart, editor.SelectionLength,
                editor.Options.GetIndentationString(area.Caret.Column));

        // AvalonEdit indents each selected line independently. Inspect all of
        // them before the first mutation so a rejection cannot partially indent.
        var document = editor.Document;
        var first = document.GetLineByOffset(editor.SelectionStart);
        int end = editor.SelectionStart + editor.SelectionLength;
        var last = document.GetLineByOffset(end);
        if (last.Offset == end && last != first) last = last.PreviousLine;
        var indent = editor.Options.IndentationString;
        for (var line = first; line != null; line = line.NextLine)
        {
            if (IsLong((long)line.Length + indent.Length))
            {
                int length = last.EndOffset - first.Offset;
                long size = length + (long)(last.LineNumber - first.LineNumber + 1) * indent.Length;
                if (size > EditorClipboard.PayloadUnits)
                {
                    PasteRejected?.Invoke(EditorResult.PasteTooLarge);
                    return true;
                }
                var replacement = new StringBuilder((int)size);
                for (var current = first; current != null; current = current.NextLine)
                {
                    replacement.Append(indent).Append(document.GetText(current.Offset,
                        current == last ? current.Length : current.TotalLength));
                    if (current == last) break;
                }
                return NeedsPreview(first.Offset, length, replacement.ToString());
            }
            if (line == last) break;
        }
        return false;
    }

    private bool GuardEdit(ICommand command)
    {
        if (command == EditingCommands.TabForward) return GuardTab();
        bool back = command == EditingCommands.Backspace || command == EditingCommands.DeletePreviousWord;
        if (!back && command != EditingCommands.Delete && command != ApplicationCommands.Delete &&
            command != EditingCommands.DeleteNextWord) return false;
        int start = editor.SelectionStart, length = editor.SelectionLength;
        if (length == 0)
        {
            var line = editor.Document.GetLineByOffset(start);
            if (back && start == line.Offset && line.PreviousLine is { } previous)
            {
                start = previous.EndOffset;
                length = previous.DelimiterLength;
            }
            else if (!back && start == line.EndOffset) length = line.DelimiterLength;
        }
        return length != 0 && NeedsPreview(start, length, "");
    }
}

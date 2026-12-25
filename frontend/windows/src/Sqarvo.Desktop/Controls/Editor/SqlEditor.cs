using System.IO;
using System.Text;
using System.Windows;
using System.Windows.Automation;
using ICSharpCode.AvalonEdit.Document;
using Sqarvo.Core.Documents;
using Sqarvo.Core.Editor;

namespace Sqarvo.Desktop.Controls.Editor;

/// <summary>Owns one AvalonEdit document and its native history. Attach View to a single page.</summary>
public sealed partial class SqlEditor : ISqlEditor
{
    private readonly EditorControl editor = new();
    private readonly Action<string> writeClipboard;
    private readonly Guid id = Guid.NewGuid();
    // Even when a tiny preflight finishes immediately, commit on the next dispatcher
    // turn. Revalidate after the originating input event has finished routing.
    private const ConfigureAwaitOptions ResumeOnDispatcher =
        ConfigureAwaitOptions.ContinueOnCapturedContext | ConfigureAwaitOptions.ForceYielding;
    private long version;
    private CancellationTokenSource? pending;
    private bool disposed;

    public SqlEditor(SqlEditorMode mode, string accessibleName)
        : this(mode, accessibleName, text => Clipboard.SetText(text, TextDataFormat.UnicodeText)) { }

    internal SqlEditor(SqlEditorMode mode, string accessibleName, Action<string> writeClipboard)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(accessibleName);
        this.writeClipboard = writeClipboard;
        Mode = mode;
        editor.IsReadOnly = mode == SqlEditorMode.ReadOnly;
        editor.ShowLineNumbers = true;
        editor.WordWrap = false;
        editor.Options.EnableImeSupport = true;
        editor.Options.AllowToggleOverstrikeMode = false;
        editor.Options.IndentationSize = 4;
        editor.Options.ConvertTabsToSpaces = true;
        editor.Options.EnableHyperlinks = editor.Options.EnableEmailHyperlinks = false;
        editor.Options.EnableRectangularSelection = editor.Options.EnableTextDragDrop = false;
        editor.AllowDrop = editor.TextArea.AllowDrop = editor.TextArea.TextView.AllowDrop = false;
        AutomationProperties.SetName(editor, accessibleName);
        AutomationProperties.SetName(editor.TextArea, accessibleName);
        AutomationProperties.SetAutomationId(editor, "tabs.query.editor");
        AutomationProperties.SetAutomationId(editor.TextArea, "tabs.query.editor.input");
        editor.Document.Changed += OnChanged;
        editor.Document.Changing += OnChanging;
        AttachInput();
    }

    public FrameworkElement View => editor;
    internal void ConfigureDefinition(string nameKey, bool segmented) =>
        editor.ConfigureDefinition(nameKey, !segmented && DocumentMode == DocumentMode.Standard);

    internal bool HasText => editor.Document.TextLength != 0;
    internal event EventHandler TextChanged
    {
        add => editor.TextChanged += value;
        remove => editor.TextChanged -= value;
    }
    public SqlEditorMode Mode { get; }
    public DocumentMode DocumentMode { get; private set; }

    public EditorPosition Position
    {
        get
        {
            VerifyAlive();
            return new(id, version, editor.SelectionStart, editor.SelectionLength, editor.CaretOffset);
        }
    }

    public EditorSnapshot Capture() => new(Position, editor.Document.Text);

    public bool IsCurrent(EditorPosition position) => !disposed && Position == position;

    private void VerifyAlive()
    {
        editor.VerifyAccess();
        ObjectDisposedException.ThrowIf(disposed, this);
    }

    public void Select(int start, int length)
    {
        VerifyAlive();
        if (start < 0 || start > editor.Document.TextLength || length < 0 ||
            length > editor.Document.TextLength - start || SplitsPair(start) || SplitsPair(start + length))
            throw new ArgumentOutOfRangeException(nameof(start));
        editor.Select(start, length);
    }

    private bool SplitsPair(int offset)
    {
        var document = editor.Document;
        if (offset == 0 || offset == document.TextLength) return false;
        char before = document.GetCharAt(offset - 1), after = document.GetCharAt(offset);
        return before == '\r' && after == '\n' || char.IsSurrogatePair(before, after);
    }

    public bool Undo() => !disposed && !editor.IsReadOnly && !IsComposing && editor.Undo();
    public bool Redo() => !disposed && !editor.IsReadOnly && !IsComposing && editor.Redo();

    public async Task<EditorResult> LoadAsync(string raw, bool acceptLongLines = false,
        CancellationToken token = default)
    {
        ArgumentNullException.ThrowIfNull(raw);
        var target = Position;
        var epoch = inputEpoch;
        if (IsComposing) return EditorResult.Composing;
        if (pending != null) return EditorResult.Busy;
        using var operation = pending = CancellationTokenSource.CreateLinkedTokenSource(token);
        try
        {
            var (size, document, longLines) = await Task.Run<(DocumentSize, TextDocument?, int)>(async () =>
            {
                var size = await SqlDocument.InspectAsync(new StringReader(raw), operation.Token);
                operation.Token.ThrowIfCancellationRequested();
                if (size.Mode == DocumentMode.Preview && !acceptLongLines) return (size, null, 0);
                var document = new TextDocument(raw);
                int count = size.Mode == DocumentMode.Preview ? CountLongLines(document, 0, raw.Length) : 0;
                document.SetOwnerThread(null);
                return (size, document, count);
            }, operation.Token).ConfigureAwait(ResumeOnDispatcher);
            operation.Token.ThrowIfCancellationRequested();
            if (!IsCurrent(target) || inputEpoch != epoch || IsComposing) return EditorResult.Stale;
            if (document == null) return EditorResult.PreviewRequired;

            document.SetOwnerThread(Thread.CurrentThread);
            PendingPaste = null;
            editor.Document.Changed -= OnChanged;
            editor.Document.Changing -= OnChanging;
            // Reload, including equal text, invalidates outstanding responses and clears history.
            version++;
            utf8Bytes = size.Utf8Bytes;
            longLineCount = longLines;
            DocumentMode = size.Mode == DocumentMode.Standard ? DocumentMode.Standard : DocumentMode.Lightweight;
            editor.Document = document;
            document.Changed += OnChanged;
            document.Changing += OnChanging;
            editor.Select(0, 0);
            editor.ScrollToHome();
            InputStateChanged?.Invoke(this, EventArgs.Empty);
            return EditorResult.Applied;
        }
        catch (EncoderFallbackException) { return EditorResult.InvalidText; }
        finally { pending = null; }
    }

    public async Task<EditorResult> PasteAsync(string text, CancellationToken token = default)
    {
        ArgumentNullException.ThrowIfNull(text);
        var target = Position;
        var epoch = inputEpoch;
        if (editor.IsReadOnly) return EditorResult.ReadOnly;
        if (IsComposing) return EditorResult.Composing;
        if (pending != null) return EditorResult.Busy;
        PendingPaste = null;
        if (text.Length > EditorClipboard.PayloadUnits ||
            editor.Document.TextLength - target.Length > int.MaxValue - text.Length)
            return EditorResult.PasteTooLarge;
        if (text.Length == 0 || SplitsPair(target.Start) ||
            SplitsPair(target.Start + target.Length)) return EditorResult.InvalidText;
        using var operation = pending = CancellationTokenSource.CreateLinkedTokenSource(token);
        try
        {
            var paste = new PastePreview(editor.Document.CreateSnapshot(), target, text);
            var size = await Task.Run<DocumentSize?>(async () =>
            {
                if (text.Contains('\0')) return null;
                using var combined = paste.OpenReader();
                return await SqlDocument.InspectAsync(combined, operation.Token);
            }, operation.Token).ConfigureAwait(ResumeOnDispatcher);
            operation.Token.ThrowIfCancellationRequested();
            if (!IsCurrent(target) || inputEpoch != epoch || IsComposing) return EditorResult.Stale;
            if (size == null) return EditorResult.InvalidText;
            if (size.Value.Mode == DocumentMode.Preview)
            {
                PendingPaste = paste;
                return EditorResult.PreviewRequired;
            }
            return ApplyPaste(paste);
        }
        catch (EncoderFallbackException) { return EditorResult.InvalidText; }
        finally { pending = null; }
    }

    public IPastePreview? PendingPaste { get; private set; }

    public void CancelPaste()
    {
        VerifyAlive();
        PendingPaste = null;
    }

    public EditorResult AcceptPaste(IPastePreview preview)
    {
        VerifyAlive();
        if (preview is not PastePreview paste || !ReferenceEquals(preview, PendingPaste))
            return EditorResult.Stale;
        if (pending != null) return EditorResult.Busy;
        if (IsComposing) return EditorResult.Composing;
        PendingPaste = null;
        return IsCurrent(paste.Target) ? ApplyPaste(paste) : EditorResult.Stale;
    }

    private EditorResult ApplyPaste(PastePreview paste)
    {
        editor.Document.Replace(paste.Start, paste.Length, paste.Text);
        var end = paste.Start + paste.Text.Length;
        // A pasted trailing CR can join an existing LF.
        editor.Select(SplitsPair(end) ? end + 1 : end, 0);
        editor.TextArea.Caret.BringCaretToView();
        return EditorResult.Applied;
    }

    public void Dispose()
    {
        if (disposed) return;
        editor.VerifyAccess();
        disposed = true;
        PendingPaste = null;
        pending?.Cancel();
        DetachInput();
        editor.Document.Changed -= OnChanged;
        editor.Document.Changing -= OnChanging;
        editor.Document = null;
        InputStateChanged = null;
        PasteRejected = null;
        ClipboardFailed = null;
    }
}

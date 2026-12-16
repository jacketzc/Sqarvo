using System.IO;
using System.Text;
using System.Windows;
using System.Windows.Automation;
using ICSharpCode.AvalonEdit;
using ICSharpCode.AvalonEdit.Document;
using Sqarvo.Core.Documents;
using Sqarvo.Core.Editor;

namespace Sqarvo.Desktop.Controls.Editor;

/// <summary>Owns one AvalonEdit document and its native history. Attach View to a single page.</summary>
public sealed partial class SqlEditor : ISqlEditor
{
    private readonly TextEditor editor = new();
    private readonly Guid id = Guid.NewGuid();
    // Even when a tiny preflight finishes immediately, commit on the next dispatcher
    // turn. Revalidate after the originating input event has finished routing.
    private const ConfigureAwaitOptions ResumeOnDispatcher =
        ConfigureAwaitOptions.ContinueOnCapturedContext | ConfigureAwaitOptions.ForceYielding;
    private long version;
    private CancellationTokenSource? pending;
    private bool disposed;

    public SqlEditor(SqlEditorMode mode, string accessibleName)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(accessibleName);
        Mode = mode;
        editor.IsReadOnly = mode == SqlEditorMode.ReadOnly;
        editor.ShowLineNumbers = true;
        editor.WordWrap = false;
        editor.Options.EnableImeSupport = true;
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
        AttachInput();
    }

    public FrameworkElement View => editor;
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

    private void OnChanged(object? sender, DocumentChangeEventArgs e) => version++;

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
        if (IsComposing) return EditorResult.Composing;
        if (pending != null) return EditorResult.Busy;
        using var operation = pending = CancellationTokenSource.CreateLinkedTokenSource(token);
        try
        {
            var (size, document) = await Task.Run<(DocumentSize, TextDocument?)>(async () =>
            {
                var size = await SqlDocument.InspectAsync(new StringReader(raw), operation.Token);
                operation.Token.ThrowIfCancellationRequested();
                if (size.Mode == DocumentMode.Preview && !acceptLongLines) return (size, null);
                var document = new TextDocument(raw);
                document.SetOwnerThread(null);
                return (size, document);
            }, operation.Token).ConfigureAwait(ResumeOnDispatcher);
            operation.Token.ThrowIfCancellationRequested();
            if (!IsCurrent(target) || IsComposing) return EditorResult.Stale;
            if (document == null) return EditorResult.PreviewRequired;

            document.SetOwnerThread(Thread.CurrentThread);
            editor.Document.Changed -= OnChanged;
            // Reload, including equal text, invalidates outstanding responses and clears history.
            version++;
            DocumentMode = size.Mode == DocumentMode.Standard ? DocumentMode.Standard : DocumentMode.Lightweight;
            editor.Document = document;
            document.Changed += OnChanged;
            editor.Select(0, 0);
            editor.ScrollToHome();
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
        if (text.Length > EditorClipboard.Limit) return EditorResult.PasteTooLarge;
        if (text.Length == 0 || text.Contains('\0') || SplitsPair(target.Start) ||
            SplitsPair(target.Start + target.Length)) return EditorResult.InvalidText;
        // As in R9, only small edits in a standard buffer use the direct paste path.
        // Even the lower bound (one UTF-8 byte per UTF-16 unit) caps materialization.
        if (new DocumentSize(editor.Document.TextLength, 0).Mode != DocumentMode.Standard)
            return EditorResult.LightweightRequired;
        using var operation = pending = CancellationTokenSource.CreateLinkedTokenSource(token);
        try
        {
            var snapshot = editor.Document.CreateSnapshot();
            var size = await Task.Run(async () =>
            {
                var combined = snapshot.Text.Remove(target.Start, target.Length).Insert(target.Start, text);
                return await SqlDocument.InspectAsync(new StringReader(combined), operation.Token);
            }, operation.Token).ConfigureAwait(ResumeOnDispatcher);
            operation.Token.ThrowIfCancellationRequested();
            if (!IsCurrent(target) || inputEpoch != epoch || IsComposing) return EditorResult.Stale;
            if (size.Mode == DocumentMode.Preview) return EditorResult.PreviewRequired;
            if (size.Mode == DocumentMode.Lightweight) return EditorResult.LightweightRequired;
            editor.Document.Replace(target.Start, target.Length, text);
            var end = target.Start + text.Length;
            // A pasted trailing CR can join an existing LF.
            editor.Select(SplitsPair(end) ? end + 1 : end, 0);
            editor.TextArea.Caret.BringCaretToView();
            return EditorResult.Applied;
        }
        catch (EncoderFallbackException) { return EditorResult.InvalidText; }
        finally { pending = null; }
    }

    public void Dispose()
    {
        if (disposed) return;
        editor.VerifyAccess();
        disposed = true;
        pending?.Cancel();
        DetachInput();
        editor.Document.Changed -= OnChanged;
        editor.Document = null;
        InputStateChanged = null;
        PasteRejected = null;
    }
}

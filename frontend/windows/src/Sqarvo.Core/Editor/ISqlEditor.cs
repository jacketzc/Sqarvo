using Sqarvo.Core.Documents;

namespace Sqarvo.Core.Editor;

public enum SqlEditorMode { Query, View, ReadOnly }

public enum EditorResult
{
    Applied, PreviewRequired, InvalidText, PasteTooLarge,
    ReadOnly, Composing, Stale, Busy, ClipboardUnavailable
}

/// <summary>Zero-based UTF-16 offsets into the original text, counting both units of CRLF.</summary>
public readonly record struct EditorPosition(Guid Id, long Version, int Start, int Length, int Caret);

public sealed record EditorSnapshot(EditorPosition Position, string Raw)
{
    public override string ToString() => $"EditorSnapshot {Position.Id} v{Position.Version}";
}

/// <summary>Exact post-paste document, read sequentially in bounded read-only segments.</summary>
public interface IPastePreview
{
    IEnumerable<string> Segments(CancellationToken token);
}

/// <summary>One UI-thread document per page. Capture text only on demand.
/// Recheck Position after async work. PreviewRequired leaves the old document intact
/// so the host can offer SqlDocument.Segments in a separate read-only page.</summary>
public interface ISqlEditor : IDisposable
{
    SqlEditorMode Mode { get; }
    DocumentMode DocumentMode { get; }
    EditorPosition Position { get; }
    EditorSnapshot Capture();
    bool IsCurrent(EditorPosition position);
    Task<EditorResult> LoadAsync(string raw, bool acceptLongLines = false, CancellationToken token = default);
    Task<EditorResult> PasteAsync(string text, CancellationToken token = default);
    IPastePreview? PendingPaste { get; }
    EditorResult AcceptPaste(IPastePreview preview);
    void CancelPaste();
    void Select(int start, int length);
    bool Undo();
    bool Redo();
    void FocusEditor();
    bool IsComposing { get; }
    bool CanExecuteQuery { get; }
    bool CanComplete { get; }
    event EventHandler? InputStateChanged;
    event Action<EditorResult>? PasteRejected;
    event Action<EditorResult>? ClipboardFailed;
}

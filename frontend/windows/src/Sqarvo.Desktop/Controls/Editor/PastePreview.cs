using System.IO;
using ICSharpCode.AvalonEdit.Document;
using Sqarvo.Core.Documents;
using Sqarvo.Core.Editor;

namespace Sqarvo.Desktop.Controls.Editor;

/// <summary>Share the immutable snapshot across inspection and preview. Never flatten
/// a large existing buffer just to splice in the clipboard contents.</summary>
internal sealed class PastePreview(ITextSource snapshot, EditorPosition target, string text, int? start = null,
    int? length = null) : IPastePreview
{
    internal EditorPosition Target { get; } = target;
    internal int Start { get; } = start ?? target.Start;
    internal int Length { get; } = length ?? target.Length;
    internal string Text { get; } = text;

    internal TextReader OpenReader()
    {
        int end = Start + Length;
        return new JoinedReader(snapshot.CreateReader(0, Start), new StringReader(Text),
            snapshot.CreateReader(end, snapshot.TextLength - end));
    }

    public IEnumerable<string> Segments(CancellationToken token)
    {
        using var reader = OpenReader();
        foreach (string segment in SqlDocument.Segments(reader, token)) yield return segment;
    }

    private sealed class JoinedReader(params TextReader[] parts) : TextReader
    {
        private int index;

        public override int Read(char[] buffer, int offset, int count)
        {
            while (index < parts.Length && count > 0)
            {
                int read = parts[index].Read(buffer, offset, count);
                if (read > 0) return read;
                index++;
            }
            return 0;
        }

        protected override void Dispose(bool disposing)
        {
            if (disposing)
                foreach (var part in parts) part.Dispose();
            base.Dispose(disposing);
        }
    }
}

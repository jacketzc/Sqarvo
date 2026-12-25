using System.Text;
using Sqarvo.Core.Documents;

LayoutChecks.Run();
WorkspaceChecks.Run();

static async Task Check(string sql, DocumentMode mode, int longest)
{
    var result = await SqlDocument.InspectAsync(new StringReader(sql), default);
    if (result.Utf8Bytes != Encoding.UTF8.GetByteCount(sql) ||
        result.LongestLine != longest || result.Mode != mode)
        throw new InvalidOperationException("Document classification failed");
    int offset = 0;
    foreach (string piece in SqlDocument.Segments(new StringReader(sql), default))
    {
        if (piece.Length > 8192 || !sql.AsSpan(offset, piece.Length).SequenceEqual(piece) ||
            (offset > 0 && sql[offset - 1] == '\r' && piece[0] == '\n'))
            throw new InvalidOperationException("Broken segment boundary");
        offset += piece.Length;
    }
    if (offset != sql.Length) throw new InvalidOperationException("Incomplete preview");
}

await Check("", DocumentMode.Standard, 0);
await Check("a\rX\nb\r\n", DocumentMode.Standard, 1);
await Check(new string('中', 8191) + "🙂e\u0301", DocumentMode.Standard, 8195);
await Check(new string('a', 8191) + "\r\n", DocumentMode.Standard, 8191);
await Check(new string('a', 102399), DocumentMode.Standard, 102399);
await Check(new string('a', 102400), DocumentMode.Preview, 102400);
await Check(new string('a', 5 * 1024 * 1024), DocumentMode.Preview, 5 * 1024 * 1024);
var multiple = string.Concat(Enumerable.Repeat("abc\n", 262144));
await Check(multiple[..^1], DocumentMode.Standard, 3);
await Check(multiple, DocumentMode.Lightweight, 3);
try
{
    await SqlDocument.InspectAsync(new StringReader("a\ud800"), default);
    throw new InvalidOperationException("Invalid Unicode accepted");
}
catch (EncoderFallbackException) { }
try
{
    await SqlDocument.InspectAsync(new StringReader(multiple), new CancellationToken(true));
    throw new InvalidOperationException("Cancellation ignored");
}
catch (OperationCanceledException) { }
Console.WriteLine("PASS document sizes, streaming preview, Unicode, cancellation");

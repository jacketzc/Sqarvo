using System.Buffers;
using System.Text;

namespace Sqarvo.Core.Documents;

public enum DocumentMode { Standard, Lightweight, Preview }

/// <summary>Sizes refer to the original text. Neither threshold limits execution.</summary>
public readonly record struct DocumentSize(long Utf8Bytes, long LongestLine)
{
    public DocumentMode Mode => LongestLine >= 102_400 ? DocumentMode.Preview :
        Utf8Bytes >= 1_048_576 ? DocumentMode.Lightweight : DocumentMode.Standard;
}

public static class SqlDocument
{
    // Decoding failures, including lone surrogates at EOF, must not silently rewrite SQL.
    private static readonly Encoding Utf8 = new UTF8Encoding(false, true);

    public static async Task<DocumentSize> InspectAsync(TextReader source, CancellationToken token)
    {
        var encoder = Utf8.GetEncoder();
        var block = ArrayPool<char>.Shared.Rent(8192);
        var bytes = ArrayPool<byte>.Shared.Rent(Utf8.GetMaxByteCount(block.Length));
        try
        {
            long total = 0, line = 0, longest = 0;
            while (true)
            {
                token.ThrowIfCancellationRequested();
                int count = await source.ReadAsync(block.AsMemory(), token).ConfigureAwait(false);
                total += encoder.GetBytes(block, 0, count, bytes, 0, flush: count == 0);
                if (count == 0) return new(total, Math.Max(line, longest));
                for (int i = 0; i < count; ++i)
                {
                    if (block[i] is '\r' or '\n')
                    {
                        longest = Math.Max(longest, line);
                        line = 0;
                    }
                    else ++line;
                }
            }
        }
        finally
        {
            ArrayPool<char>.Shared.Return(block, clearArray: true);
            ArrayPool<byte>.Shared.Return(bytes, clearArray: true);
        }
    }

    /// <summary>Read sequential preview segments without consuming part of a CRLF or scalar.</summary>
    public static IEnumerable<string> Segments(TextReader source, CancellationToken token)
    {
        var buffer = new char[8192];
        int carry = 0;
        while (true)
        {
            token.ThrowIfCancellationRequested();
            int length = carry + source.ReadBlock(buffer, carry, buffer.Length - carry);
            if (length == 0) yield break;
            carry = length == buffer.Length && (buffer[length - 1] == '\r' ||
                char.IsHighSurrogate(buffer[length - 1])) ? 1 : 0;
            int take = length - carry;
            _ = Utf8.GetByteCount(buffer, 0, take);
            yield return new string(buffer, 0, take);
            if (carry != 0) buffer[0] = buffer[take];
        }
    }
}

using System.Text;

namespace Sqarvo.Core.Grid;

public enum CopyStatus { Copied, InvalidSelection, Incomplete, Limit, InvalidText, Unavailable }

/// <summary>Serialize a cell rectangle or complete rows in result order. Never return a partial copy.</summary>
public static class GridTsv
{
    public const int FieldLimit = 64 * 1024, ByteLimit = 1024 * 1024, CellLimit = 4096, ColumnLimit = 128;
    internal static readonly Encoding Utf8 = new UTF8Encoding(false, true);

    public static CopyStatus Encode(GridPage page, IEnumerable<(int Row, int Column)> selection, out string text)
    {
        text = "";
        int top = int.MaxValue, bottom = -1, left = int.MaxValue, right = -1;
        var cells = new HashSet<(int, int)>();
        foreach (var (r, c) in selection)
        {
            if ((uint)r >= page.Rows.Count || (uint)c >= page.Columns || !cells.Add((r, c)))
                return CopyStatus.InvalidSelection;
            top = Math.Min(top, r);
            bottom = Math.Max(bottom, r);
            left = Math.Min(left, c);
            right = Math.Max(right, c);
            if (right - left >= ColumnLimit || bottom - top >= GridPages.MaxRows ||
                (right - left + 1) * (bottom - top + 1) > CellLimit)
                return CopyStatus.Limit;
        }
        if (cells.Count == 0 || cells.Count != (right - left + 1) * (bottom - top + 1))
            return CopyStatus.InvalidSelection;

        return Write(page, Enumerable.Range(top, bottom - top + 1).ToArray(), left, right, out text);
    }

    public static CopyStatus EncodeRows(GridPage page, IEnumerable<int> selection, out string text)
    {
        text = "";
        var rows = new SortedSet<int>();
        foreach (int row in selection)
        {
            if ((uint)row >= page.Rows.Count || !rows.Add(row)) return CopyStatus.InvalidSelection;
            if (page.Columns > ColumnLimit || rows.Count > GridPages.MaxRows || rows.Count * page.Columns > CellLimit)
                return CopyStatus.Limit;
        }
        if (rows.Count == 0) return CopyStatus.InvalidSelection;
        return Write(page, rows, 0, page.Columns - 1, out text);
    }

    private static CopyStatus Write(GridPage page, IReadOnlyCollection<int> rows, int left, int right, out string text)
    {
        text = "";
        var output = new StringBuilder();
        int remaining = ByteLimit - (rows.Count - 1) * 2 - rows.Count * (right - left);
        foreach (int r in rows)
        {
            if (output.Length != 0) output.Append("\r\n");
            for (int c = left; c <= right; c++)
            {
                if (c > left) output.Append('\t');
                var value = page.Rows[r][c];
                if (value.Incomplete) return CopyStatus.Incomplete;
                string field = value.Text ?? @"\N";
                if (field.Length > FieldLimit) return CopyStatus.Limit;
                if (field.Contains('\0')) return CopyStatus.InvalidText;
                int bytes;
                try { bytes = Utf8.GetByteCount(field); }
                catch (EncoderFallbackException) { return CopyStatus.InvalidText; }
                if (bytes > FieldLimit) return CopyStatus.Limit;
                if (value.Text is "" or @"\N" || field.AsSpan().IndexOfAny("\t\r\n\"") >= 0)
                {
                    field = "\"" + field.Replace("\"", "\"\"") + "\"";
                    bytes = Utf8.GetByteCount(field);
                }
                remaining -= bytes;
                if (remaining < 0) return CopyStatus.Limit;
                output.Append(field);
            }
        }
        text = output.ToString();
        return CopyStatus.Copied;
    }
}

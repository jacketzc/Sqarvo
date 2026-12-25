using System.ComponentModel;
using System.Text;

namespace Sqarvo.Core.Grid;

/// <summary>Display projection. Null denotes SQL NULL. Incomplete values cannot be copied or edited.</summary>
public readonly record struct GridValue(string? Text, bool Incomplete = false);

/// <summary>
/// Return one bounded slice of an immutable ordered result. Honor cancellation and cap the
/// payload at the source before materializing it. No DB calls from a cell binding.
/// </summary>
public delegate Task<GridValue[][]> ReadGridPage(int offset, int count, CancellationToken token);

/// <summary>
/// One instance per result generation. Ordinals are stable only within this snapshot.
/// The caller owns the cursor and must replace this instance on reorder or identity change.
/// </summary>
public sealed class GridPages : IDisposable
{
    public const int MaxRows = 500, CacheLimit = 3;
    public const int MaxPageBytes = 8 * 1024 * 1024;
    private readonly List<GridPage> cache = [];
    private readonly ReadGridPage read;
    private readonly Drafts drafts = new();
    private readonly CancellationTokenSource lifetime = new();
    private readonly int rows, pageSize;
    private bool loading, disposed;

    public GridPages(int rows, int columns, ReadGridPage read, int pageSize = MaxRows)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(rows);
        if (columns is < 1 or > 200) throw new ArgumentOutOfRangeException(nameof(columns));
        if (pageSize is < 1 or > MaxRows) throw new ArgumentOutOfRangeException(nameof(pageSize));
        this.rows = rows;
        this.read = read ?? throw new ArgumentNullException(nameof(read));
        this.pageSize = pageSize;
        Columns = columns;
        PageCount = rows == 0 ? 1 : 1 + (rows - 1) / pageSize;
    }

    public int Columns { get; }
    public int PageCount { get; }
    public int CachedCount { get { lock (cache) return cache.Count; } }

    /// <summary>Single flight. Failed or cancelled reads leave the previous page usable.</summary>
    public async Task<GridPage> GetAsync(int index, CancellationToken token = default)
    {
        token.ThrowIfCancellationRequested();
        CancellationTokenSource linked;
        lock (cache)
        {
            ObjectDisposedException.ThrowIf(disposed, this);
            if ((uint)index >= PageCount) throw new ArgumentOutOfRangeException(nameof(index));
            if (loading) throw new InvalidOperationException("grid.busy");
            int slot = cache.FindIndex(p => p.Index == index);
            if (slot >= 0)
            {
                var hit = cache[slot];
                cache.RemoveAt(slot);
                cache.Add(hit);
                return hit;
            }
            linked = CancellationTokenSource.CreateLinkedTokenSource(token, lifetime.Token);
            loading = true;
        }

        try
        {
            int offset = index * pageSize, count = Math.Min(pageSize, rows - offset);
            var page = await Task.Run(async () =>
            {
                var input = count == 0 ? [] : await read(offset, count, linked.Token).ConfigureAwait(false);
                linked.Token.ThrowIfCancellationRequested();
                if (input.Length != count) throw new InvalidDataException("grid.rows");
                var items = new GridRow[count];
                int remaining = MaxPageBytes;
                for (int r = 0; r < count; r++)
                {
                    linked.Token.ThrowIfCancellationRequested();
                    if (input[r].Length != Columns) throw new InvalidDataException("grid.columns");
                    var values = (GridValue[])input[r].Clone();
                    foreach (var value in values)
                    {
                        if (value.Text is not { } text) continue;
                        if (text.Length > remaining / sizeof(char)) throw new InvalidDataException("grid.capacity");
                        remaining -= text.Length * sizeof(char);
                    }
                    items[r] = new GridRow(drafts, offset + r, values);
                }
                return new GridPage(index, Columns, Array.AsReadOnly(items));
            }, linked.Token).ConfigureAwait(false);
            lock (cache)
            {
                linked.Token.ThrowIfCancellationRequested();
                ObjectDisposedException.ThrowIf(disposed, this);
                if (cache.Count == CacheLimit) cache.RemoveAt(0);
                cache.Add(page);
                return page;
            }
        }
        finally
        {
            linked.Dispose();
            lock (cache) loading = false;
        }
    }

    public void Dispose()
    {
        lock (cache)
        {
            if (disposed) return;
            disposed = true;
            cache.Clear();
            drafts.Dispose();
        }
        try { lifetime.Cancel(); }
        finally { lifetime.Dispose(); }
    }

    // Sparse display edits. Never hold row containers, pages or database keys.
    internal sealed class Drafts : IDisposable
    {
        private readonly Dictionary<(int, int), string> changes = [];
        private int bytes;
        private bool disposed;

        public GridValue Resolve((int, int) key, GridValue original)
        {
            lock (changes) return changes.TryGetValue(key, out var draft) ? new(draft) : original;
        }

        public bool TrySet((int, int) key, GridValue original, string text)
        {
            if (original.Incomplete || text.Length > GridTsv.FieldLimit || text.Contains('\0'))
                return false;
            int size;
            try { size = GridTsv.Utf8.GetByteCount(text); }
            catch (EncoderFallbackException) { return false; }
            if (size > GridTsv.FieldLimit) return false;
            lock (changes) return !disposed && Store(key, original, text, size);
        }

        private bool Store((int, int) key, GridValue original, string text, int size)
        {
            changes.TryGetValue(key, out var previous);
            int retained = bytes - (previous is null ? 0 : Encoding.UTF8.GetByteCount(previous));
            if (text == original.Text)
            {
                changes.Remove(key);
                bytes = retained;
                return true;
            }
            if (retained + size > GridTsv.ByteLimit || (previous is null && changes.Count >= GridTsv.CellLimit))
                return false;
            changes[key] = text;
            bytes = retained + size;
            return true;
        }

        public void Dispose()
        {
            lock (changes)
            {
                disposed = true;
                changes.Clear();
                bytes = 0;
            }
        }
    }
}

public sealed class GridPage
{
    internal GridPage(int index, int columns, IReadOnlyList<GridRow> rows) =>
        (Index, Columns, Rows) = (index, columns, rows);

    public int Index { get; }
    public int Columns { get; }
    public IReadOnlyList<GridRow> Rows { get; }
}

public sealed class GridRow : INotifyPropertyChanged
{
    private readonly GridPages.Drafts drafts;
    private readonly GridValue[] values;

    internal GridRow(GridPages.Drafts drafts, int ordinal, GridValue[] values)
    {
        this.drafts = drafts;
        this.values = values;
        Ordinal = ordinal;
    }

    public int Ordinal { get; }
    public int Number => Ordinal + 1;
    public GridValue this[int column] => drafts.Resolve((Ordinal, column), values[column]);
    public event PropertyChangedEventHandler? PropertyChanged;

    public bool TryDraft(int column, string text)
    {
        if (!drafts.TrySet((Ordinal, column), values[column], text)) return false;
        PropertyChanged?.Invoke(this, new("Item[]"));
        return true;
    }
}

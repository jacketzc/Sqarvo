using Sqarvo.Core.Grid;

namespace GridTests;

internal sealed record Shape(int Rows, int Columns, bool Query)
{
    public string Id => Query ? "tabs.query.results.grid" : "data_page.grid";
    public string Name => Query ? "查询结果" : "数据网格";
    public string[] Headers => Enumerable.Range(1, Columns).Select(i => $"C{i}").ToArray();
}

internal static class Fixtures
{
    internal static readonly Shape[] Shapes =
    [
        new(1_000, 20, false), new(100_000, 30, true),
        new(1_000_000, 20, false), new(10_000, 200, true)
    ];

    public static GridPages Create(Shape shape) => new(shape.Rows, shape.Columns, (offset, count, token) =>
    {
        Check(count <= GridPages.MaxRows && offset + count <= shape.Rows, "bounded read");
        var data = new GridValue[count][];
        for (int i = 0; i < count; i++)
        {
            token.ThrowIfCancellationRequested();
            data[i] = new GridValue[shape.Columns];
            for (int c = 0; c < shape.Columns; c++) data[i][c] = new($"R{offset + i + 1}C{c + 1}");
        }
        return Task.FromResult(data);
    });

    internal static void Check(bool condition, string message)
    {
        if (!condition) throw new InvalidOperationException(message);
    }
}

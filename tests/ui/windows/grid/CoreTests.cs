using Sqarvo.Core.Grid;
using static GridTests.Fixtures;

namespace GridTests;

internal static class CoreTests
{
    public static async Task Run()
    {
        foreach (var shape in Shapes)
        {
            for (int pass = 0; pass < 3; pass++)
            {
                using var pages = Create(shape);
                var first = await pages.GetAsync(0);
                Check(first.Rows.Count == 500 && first.Rows[0][0].Text == "R1C1", "first");
                Check(GridTsv.Encode(first, [(0, 0), (1, 0), (0, 1), (1, 1)], out var rectangle)
                    == CopyStatus.Copied && rectangle == "R1C1\tR1C2\r\nR2C1\tR2C2", "UIA rectangle TSV");
                var rowStatus = GridTsv.Encode(first, Enumerable.Range(0, shape.Columns).Select(c => (0, c)),
                    out var row);
                Check(shape.Columns > GridTsv.ColumnLimit
                    ? rowStatus == CopyStatus.Limit && row == ""
                    : rowStatus == CopyStatus.Copied && row == string.Join('\t', shape.Headers.Select(h => "R1" + h)),
                    "UIA row TSV");
                var sparse = GridTsv.EncodeRows(first, [499, 0], out var sparseText);
                Check(shape.Columns > GridTsv.ColumnLimit
                    ? sparse == CopyStatus.Limit && sparseText == ""
                    : sparse == CopyStatus.Copied && sparseText == string.Join("\r\n", new[] { 1, 500 }
                        .Select(n => string.Join('\t', shape.Headers.Select(h => $"R{n}{h}")))),
                    "reverse selection across nonadjacent rows");
                Check(GridTsv.Encode(first, [(0, 0), (2, 0)], out _) == CopyStatus.InvalidSelection,
                    "cell gaps stay invalid");
                Check(first.Rows[0].TryDraft(0, "草稿🙂"), "draft");
                Check(ReferenceEquals(first, await pages.GetAsync(0)), "cache hit");
                for (int i = 1; i < Math.Min(pages.PageCount, 6); i++)
                {
                    var next = await pages.GetAsync(i);
                    Check(next.Rows[0].Number == 500 * i + 1 && pages.CachedCount <= GridPages.CacheLimit, "page");
                }
                var last = await pages.GetAsync(pages.PageCount - 1);
                Check(last.Rows[^1][shape.Columns - 1].Text == $"R{shape.Rows}C{shape.Columns}", "last");
                var again = await pages.GetAsync(0);
                Check(ReferenceEquals(first, again) == (pages.PageCount <= GridPages.CacheLimit), "eviction");
                Check(again.Rows[0][0].Text == "草稿🙂" && again.Rows[1][0].Text == "R2C1", "identity");
                Check(GridTsv.Encode(again, [(1, 1), (0, 0), (1, 0), (0, 1)], out var copy)
                    == CopyStatus.Copied && copy == "草稿🙂\tR1C2\r\nR2C1\tR2C2", "copy order");
                Check(GridTsv.Encode(again, [(0, 0), (1, 1)], out _) == CopyStatus.InvalidSelection, "holes");
                if (shape.Columns > GridTsv.ColumnLimit)
                    Check(GridTsv.Encode(again, [(0, 0), (0, 128)], out _) == CopyStatus.Limit, "column limit");
                pages.Dispose();
                Check(pages.CachedCount == 0 && !again.Rows[0].TryDraft(1, "stale"), "release");
                await Reject<ObjectDisposedException>(() => pages.GetAsync(0));
            }
            Console.WriteLine($"PASS {shape.Rows}x{shape.Columns} 3 cycles, first/last/cache/drafts/rectangle+row TSV/dispose");
        }
        await CopyBounds();
        await RowAndDraftBounds();
        await Lifetime();
        Console.WriteLine("PASS TSV escaping, resource limits, empty/partial pages, errors, single flight, cancellation");
    }

    private static async Task RowAndDraftBounds()
    {
        using var pages = new GridPages(3, 2, (_, _, _) => Task.FromResult<GridValue[][]>(
            [[new(null), new("a\tb")], [new("...", true), new("")], [new("third"), new("")]]));
        var page = await pages.GetAsync(0);
        Check(GridTsv.EncodeRows(page, [2, 0], out var text) == CopyStatus.Copied &&
            text == "\\N\t\"a\tb\"\r\nthird\t\"\"", "row quoting");
        Check(GridTsv.EncodeRows(page, [0, 1], out text) == CopyStatus.Incomplete && text == "", "partial row");
        foreach (int[] invalid in new int[][] { [], [2, 2], [-1], [3] })
            Check(GridTsv.EncodeRows(page, invalid, out text) == CopyStatus.InvalidSelection && text == "",
                "invalid row target");
        Check(GridTsv.Encode(page, [(0, 0), (0, 1), (2, 0), (2, 1)], out _) == CopyStatus.InvalidSelection,
            "full-width cell rectangle with hole");
        var row = page.Rows[2];
        string limit = new('x', GridTsv.FieldLimit);
        Check(!row.TryDraft(0, limit + "x") && row[0].Text == "third", "overlong edit preserves original");
        Check(row.TryDraft(0, limit) && !row.TryDraft(0, limit[..^1] + "中") && row[0].Text == limit,
            "UTF8 overflow preserves prior draft");
        using var many = Create(new Shape(500, 20, false));
        Check(GridTsv.EncodeRows(await many.GetAsync(0), Enumerable.Range(0, 205), out text) == CopyStatus.Limit &&
            text == "", "whole row cell limit");
        Console.WriteLine("PASS sparse rows, cell holes, row budgets and atomic over-limit edits");
    }

    private static async Task CopyBounds()
    {
        GridValue[] values = [new(null), new(@"\N"), new(""), new("NULL"), new("a\tb\r\n\""),
            new("... ", true), new("bad\0"), new("\ud800"), new(new string('中', 22000))];
        using var pages = new GridPages(1, values.Length, (_, _, _) => Task.FromResult<GridValue[][]>([values]));
        var page = await pages.GetAsync(0);
        Check(GridTsv.Encode(page, Enumerable.Range(0, 5).Select(c => (0, c)), out var text)
              == CopyStatus.Copied && text == "\\N\t\"\\N\"\t\"\"\tNULL\t\"a\tb\r\n\"\"\"", "quoting");
        Check(GridTsv.Encode(page, [(0, 5)], out text) == CopyStatus.Incomplete && text == "", "incomplete");
        Check(GridTsv.Encode(page, [(0, 6)], out _) == CopyStatus.InvalidText, "embedded null");
        Check(GridTsv.Encode(page, [(0, 7)], out _) == CopyStatus.InvalidText, "surrogate");
        Check(GridTsv.Encode(page, [(0, 8)], out _) == CopyStatus.Limit, "UTF8 field");
        Check(!page.Rows[0].TryDraft(5, "edit") && !page.Rows[0].TryDraft(1, values[8].Text!), "invalid edit");
        Check(!page.Rows[0].TryDraft(0, "\ud800") && page.Rows[0][0].Text == null, "invalid unicode draft");
        using var budget = new GridPages(17, 1, (_, count, _) =>
            Task.FromResult(Enumerable.Range(0, count).Select(_ => new GridValue[] { new("") }).ToArray()));
        var batch = await budget.GetAsync(0);
        string chunk = new('x', GridTsv.FieldLimit);
        foreach (var row in batch.Rows.Take(16)) Check(row.TryDraft(0, chunk), "within budget");
        Check(!batch.Rows[^1].TryDraft(0, "x"), "draft bytes");
        Check(GridTsv.Encode(batch, Enumerable.Range(0, 16).Select(r => (r, 0)), out text)
              == CopyStatus.Limit && text == "", "TSV bytes with separators");
        Check(batch.Rows[0].TryDraft(0, "") && batch.Rows[^1].TryDraft(0, "x"), "returned budget");
    }

    private static async Task Lifetime()
    {
        using var empty = new GridPages(0, 1, (_, _, _) => throw new InvalidOperationException());
        Check((await empty.GetAsync(0)).Rows.Count == 0, "empty");
        using var partial = Create(new Shape(501, 1, false));
        Check((await partial.GetAsync(1)).Rows.Single().Number == 501, "partial");
        await Reject<ArgumentOutOfRangeException>(() => partial.GetAsync(2));
        using var malformed = new GridPages(1, 1, (_, _, _) => Task.FromResult<GridValue[][]>([[]]));
        await Reject<InvalidDataException>(() => malformed.GetAsync(0));
        Check(malformed.CachedCount == 0, "invalid page");
        var wide = new GridValue(new string('x', GridPages.MaxPageBytes / 128 + 1));
        using var oversized = new GridPages(1, 64, (_, _, _) =>
            Task.FromResult(new[] { Enumerable.Repeat(wide, 64).ToArray() }));
        await Reject<InvalidDataException>(() => oversized.GetAsync(0));
        Check(oversized.CachedCount == 0, "oversize page");
        using var cancel = new CancellationTokenSource();
        using var retry = new GridPages(1, 1, (_, _, token) =>
        {
            cancel.Cancel();
            token.ThrowIfCancellationRequested();
            return Task.FromResult<GridValue[][]>([[new("retried")]]);
        });
        await Reject<OperationCanceledException>(() => retry.GetAsync(0, cancel.Token));
        Check(retry.CachedCount == 0 && (await retry.GetAsync(0)).Rows[0][0].Text == "retried", "retry");
        var entered = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var resume = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        using var slow = new GridPages(1, 1, async (_, _, _) =>
        {
            entered.SetResult();
            await resume.Task;
            return [[new("late")]];
        });
        var request = slow.GetAsync(0);
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(5));
        await Reject<InvalidOperationException>(() => slow.GetAsync(0));
        slow.Dispose();
        resume.SetResult();
        await Reject<OperationCanceledException>(() => request);
        Check(slow.CachedCount == 0, "late callback");
    }

    private static async Task Reject<T>(Func<Task> action) where T : Exception
    {
        try { await action(); }
        catch (T) { return; }
        throw new InvalidOperationException($"Expected {typeof(T).Name}");
    }
}

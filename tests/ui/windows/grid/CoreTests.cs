using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Sqarvo.Core.Grid;
using Sqarvo.Desktop.Controls.Grid;
using static GridTests.Fixtures;

namespace GridTests;

internal static class CoreTests
{
    private static Decorator Bind(ResultGrid grid, GridPage page)
    {
        Check(grid.ShowPage(page), "bind special values");
        var viewport = new Size(1600, 300);
        var host = new Decorator { Child = grid };
        host.Measure(viewport);
        host.Arrange(new Rect(viewport));
        grid.UpdateLayout();
        return host;
    }

    /// <summary>data_page.grid.cell, data_page.editor, tabs.query.results.grid. STA without a window.</summary>
    public static void CellContent(Application app)
    {
        GridValue[] values = [new(null), new(""), new("NULL"), new("\"\""), new("001.00"), new("", true), new(null)];
        using var pages = new GridPages(1, values.Length, (_, _, _) => Task.FromResult<GridValue[][]>([values]));
        var page = pages.GetAsync(0).WaitAsync(TimeSpan.FromSeconds(5)).GetAwaiter().GetResult();
        var row = page.Rows[0];
        string? copied = null;
        var shape = new Shape(1, values.Length, false);
        using var grid = new ResultGrid(shape.Id, shape.Name, shape.Headers, "(null)", text => copied = text);
        var host = Bind(grid, page);
        string Label(int c) => (grid.Columns[c].GetCellContent(row) as TextBlock)?.Text
            ?? throw new InvalidOperationException($"missing cell {c}, {grid.ItemContainerGenerator.Status}");
        Check(Label(0) == "(null)" && Label(1) == "\"\"" && Label(2) == "NULL" &&
            Label(3) == "\"\"" && Label(4) == "001.00", "NULL, empty and literal cell labels");
        string Help(int c) => AutomationProperties.GetHelpText(grid.Columns[c].GetCellContent(row));
        string LiteralTip() => ((string)host.FindResource("data_page.value_text_tip"))
            .Replace("{type_name}", (string)host.FindResource("data_page.value_type_missing"))
            .Replace("{chars}", "4");
        string chineseTip = LiteralTip();
        Check(Help(2) == chineseTip && Equals(grid.Columns[2].GetCellContent(row).ToolTip, chineseTip),
            "literal NULL has localized text help and tooltip without inferred type");
        Check(Help(0) == (string)app.FindResource("data_page.value_null_tip") &&
            Help(1) == (string)app.FindResource("data_page.value_empty_text_tip") &&
            Help(2) != Help(0) && Help(3) != Help(1), "accessible value distinctions");
        Check(Label(5) == "" && Help(5) == (string)app.FindResource("data_page.cell_truncated_tip"),
            "truncated prefix is not a known empty string");
        foreach (var column in grid.Columns.Take(5))
            grid.SelectedCells.Add(new DataGridCellInfo(row, column));
        Check(grid.CopySelection() == CopyStatus.Copied && copied == "\\N\t\"\"\tNULL\t\"\"\"\"\"\"\t001.00",
            "copy uses original values");
        grid.SelectedCells.Clear();
        grid.IsReadOnly = false;
        grid.CurrentCell = new DataGridCellInfo(row, grid.Columns[5]);
        Check(!grid.BeginEdit(), "truncated cell stays read-only");
        TextBox Edit(int c)
        {
            grid.CurrentCell = new DataGridCellInfo(row, grid.Columns[c]);
            Check(grid.BeginEdit(), "begin special value edit");
            grid.UpdateLayout();
            return (TextBox)grid.Columns[c].GetCellContent(row);
        }
        grid.CurrentCell = new DataGridCellInfo(row, grid.Columns[4]);
        grid.SelectedCells.Add(grid.CurrentCell);
        var editor = Edit(4);
        Check(editor.Text == "001.00", "numeric-looking text retains original spelling");
        editor.Text = "输入中";
        string previous = Help(0);
        // Detached trees have no Window to propagate application resource invalidation.
        var catalogs = host.Resources.MergedDictionaries;
        catalogs.Add(new ResourceDictionary { Source = new Uri("Generated/Resources.large.xaml", UriKind.Relative) });
        catalogs.Add(new ResourceDictionary { Source = new Uri("Generated/Strings.en.xaml", UriKind.Relative) });
        grid.UpdateLayout();
        var selected = grid.SelectedCells.Single();
        Check(selected.Item == row && selected.Column == grid.Columns[4] &&
            grid.CurrentCell.Item == row && grid.CurrentCell.Column == selected.Column, "catalog switch keeps selection");
        Check(grid.Columns[4].GetCellContent(row) == editor && editor.Text == "输入中", "catalog switch keeps input");
        Check(Help(0) != previous && Help(0) == (string)host.FindResource("data_page.value_null_tip"),
            "catalog switch refreshes accessible help");
        string englishTip = LiteralTip();
        Check(chineseTip != englishTip && Help(2) == englishTip &&
            Equals(grid.Columns[2].GetCellContent(row).ToolTip, englishTip),
            "catalog switch refreshes literal NULL help and tooltip");
        Check(grid.CancelEdit(DataGridEditingUnit.Row) && row[4].Text == "001.00", "cancel restores raw value");
        Check(Edit(1).Text == "" && grid.CommitEdit(DataGridEditingUnit.Row, true) && row[1].Text == "",
            "empty editor has no display quotes");
        void ClearNull()
        {
            var input = Edit(0);
            Check(input.Text == "", "NULL editor starts blank");
            input.SelectedText = "x";
            input.SelectAll();
            input.SelectedText = "";
            Check(input.Text == "", "explicitly cleared editor");
        }
        void CheckCopy(string expected)
        {
            grid.SelectedCells.Clear();
            grid.SelectedCells.Add(new DataGridCellInfo(row, grid.Columns[0]));
            copied = null;
            Check(grid.CopySelection() == CopyStatus.Copied && copied == expected, $"first cell TSV {expected}");
        }
        ClearNull();
        Check(grid.CancelEdit(DataGridEditingUnit.Row) && row[0].Text == null,
            "cancel after clearing preserves SQL NULL");
        grid.UpdateLayout();
        Check(Label(0) == "(null)", "cancel restores NULL label");
        CheckCopy(@"\N");
        Check(Edit(0).Text == "" && grid.CommitEdit(DataGridEditingUnit.Row, true) && row[0].Text == null,
            "untouched SQL NULL stays null");
        CheckCopy(@"\N");
        var undo = Edit(0);
        undo.SelectedText = "x";
        Check(undo.Undo() && undo.Text == "" && undo.Redo() && undo.Text == "x",
            "redo restores input after undo to SQL NULL");
        Check(undo.Undo() && undo.Text == "" && grid.CommitEdit(DataGridEditingUnit.Row, true) &&
            row[0].Text == null, "undo back to original preserves SQL NULL");
        ClearNull();
        Check(grid.CommitEdit(DataGridEditingUnit.Row, true) && row[0].Text == "",
            "clearing SQL NULL stages an empty string");
        grid.UpdateLayout();
        Check(Label(0) == "\"\"" && Help(0) == Help(1), "empty draft label and help");
        CheckCopy("\"\"");
        Edit(6).Text = "(null)";
        Check(grid.CommitEdit(DataGridEditingUnit.Row, true) && row[6].Text == "(null)",
            "literal null label remains editable text");
        Check(row.TryDraft(2, "") && Label(2) == "\"\"" && Help(2) == Help(1) &&
            row.TryDraft(2, "NULL") && Label(2) == "NULL" && Help(2) == englishTip,
            "draft and revert update the bound label");
        Console.WriteLine("PASS windowless grid labels, localized NULL help, catalog switch, cancel/unchanged/clear, drafts and copy");
        NullUndoHistory();
    }

    /// <summary>data_page.editor, data_page.grid.cell, tabs.query.results.grid. Native bounded undo without a window.</summary>
    private static void NullUndoHistory()
    {
        var shape = new Shape(4, 1, true);
        using var pages = new GridPages(shape.Rows, 1, (_, count, _) => Task.FromResult(
            Enumerable.Range(0, count).Select(_ => new GridValue[] { new(null) }).ToArray()));
        var page = pages.GetAsync(0).WaitAsync(TimeSpan.FromSeconds(5)).GetAwaiter().GetResult();
        string? copied = null;
        using var grid = new ResultGrid(shape.Id, shape.Name, shape.Headers, "NULL", text => copied = text);
        Bind(grid, page);
        grid.IsReadOnly = false;
        var column = grid.Columns[0];

        void Verify(int index, bool clear, int inserts, int undos, string? expected)
        {
            var row = page.Rows[index];
            string scenario = $"clear={clear}, inserts={inserts}, undos={undos}";
            grid.SelectedCells.Clear();
            grid.CurrentCell = new DataGridCellInfo(row, column);
            grid.SelectedCells.Add(grid.CurrentCell);
            Check(grid.BeginEdit(), $"begin NULL edit: {scenario}");
            grid.UpdateLayout();
            var input = (TextBox)column.GetCellContent(row);
            if (clear)
            {
                input.SelectedText = "x";
                input.SelectAll();
                input.SelectedText = "";
            }
            for (int i = 0; i < inserts; i++)
            {
                input.CaretIndex = input.Text.Length;
                input.SelectedText = "y";
            }
            Check(input.Text.Length == inserts, $"independent inserts: {scenario}");
            for (int i = 0; i < undos; i++) Check(input.Undo(), $"undo {i + 1}: {scenario}");
            // Input and clear occupy two units. Only the 99-undo case retains
            // the clear itself, even though both 99 and 100 must commit empty.
            int retained = Math.Min(100, inserts + (clear ? 2 : 0));
            Check(input.Text == "" && input.CanUndo == (undos < retained), $"bounded native history: {scenario}");
            Check(grid.CommitEdit(DataGridEditingUnit.Row, true) && row[0].Text == expected,
                $"committed value after undo: {scenario}");
            copied = null;
            Check(grid.CopySelection() == CopyStatus.Copied && copied == (expected is null ? @"\N" : "\"\""),
                $"copied value after undo: {scenario}");
        }

        Verify(0, false, 100, 100, null);
        Verify(1, true, 98, 100, null);
        Verify(2, true, 99, 99, "");
        Verify(3, true, 100, 100, "");
        Console.WriteLine("PASS bounded undo at 98/99/100 inserts, SQL NULL vs explicit empty drafts and TSV");
    }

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

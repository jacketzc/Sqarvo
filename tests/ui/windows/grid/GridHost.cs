using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Threading;
using Sqarvo.Core.Grid;
using Sqarvo.Desktop.Controls.Grid;
using static GridTests.Fixtures;

namespace GridTests;

/// <summary>Test-only WPF fixture. Only an explicit manual run enables system copy.</summary>
internal sealed class GridHost : Window
{
    private readonly Shape shape;
    private readonly DockPanel panel = new();
    private readonly TextBlock state = new(), capture = new();
    private readonly Button exercise = new() { Content = "Exercise" };
    private readonly Button turn = new() { Content = "Turn page" };
    private int pageIndex;
    private string? copied;
    private GridPages pages;
    private ResultGrid grid;

    private readonly bool manual;
    public GridHost(Shape shape, bool manual, bool wheelOnly)
    {
        this.manual = manual;
        this.shape = shape;
        Title = manual ? $"Sqarvo · {shape.Rows} × {shape.Columns} · Ctrl+C 复制到系统剪贴板" : "Grid fixture";
        if (manual) exercise.Visibility = Visibility.Collapsed;
        WindowStartupLocation = WindowStartupLocation.CenterScreen;
        Width = Math.Min(900, SystemParameters.WorkArea.Width);
        Height = Math.Min(600, SystemParameters.WorkArea.Height);
        Content = panel;
        AutomationProperties.SetAutomationId(exercise, "exercise");
        AutomationProperties.SetAutomationId(turn, "grid.turn");
        AutomationProperties.SetAutomationId(state, "grid.state");
        AutomationProperties.SetAutomationId(capture, "grid.capture");
        Mark(state, "loading");
        Mark(capture, "idle");
        foreach (var control in new FrameworkElement[] { exercise, turn, state, capture })
        {
            DockPanel.SetDock(control, Dock.Top);
            panel.Children.Add(control);
        }
        pages = Create(shape);
        grid = Mount();
        Loaded += async (_, _) => await Run(async () =>
        {
            Check(grid.ShowPage(await pages.GetAsync(0)), "bind");
            await Idle();
            Mark(state, "ready");
            if (wheelOnly)
            {
                var viewer = Descendants<ScrollViewer>(grid).Single(v => v.TemplatedParent == grid);
                await HorizontalWheel(viewer);
                Console.WriteLine("PASS native horizontal wheel and Shift+wheel");
                Close();
            }
        });
        exercise.Click += async (_, _) => await Run(Exercise);
        turn.Click += async (_, _) => await Run(async () =>
        {
            turn.Focus();
            pageIndex = 1 - pageIndex;
            Check(grid.ShowPage(await pages.GetAsync(pageIndex)), "switch anchor page");
            await Idle();
            Check(grid.SelectedItems.Count == 0 && grid.SelectedCells.Count == 0, "stale page selection");
            Mark(state, $"page {pageIndex}");
        });
        Closed += (_, _) => Release();
    }

    private ResultGrid Mount()
    {
        var view = new ResultGrid(shape.Id, shape.Name, shape.Headers, "NULL",
            manual ? null : text => copied = text);
        view.GotMouseCapture += (_, _) => Mark(capture, Mouse.Captured == view ? "captured" : "child capture");
        view.LostMouseCapture += (_, _) => Mark(capture, Mouse.Captured == null ? "released" : "transferred");
        int[] RowNumbers() => view.SelectedItems.Cast<GridRow>().Select(r => r.Number).Order().ToArray();
        view.SelectionChanged += (_, _) =>
        {
            if (turn.IsEnabled && view.SelectedItems.Count != 0)
                Mark(state, "rows " + string.Join(",", RowNumbers()));
        };
        view.CopyCompleted += status =>
        {
            if (manual)
            {
                Mark(state, status.ToString());
                return;
            }
            if (status != CopyStatus.Copied && copied != null)
            {
                Mark(state, "unexpected sink write");
                return;
            }
            if (view.SelectedItems.Count > 0)
            {
                var rows = RowNumbers();
                string expected = string.Join("\r\n", rows.Select(n =>
                    string.Join('\t', shape.Headers.Select(h => $"R{n}{h}"))));
                bool valid = view.SelectedCells.Count == rows.Length * shape.Columns &&
                    (shape.Columns > GridTsv.ColumnLimit
                        ? status == CopyStatus.Limit && copied == null
                        : status == CopyStatus.Copied && copied == expected);
                Mark(state, $"{(valid ? "verified" : "invalid")} {status} {string.Join(",", rows)}");
                return;
            }
            if (status == CopyStatus.Copied && copied == "R3C2")
            {
                Mark(state, "copied R3C2");
                return;
            }
            Mark(state, status != CopyStatus.Copied ? status.ToString() :
                copied == "R1C1\tR1C2\r\nR2C1\tR2C2" ? "copied" : "different TSV");
        };
        view.CurrentCellChanged += (_, _) =>
        {
            var cell = view.CurrentCell;
            if (cell.Item is GridRow row && cell.Column != null)
                Console.Error.WriteLine($"current=({row.Ordinal},{cell.Column.DisplayIndex})");
        };
        view.SelectedCellsChanged += (_, _) =>
        {
            copied = null;
            Console.Error.WriteLine($"selected={view.SelectedCells.Count} focusWithin={view.IsKeyboardFocusWithin}");
        };
        panel.Children.Add(view);
        return view;
    }

    private static void Mark(TextBlock block, string id)
    {
        block.Text = id;
        AutomationProperties.SetName(block, id);
        Console.Error.WriteLine($"{AutomationProperties.GetAutomationId(block)}={id}");
    }

    private static async Task Run(Func<Task> action)
    {
        try { await action(); }
        catch (Exception ex)
        {
            Console.Error.WriteLine($"{ex.GetType().Name} {ex.Message}");
            Application.Current.Shutdown(1);
        }
    }

    private void Release()
    {
        panel.Children.Remove(grid);
        grid.Dispose();
        pages.Dispose();
        Check(grid.Items.Count == 0 && pages.CachedCount == 0 && !grid.IsMouseCaptured, "release");
    }

    private async Task Exercise()
    {
        exercise.IsEnabled = false;
        turn.IsEnabled = false;
        var page = await pages.GetAsync(0);
        Mark(state, "scroll");
        var viewer = Descendants<ScrollViewer>(grid).FirstOrDefault(v => v.TemplatedParent == grid)
            ?? throw new InvalidOperationException("grid ScrollViewer not realized");
        Check(grid.SelectedCells.Count == 4, "retained selection");
        var current = grid.CurrentCell;
        Check(page.Rows[0].TryDraft(0, "draft"), "draft");
        var containers = Descendants<DataGridRow>(grid).ToDictionary(row => row, row => row.Item);
        bool recycled = false;
        for (int i = 0; i <= 12; i++)
        {
            viewer.ScrollToVerticalOffset(viewer.ScrollableHeight * i / 12);
            viewer.ScrollToHorizontalOffset(viewer.ScrollableWidth * i / 12);
            await Idle();
            var rows = Descendants<DataGridRow>(grid).ToArray();
            var cells = Descendants<DataGridCell>(grid).ToArray();
            Check(rows.Length > 0 && rows.Length < page.Rows.Count &&
                cells.Length > 0 && cells.Length < rows.Length * shape.Columns, "bounded realization");
            recycled |= rows.Any(r => containers.TryGetValue(r, out var old) && r.Item != old);
        }
        Check(recycled && viewer.VerticalOffset > 0 && viewer.HorizontalOffset > 0, "recycling");
        CheckVisible(page.Rows[^1], grid.Columns[^1]);
        viewer.ScrollToHome();
        await Idle();
        Check(grid.CurrentCell == current && grid.SelectedCells.Count == 4, "stable cell and selection");
        CheckVisible(page.Rows[0], grid.Columns[0]);
        Mark(state, "wheel");
        await HorizontalWheel(viewer);
        Mark(state, "row copy");
        copied = null;
        grid.SelectedCells.Clear();
        grid.SelectedItems.Add(page.Rows[0]);
        Check(grid.SelectedCells.Count == shape.Columns, "entire first row selected");
        Check(grid.CopySelection() == (shape.Columns > GridTsv.ColumnLimit ? CopyStatus.Limit : CopyStatus.Copied),
            "row selection");
        if (shape.Columns <= GridTsv.ColumnLimit)
            Check(copied == string.Join('\t', shape.Headers.Select((h, c) => c == 0 ? "draft" : "R1" + h)), "row TSV");
        else
            Check(copied == null, "over-budget row must not write to sink");

        grid.SelectedCells.Clear();
        Mark(state, "edit");
        grid.CurrentCell = new DataGridCellInfo(page.Rows[0], grid.Columns[0]);
        if (!grid.SelectedCells.Contains(grid.CurrentCell)) grid.SelectedCells.Add(grid.CurrentCell);
        Check(!grid.BeginEdit(), "read-only default");
        grid.IsReadOnly = false;
        Check(grid.BeginEdit(), "editable cell");
        await Idle();
        Descendants<TextBox>(grid).Single().Text = "cancel";
        Check(grid.CancelEdit(DataGridEditingUnit.Cell) && page.Rows[0][0].Text == "draft", "cancel edit");
        Mark(state, "reject oversized edit");
        int rejected = 0;
        grid.DraftRejected += () => rejected++;
        foreach (string input in new[] { new string('x', GridTsv.FieldLimit + 1), new string('中', 22000) })
        {
            Check(grid.BeginEdit(), "begin oversized edit");
            await Idle();
            var editor = Descendants<TextBox>(grid).Single();
            Check(editor.MaxLength == 0, "no WPF prefix truncation");
            editor.SelectAll();
            editor.SelectedText = input;
            int before = rejected;
            Check(editor.Text == input && !grid.CommitEdit(DataGridEditingUnit.Cell, true) &&
                rejected == before + 1 && page.Rows[0][0].Text == "draft", "atomic edit rejection");
            Check(grid.CancelEdit(DataGridEditingUnit.Cell), "cancel rejected edit");
        }
        Check(grid.BeginEdit(), "reopen editor");
        await Idle();
        Descendants<TextBox>(grid).Single().Text = "retained";
        Check(grid.CommitEdit(DataGridEditingUnit.Row, true) && page.Rows[0][0].Text == "retained", "stage edit");
        grid.IsReadOnly = true;

        Mark(state, "paging");
        for (int index = 1; index < Math.Min(5, pages.PageCount); index++)
        {
            Check(grid.ShowPage(await pages.GetAsync(index)), "navigate");
            await Idle();
            Check(grid.SelectedCells.Count == 0 && pages.CachedCount <= GridPages.CacheLimit, "page reset");
        }
        var back = await pages.GetAsync(0);
        Check(grid.ShowPage(back) && back.Rows[0][0].Text == "retained", "restore draft");
        await Idle();
        Mark(state, "recreate");
        for (int i = 0; i < 2; i++)
        {
            Release();
            pages = Create(shape);
            grid = Mount();
            var last = await pages.GetAsync(pages.PageCount - 1);
            Check(grid.ShowPage(last) && last.Rows[^1].Number == shape.Rows, "recreate");
            await Idle();
            CheckVisible(last.Rows[0], grid.Columns[0]);
        }
        Mark(state, "finished");
    }

    private void CheckVisible(GridRow row, DataGridColumn column)
    {
        Check(Descendants<DataGridColumnHeader>(grid).Any(h => h.Column == column && Equals(h.Content, column.Header)),
            "header follows");
        var cell = Descendants<DataGridCell>(grid).FirstOrDefault(c => c.Column == column && c.DataContext == row)
            ?? throw new InvalidOperationException($"missing cell ({row.Ordinal},{column.DisplayIndex})");
        Check(((TextBlock)cell.Content).Text == row[column.DisplayIndex].Text, "cell rebind");
    }

    private async Task HorizontalWheel(ScrollViewer viewer)
    {
        var hwnd = new WindowInteropHelper(this).Handle;
        var focus = Keyboard.FocusedElement;
        double vertical = viewer.VerticalOffset;
        const int mouseWheel = 0x020A, mouseHWheel = 0x020E, shift = 0x0004;
        async Task Wheel(FrameworkElement hit, short delta, int count, double expected,
            int message = mouseHWheel, int modifiers = 0)
        {
            var p = hit.PointToScreen(new Point(hit.ActualWidth / 2, hit.ActualHeight / 2));
            for (int i = 0; i < count; i++)
                SendMessageW(hwnd, message, (delta << 16) | modifiers, ((int)p.Y << 16) | ((int)p.X & 0xffff));
            await Idle();
            Check(Math.Abs(viewer.HorizontalOffset - expected) < 0.01 &&
                viewer.VerticalOffset == vertical && Keyboard.FocusedElement == focus,
                $"wheel {message:X} modifiers={modifiers} delta={delta}: expected x={expected}, got {viewer.HorizontalOffset}");
        }
        await Wheel(exercise, 120, 1, 0);
        await Wheel(grid, -120, 1, 0);
        await Wheel(grid, 1, 12, 12);
        await Wheel(grid, -2, 3, 6);
        int steps = (int)Math.Ceiling(viewer.ScrollableWidth / short.MaxValue);
        await Wheel(grid, short.MaxValue, steps, viewer.ScrollableWidth);
        CheckVisible((GridRow)grid.Items[0], grid.Columns[^1]);
        await Wheel(grid, 120, 1, viewer.ScrollableWidth);
        await Wheel(grid, short.MinValue, steps, 0);
        await Wheel(exercise, -120, 1, 0, mouseWheel, shift);
        await Wheel(grid, -120, 1, 120, mouseWheel, shift);
        await Wheel(grid, 1, 12, 108, mouseWheel, shift);
        await Wheel(grid, 120, 1, 0, mouseWheel, shift);
        await Wheel(grid, 120, 1, 0, mouseWheel, shift);
        await Wheel(grid, short.MinValue, steps, viewer.ScrollableWidth, mouseWheel, shift);
        await Wheel(grid, -120, 1, viewer.ScrollableWidth, mouseWheel, shift);
        await Wheel(grid, short.MaxValue, steps, 0, mouseWheel, shift);
        // Exercise WPF's ordinary wheel route on a realized cell without moving the system pointer.
        var cell = Descendants<DataGridCell>(grid).First(c => c.IsVisible);
        cell.RaiseEvent(new MouseWheelEventArgs(Mouse.PrimaryDevice, Environment.TickCount, -120)
            { RoutedEvent = Mouse.MouseWheelEvent });
        await Idle();
        Check(viewer.VerticalOffset > vertical && viewer.HorizontalOffset == 0, "plain wheel scrolls rows");
        viewer.ScrollToVerticalOffset(vertical);
        await Idle();
    }

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern nint SendMessageW(nint hwnd, int message, nint wParam, nint lParam);

    private static async Task Idle() => await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);

    private static IEnumerable<T> Descendants<T>(DependencyObject parent)
    {
        for (int i = 0; i < VisualTreeHelper.GetChildrenCount(parent); i++)
        {
            var child = VisualTreeHelper.GetChild(parent, i);
            if (child is T match) yield return match;
            foreach (var item in Descendants<T>(child)) yield return item;
        }
    }
}

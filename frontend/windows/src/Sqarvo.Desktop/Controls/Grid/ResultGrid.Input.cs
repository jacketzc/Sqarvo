using System.Globalization;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;

namespace Sqarvo.Desktop.Controls.Grid;

internal readonly record struct HorizontalWheel(int Delta, bool Shifted)
{
    internal static HorizontalWheel? Decode(int message, nint wParam)
    {
        const int MouseWheel = 0x020A, MouseHWheel = 0x020E;
        const int Shift = 0x0004, Control = 0x0008;
        bool shifted = message == MouseWheel && (wParam & (Shift | Control)) == Shift;
        if (message != MouseHWheel && !shifted) return null;
        int delta = unchecked((short)(wParam >> 16));
        return new HorizontalWheel(shifted ? -delta : delta, shifted);
    }

    internal (double Offset, bool Handled) Move(double from, double limit)
    {
        double next = Math.Clamp(from + Delta, 0, limit);
        // A shifted wheel must not fall through to vertical scrolling at either limit.
        return (next, Shifted || next != from);
    }
}

public sealed partial class ResultGrid
{
    private HwndSource? source;
    private Window? window;
    private ScrollViewer? pending;
    private double target;
    private DataGridColumn? resizing;
    private double startX, startWidth;
    private bool startingSelection;

    private void Attach(object sender, RoutedEventArgs e)
    {
        Disconnect();
        if (PresentationSource.FromVisual(this) is not HwndSource { RootVisual: Window owner } host) return;
        window = owner;
        source = host;
        window.Deactivated += Deactivated;
        source.AddHook(Wheel);
        AddHandler(ScrollViewer.ScrollChangedEvent, new ScrollChangedEventHandler(Scrolled));
    }

    private void Detach(object sender, RoutedEventArgs e) => Disconnect();

    private void Disconnect()
    {
        FinishSelectionStart();
        EndResize();
        if (window != null) window.Deactivated -= Deactivated;
        if (source is { IsDisposed: false }) source.RemoveHook(Wheel);
        RemoveHandler(ScrollViewer.ScrollChangedEvent, new ScrollChangedEventHandler(Scrolled));
        window = null;
        source = null;
        pending = null;
    }

    private static DependencyObject? ParentOf(DependencyObject node) =>
        node is ContentElement content
            ? ContentOperations.GetParent(content) ?? (content as FrameworkContentElement)?.Parent
            : VisualTreeHelper.GetParent(node);

    // Hit-test from the window so overlays and nested grids cannot scroll the grid behind them.
    private ScrollViewer? ViewerAt(Point screen)
    {
        if (window == null) return null;
        var node = window.InputHitTest(window.PointFromScreen(screen)) as DependencyObject;
        ScrollViewer? viewer = null;
        for (; node != null; node = ParentOf(node))
        {
            if (node is DataGrid grid) return grid == this ? viewer : null;
            if (node is ScrollViewer scroll && scroll.TemplatedParent == this) viewer = scroll;
        }
        return null;
    }

    private nint Wheel(nint hwnd, int message, nint wParam, nint lParam, ref bool handled)
    {
        if (handled || HorizontalWheel.Decode(message, wParam) is not { } wheel ||
            !IsVisible || !IsEnabled || resizing != null ||
            source is not { IsDisposed: false } || hwnd != source.Handle) return 0;
        var point = new Point(unchecked((short)lParam), unchecked((short)(lParam >> 16)));
        if (ViewerAt(point) is not { } viewer) return 0;
        // WPF queues ScrollTo commands. Preserve small deltas and reversals before layout catches up.
        double from = pending == viewer ? target : viewer.HorizontalOffset;
        (double next, handled) = wheel.Move(from, viewer.ScrollableWidth);
        if (next == from) return 0;
        target = next;
        pending = viewer;
        viewer.ScrollToHorizontalOffset(next);
        return 0;
    }

    private void Scrolled(object sender, ScrollChangedEventArgs e)
    {
        if (e.OriginalSource == pending && (e.HorizontalChange != 0 || e.ExtentWidthChange != 0 ||
            e.ViewportWidthChange != 0)) pending = null;
    }

    // Accept either side of a shared edge, even when the theme's Thumb misses the pointer.
    // Capture the grid, not a virtualized header. Track displacement in grid coordinates.
    private DataGridColumn? Edge(MouseEventArgs e)
    {
        if (!CanUserResizeColumns) return null;
        for (var node = e.OriginalSource as DependencyObject; node != null && node != this; node = ParentOf(node))
        {
            if (node is not DataGridColumnHeader header || header.Column is not { } column) continue;
            double x = e.GetPosition(header).X, hit = Metric("table_grid_resize_hit");
            if (x <= hit && column.DisplayIndex > 0) column = ColumnFromDisplayIndex(column.DisplayIndex - 1);
            else if (header.ActualWidth - x > hit) return null;
            return column.CanUserResize ? column : null;
        }
        return null;
    }

    protected override void OnPreviewMouseLeftButtonDown(MouseButtonEventArgs e)
    {
        if (!e.Handled && Edge(e) is { } column)
        {
            if (e.ClickCount == 2)
            {
                Fit(column);
                e.Handled = true;
            }
            else if (CaptureMouse())
            {
                resizing = column;
                startWidth = column.ActualWidth;
                startX = e.GetPosition(this).X;
                e.Handled = true;
            }
        }
        if (e.Handled) return;
        // WPF retains its old (now index -1) anchor across an ItemsSource reset.
        // Let the native cell or row header establish a new one before allowing
        // extension. Do not synthesize a click or modify the keyboard state.
        if (CanSelectMultipleItems && SelectedCells.Count == 0 && SelectedItems.Count == 0 &&
            Keyboard.Modifiers.HasFlag(ModifierKeys.Shift) && e.OriginalSource is DependencyObject source &&
            ContainerFromElement(this, source) is DataGridRow)
        {
            startingSelection = true;
            CanSelectMultipleItems = false;
        }
        base.OnPreviewMouseLeftButtonDown(e);
    }

    protected override void OnSelectedCellsChanged(SelectedCellsChangedEventArgs e)
    {
        FinishSelectionStart();
        base.OnSelectedCellsChanged(e);
    }

    private void FinishSelectionStart()
    {
        if (!startingSelection) return;
        startingSelection = false;
        CanSelectMultipleItems = SelectionMode == DataGridSelectionMode.Extended;
    }

    protected override void OnPreviewMouseMove(MouseEventArgs e)
    {
        if (resizing == null) { base.OnPreviewMouseMove(e); return; }
        if (e.LeftButton == MouseButtonState.Released) EndResize();
        else ResizeTo(e.GetPosition(this).X);
        e.Handled = true;
    }

    protected override void OnPreviewMouseLeftButtonUp(MouseButtonEventArgs e)
    {
        if (resizing == null) { base.OnPreviewMouseLeftButtonUp(e); return; }
        ResizeTo(e.GetPosition(this).X);
        EndResize();
        e.Handled = true;
    }

    private void ResizeTo(double x)
    {
        if (resizing is { } column)
            column.Width = new DataGridLength(Math.Clamp(startWidth + x - startX, column.MinWidth, column.MaxWidth));
    }

    private void Deactivated(object? sender, EventArgs e)
    {
        FinishSelectionStart();
        EndResize();
    }

    protected override void OnLostMouseCapture(MouseEventArgs e)
    {
        if (e.OriginalSource == this) resizing = null;
        base.OnLostMouseCapture(e);
    }

    private void EndResize()
    {
        if (resizing == null) return;
        resizing = null;
        if (IsMouseCaptured) ReleaseMouseCapture();
    }

    private void Fit(DataGridColumn column)
    {
        double padding = 2 * (Metric("table_grid_cell_padding") + Metric("table_grid_line"));
        double max = Metric("table_grid_column_max");
        var face = new Typeface(FontFamily, FontStyle, FontWeight, FontStretch);
        var title = new Typeface(FontFamily, FontStyle, Weight("font_weight_title"), FontStretch);
        var italic = new Typeface(FontFamily, FontStyles.Italic, FontWeight, FontStretch);
        var dpi = VisualTreeHelper.GetDpi(this);
        double Measure(string text, Typeface typeface) => text.Length > 1024 ? max :
            new FormattedText(text, CultureInfo.CurrentCulture, FlowDirection, typeface, FontSize,
                Foreground, dpi.PixelsPerDip).WidthIncludingTrailingWhitespace + padding;
        double width = Measure((string)column.Header, title);
        if (page != null)
        {
            foreach (var row in page.Rows)
            {
                if (width >= max) break;
                var value = row[column.DisplayIndex];
                width = Math.Max(width, Measure(DisplayText(value), value.Text == null ? italic : face));
            }
        }
        column.Width = new DataGridLength(Math.Clamp(Math.Ceiling(width), column.MinWidth, max));
    }
}

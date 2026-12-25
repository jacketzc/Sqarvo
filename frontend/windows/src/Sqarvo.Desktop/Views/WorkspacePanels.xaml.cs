using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using Sqarvo.Core.Layout;

namespace Sqarvo.Desktop.Views;

public partial class WorkspacePanels : UserControl
{
    private readonly PanelLayout layout = new();
    private PanelFrame frame;
    private double scale = 1;
    internal event Action<PanelFrame, bool>? Arranged;
    internal bool InspectorVisible => frame.Inspector > 0;

    public WorkspacePanels() => InitializeComponent();

    private double Metric(string key) => (double)FindResource(key);
    private PanelRange Range(string name) =>
        new(Metric(name + "_min"), Metric(name + "_width"), Metric(name + "_max"));

    private PanelMetrics Metrics => new(Metric("workspace_target_width"), Metric("panel_handle"),
        Metric("panel_recovery"), Range("sidebar"), Range("inspector"));

    private void Reflow(object sender, SizeChangedEventArgs e) => Refresh();

    internal PanelPreferences Preferences => layout.Capture(scale);

    internal void Restore(PanelPreferences preferences)
    {
        scale = Metric("scale");
        layout.Restore(preferences, scale);
        Refresh();
    }

    internal void Refresh()
    {
        var next = Metric("scale");
        if (next != scale) layout.ChangeDensity(scale, next);
        scale = next;
        Apply(layout.Arrange(Panels.ActualWidth, Metrics));
    }

    internal void Toggle(Side side)
    {
        layout.Toggle(side, frame);
        Refresh();
    }

    internal void ToggleFocus()
    {
        layout.Focus = !layout.Focus;
        Refresh();
    }

    internal void Reset()
    {
        layout.Reset();
        Refresh();
    }

    private void Apply(PanelFrame next)
    {
        frame = next;
        LeftPane.Width = new(next.Navigation);
        RightPane.Width = new(next.Inspector);
        double handle = Metrics.Handle;
        LeftHandle.Width = new(next.Navigation > 0 ? handle : 0);
        RightHandle.Width = new(next.Inspector > 0 ? handle : 0);
        Navigation.Visibility = NavigationSplitter.Visibility =
            next.Navigation > 0 ? Visibility.Visible : Visibility.Collapsed;
        Inspector.Visibility = InspectorSplitter.Visibility =
            next.Inspector > 0 ? Visibility.Visible : Visibility.Collapsed;
        Arranged?.Invoke(next, layout.Focus);
    }

    private Side Which(object sender) => sender == NavigationSplitter ? Side.Navigation : Side.Inspector;

    private void FinishDrag(object sender, DragCompletedEventArgs e)
    {
        if (e.Canceled) { Refresh(); return; }
        // The native splitter has applied its preview to the adjacent columns.
        var side = Which(sender);
        double width = (side == Side.Navigation ? LeftPane : RightPane).Width.Value;
        Apply(layout.Drag(side, width, frame, Metrics));
    }

    private void ResizeKey(object sender, KeyEventArgs e)
    {
        if (e.Key is not (Key.Left or Key.Right)) return;
        var side = Which(sender);
        var delta = ((GridSplitter)sender).KeyboardIncrement * (e.Key == Key.Left ? -1 : 1);
        var width = side == Side.Navigation ? frame.Navigation + delta : frame.Inspector - delta;
        Apply(layout.Drag(side, width, frame, Metrics));
        e.Handled = true;
    }

    private void ResetWidth(object sender, MouseButtonEventArgs e)
    {
        layout.ResetWidth(Which(sender));
        Refresh();
        e.Handled = true;
    }
}

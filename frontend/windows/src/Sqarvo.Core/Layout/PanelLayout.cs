namespace Sqarvo.Core.Layout;

public enum Side { Navigation, Inspector }

public readonly record struct PanelRange(double Minimum, double Default, double Maximum)
{
    public double Clamp(double value) => Math.Clamp(value, Minimum, Maximum);
}

public readonly record struct PanelMetrics(double CenterMinimum, double Handle, double Recovery,
    PanelRange Navigation, PanelRange Inspector)
{
    internal PanelRange Range(Side side) => side == Side.Navigation ? Navigation : Inspector;
}

public readonly record struct PanelFrame(double Navigation, double Center, double Inspector)
{
    public double Width(PanelMetrics metrics) => Center + Navigation + Inspector +
        (Navigation > 0 ? metrics.Handle : 0) + (Inspector > 0 ? metrics.Handle : 0);

    internal double At(Side side) => side == Side.Navigation ? Navigation : Inspector;
}

/// <summary>One workspace, in logical units. Never persist temporary folds, focus or priority.</summary>
public sealed class PanelLayout
{
    private sealed class PanelState
    {
        public bool Shown = true;
        public bool Folded;
        public double? Preferred;
    }

    private readonly PanelState[] panels = [new(), new()];
    private Side? priority;
    public bool Focus { get; set; }

    public void Reset()
    {
        foreach (var panel in panels)
        {
            panel.Shown = true;
            panel.Folded = false;
            panel.Preferred = null;
        }
        Focus = false;
        priority = null;
    }

    public void ResetWidth(Side side) => panels[(int)side].Preferred = null;

    public void Toggle(Side side, PanelFrame actual)
    {
        var panel = panels[(int)side];
        panel.Folded = false;
        if (!Focus && actual.At(side) > 0)
        {
            panel.Shown = false;
            if (side == priority) priority = null;
            return;
        }
        Focus = false;
        panel.Shown = true;
        priority = side;
    }

    private double Preferred(Side side, PanelMetrics metrics)
    {
        var range = metrics.Range(side);
        return range.Clamp(panels[(int)side].Preferred ?? range.Default);
    }

    public PanelFrame Arrange(double width, PanelMetrics metrics)
    {
        if (!double.IsFinite(width)) throw new ArgumentOutOfRangeException(nameof(width));
        double remaining = Math.Max(0, width);
        if (Focus) return new(0, remaining, 0);
        if (panels[0].Shown && panels[1].Shown &&
            width >= metrics.CenterMinimum + Preferred(Side.Navigation, metrics) +
                metrics.Inspector.Minimum + 2 * metrics.Handle + metrics.Recovery)
            priority = null;

        double Allocate(Side side)
        {
            var state = panels[(int)side];
            if (!state.Shown) return 0;
            var available = remaining - metrics.CenterMinimum - metrics.Handle;
            var margin = state.Folded && priority != side ? metrics.Recovery : 0;
            state.Folded = available < metrics.Range(side).Minimum + margin;
            if (state.Folded) return 0;
            var take = Math.Min(Preferred(side, metrics), available);
            remaining -= take + metrics.Handle;
            return take;
        }

        var first = priority ?? Side.Navigation;
        var a = Allocate(first);
        var b = Allocate(Other(first));
        return first == Side.Navigation ? new(a, remaining, b) : new(b, remaining, a);
    }

    private static Side Other(Side side) => side == Side.Navigation ? Side.Inspector : Side.Navigation;

    // A drag can borrow width from the opposite panel without rewriting its preference.
    public PanelFrame Drag(Side side, double requested, PanelFrame actual, PanelMetrics metrics)
    {
        if (!double.IsFinite(requested)) throw new ArgumentOutOfRangeException(nameof(requested));
        if (Focus || actual.At(side) <= 0) return actual;
        var other = Other(side);
        bool both = actual.At(other) > 0;
        var usable = actual.Width(metrics) - (both ? 2 : 1) * metrics.Handle;
        var budget = usable - metrics.CenterMinimum;
        var range = metrics.Range(side);
        double limit = budget - (both ? metrics.Range(other).Minimum : 0);
        if (limit < range.Minimum) return actual;
        double take = Math.Min(range.Clamp(requested), limit);
        panels[(int)side].Preferred = take;
        double peer = both ? Math.Min(Preferred(other, metrics), budget - take) : 0;
        double center = usable - take - peer;
        return side == Side.Navigation ? new(take, center, peer) : new(peer, center, take);
    }
}

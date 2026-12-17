using Sqarvo.Core.Layout;

internal static class LayoutChecks
{
    // Synthetic fixture. Production callers supply the selected resource dictionary.
    private static readonly PanelMetrics Metrics = new(
        600, 6, 24, new(180, 260, 500), new(220, 280, 600));

    public static void Run()
    {
        var geometry = new WindowGeometry(-1900, -12, 1200, 780, true);
        if (geometry.Fit(-1920, 0, 0, 1080, 1.25, 800, 540) != new WindowGeometry(-1900, 0, 1200, 780, true) ||
            geometry.Fit(0, 0, 1920, 1080, 1, 800, 540) != null ||
            (geometry with { X = int.MaxValue }).Fit(-1920, 0, 0, 1080, 1, 800, 540) != null ||
            (geometry with { Width = 0 }).Fit(-1920, 0, 0, 1080, 1, 800, 540) != null ||
            (geometry with { X = -33 }).Fit(0, 0, 1920, 1080, 1, 800, 540) != null ||
            (geometry with { Width = 1, Height = 1 }).Fit(-1920, 0, 0, 1080, 1, 800, 540)
                != new WindowGeometry(-1900, 0, 800, 540, true) ||
            new WindowGeometry(0, 0, 1920, 1080, false).Fit(0, 0, 1920, 1080, 1, 800, 540)
                != new WindowGeometry(0, 0, 1888, 1032, false))
            throw new InvalidOperationException("Invalid monitor or restore bounds");
        Console.WriteLine("PASS window geometry: mixed DPI, off-screen, negative coordinates, bounds");
        var preferences = new PanelPreferences(false, true, 280, 304);
        var restored = new PanelLayout();
        restored.Restore(preferences, 1.25);
        Equal(restored.Arrange(1300, Metrics), 0, 914, 380);
        restored.Focus = true;
        Equal(restored.Arrange(700, Metrics), 0, 700, 0);
        if (restored.Capture(1.25) != preferences)
            throw new InvalidOperationException("Focus overwrote saved panel state");
        restored.Restore(preferences, 1);
        Equal(restored.Arrange(1200, Metrics), 0, 890, 304);
        var layout = new PanelLayout();
        var frame = layout.Arrange(1152, Metrics);
        Equal(frame, 260, 600, 280);
        Equal(layout.Arrange(1092, Metrics), 260, 600, 220);
        Equal(layout.Arrange(1091, Metrics), 260, 825, 0);
        Equal(layout.Arrange(1115, Metrics), 260, 849, 0);
        Equal(layout.Arrange(1116, Metrics), 260, 600, 244);
        Equal(layout.Arrange(786, Metrics), 180, 600, 0);
        Equal(layout.Arrange(785, Metrics), 0, 785, 0);
        Equal(layout.Arrange(809, Metrics), 0, 809, 0);
        frame = layout.Arrange(810, Metrics);
        Equal(frame, 204, 600, 0);

        layout.Toggle(Side.Inspector, frame);
        Equal(layout.Arrange(900, Metrics), 0, 614, 280);
        Equal(layout.Arrange(1116, Metrics), 260, 600, 244);
        layout.Focus = true;
        frame = layout.Arrange(1200, Metrics);
        Equal(frame, 0, 1200, 0);
        layout.Toggle(Side.Navigation, frame);
        Equal(layout.Arrange(1200, Metrics), 260, 648, 280);
        frame = layout.Arrange(1152, Metrics);
        var dragged = layout.Drag(Side.Inspector, 600, frame, Metrics);
        Equal(dragged, 180, 600, 360);
        Equal(layout.Arrange(1400, Metrics), 260, 768, 360);
        layout.ResetWidth(Side.Inspector);
        frame = layout.Arrange(1400, Metrics);
        Equal(frame, 260, 848, 280);
        layout.Toggle(Side.Navigation, frame);
        Equal(layout.Arrange(1500, Metrics), 0, 1214, 280);
        layout.Reset();
        foreach (int width in Enumerable.Range(0, 1800).Reverse().Concat(Enumerable.Range(0, 1800)))
        {
            var a = layout.Arrange(width, Metrics);
            if (a.Width(Metrics) != width || a.Center < Math.Min(width, Metrics.CenterMinimum))
                throw new InvalidOperationException("Workspace lost width");
        }
        Console.WriteLine("PASS panel thresholds, recovery, focus, priority and drag");
    }

    private static void Equal(PanelFrame frame, double left, double center, double right)
    {
        if (frame != new PanelFrame(left, center, right))
            throw new InvalidOperationException($"Unexpected allocation {frame}");
    }
}

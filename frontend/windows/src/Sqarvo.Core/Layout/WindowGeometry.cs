namespace Sqarvo.Core.Layout;

/// <summary>Virtual desktop origin in device pixels, normal window size in logical units.</summary>
public sealed record WindowGeometry(int X, int Y, int Width, int Height, bool Maximized)
{
    public WindowGeometry? Fit(int left, int top, int right, int bottom, double dpiScale,
        double minimumWidth, double minimumHeight)
    {
        const int tolerance = 32;
        if (Width <= 0 || Height <= 0 || !double.IsFinite(dpiScale) || dpiScale <= 0 ||
            !double.IsFinite(minimumWidth) || !double.IsFinite(minimumHeight) ||
            X < left - (long)tolerance || Y < top - (long)tolerance ||
            X + Width * dpiScale > right + (long)tolerance ||
            Y + Height * dpiScale > bottom + (long)tolerance) return null;
        double maxWidth = Math.Floor(((double)right - left) / dpiScale - 32);
        double maxHeight = Math.Floor(((double)bottom - top) / dpiScale - 48);
        if (maxWidth < 1 || maxHeight < 1) return null;
        int width = (int)Math.Clamp(Width, Math.Min(Math.Ceiling(minimumWidth), maxWidth), maxWidth);
        int height = (int)Math.Clamp(Height, Math.Min(Math.Ceiling(minimumHeight), maxHeight), maxHeight);
        return new(Math.Clamp(X, left, right - (int)Math.Ceiling(width * dpiScale)),
            Math.Clamp(Y, top, bottom - (int)Math.Ceiling(height * dpiScale)), width, height, Maximized);
    }
}

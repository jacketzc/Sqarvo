using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Interop;
using Sqarvo.Core.Layout;

namespace Sqarvo.Desktop.Views;

public partial class MainWindow
{
    [StructLayout(LayoutKind.Sequential)]
    private struct DesktopPoint { internal int X, Y; }

    [StructLayout(LayoutKind.Sequential)]
    private struct Placement
    {
        internal int Size, Flags, Show;
        internal DesktopPoint Minimum, Maximum;
        internal int Left, Top, Right, Bottom;
    }

    [DllImport("user32.dll")]
    private static extern IntPtr MonitorFromPoint(DesktopPoint point, uint flags);

    [DllImport("shcore.dll")]
    private static extern int GetDpiForMonitor(IntPtr screen, int type, out uint x, out uint y);

    [DllImport("user32.dll")]
    private static extern bool GetWindowPlacement(IntPtr window, ref Placement placement);

    [DllImport("user32.dll")]
    private static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);

    private void PlanRestore()
    {
        if (settings?.Geometry is not { } saved || settings.Display.Tier != display.Preferences.Tier) return;
        var screen = MonitorFromPoint(new DesktopPoint { X = saved.X, Y = saved.Y }, 2);
        var info = new MonitorInfo { Size = Marshal.SizeOf<MonitorInfo>() };
        if (screen == IntPtr.Zero || !GetMonitorInfo(screen, ref info) ||
            GetDpiForMonitor(screen, 0, out uint dpi, out _) != 0 || dpi == 0) return;
        double scale = dpi / 96d;
        var restored = saved.Fit(info.WorkLeft, info.WorkTop, info.WorkRight, info.WorkBottom,
            scale, (double)FindResource("min_window_width"), (double)FindResource("min_window_height"));
        if (restored == null)
        {
            System.Diagnostics.Trace.TraceInformation("Discarded saved window outside the current work area.");
            return;
        }

        WindowStartupLocation = WindowStartupLocation.Manual;
        SourceInitialized += (_, _) =>
        {
            const uint noZOrderOrActivation = 0x0004 | 0x0010;
            if (SetWindowPos(new WindowInteropHelper(this).Handle, IntPtr.Zero, restored.X, restored.Y,
                (int)Math.Round(restored.Width * scale), (int)Math.Round(restored.Height * scale),
                noZOrderOrActivation) && restored.Maximized)
                WindowState = WindowState.Maximized;
        };
    }

    private WindowGeometry? CaptureGeometry()
    {
        var hwnd = new WindowInteropHelper(this).Handle;
        var normal = new Placement { Size = Marshal.SizeOf<Placement>() };
        if (!GetWindowPlacement(hwnd, ref normal)) return null;
        var info = new MonitorInfo { Size = Marshal.SizeOf<MonitorInfo>() };
        var screen = MonitorFromWindow(hwnd, 2);
        if (!GetMonitorInfo(screen, ref info) || GetDpiForMonitor(screen, 0, out uint dpi, out _) != 0 || dpi == 0)
            return null;
        // WINDOWPLACEMENT records a normal top-level window in workspace coordinates.
        // Include taskbars on the top or left exactly once when converting to screen coordinates.
        int width = (int)Math.Round((normal.Right - normal.Left) * 96d / dpi);
        int height = (int)Math.Round((normal.Bottom - normal.Top) * 96d / dpi);
        if (width <= 0 || height <= 0) return null;
        return new(normal.Left + info.WorkLeft - info.Left, normal.Top + info.WorkTop - info.Top,
            width, height, WindowState == WindowState.Maximized ||
            (WindowState == WindowState.Minimized && (normal.Flags & 2) != 0));
    }
}

using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text.Json;
using System.Windows.Automation;

namespace GridTests;

/// <summary>data_page.grid and tabs.query.results. External client, isolated desktop only.</summary>
internal static class GridScenarios
{
    private static string step = "", expected = "";
    private static nint window;

    public static int Run(bool isolated)
    {
        var root = Directory.CreateTempSubdirectory("grid-uia-").FullName;
        var results = new List<object>();
        var total = Stopwatch.StartNew();
        int passed = 0, failed = 0, blocked = 0;
        foreach (var shape in Fixtures.Shapes)
        {
            var timer = Stopwatch.StartNew();
            var test = $"{shape.Rows}x{shape.Columns}";
            var outcome = "BLOCKED";
            step = "environment";
            expected = "dedicated isolated desktop, test apphost and no other grid host";
            var actual = "unavailable";
            if (isolated && Environment.UserInteractive &&
                Process.GetProcessesByName("GridTests").Length == 1)
            {
                try
                {
                    Exercise(root, shape);
                    outcome = "PASS";
                    actual = expected;
                    passed++;
                }
                catch (Exception ex)
                {
                    outcome = "FAIL";
                    actual = ex.GetType().Name + " " + ex.Message;
                    Console.WriteLine($"Test: {test} | Step: {step} | Expected: {expected} | Actual: {actual} | Error: UIA | Diagnostic: {root}");
                    failed++;
                }
            }
            else blocked++;
            results.Add(new { test, outcome, step, expected, actual, duration = timer.Elapsed.TotalSeconds });
            File.WriteAllText(Path.Combine(root, "report.json"), JsonSerializer.Serialize(results));
        }
        var status = failed > 0 ? "FAIL" : blocked > 0 ? "BLOCKED" : "PASS";
        Console.WriteLine($"UI TEST: {status}\nPassed: {passed}\nFailed: {failed}\nSkipped: {blocked}\nDuration: {total.Elapsed.TotalSeconds:F2}s\nReport: {root}");
        return failed > 0 ? 1 : blocked > 0 ? 3 : 0;
    }

    private static void Exercise(string root, Shape shape)
    {
        step = "launch";
        expected = "host ready";
        var dir = Directory.CreateDirectory(Path.Combine(root, shape.Rows.ToString())).FullName;
        var start = new ProcessStartInfo(Environment.ProcessPath!, $"--host {shape.Rows} -IsolatedDesktop")
        {
            WorkingDirectory = dir,
            UseShellExecute = false
        };
        foreach (var key in new[] { "APPDATA", "LOCALAPPDATA", "DOTNET_CLI_HOME" })
            start.Environment[key] = Directory.CreateDirectory(Path.Combine(dir, key)).FullName;
        using var process = Process.Start(start)!;
        try
        {
            Until(() => { process.Refresh(); return (window = process.MainWindowHandle) != 0; });
            var host = AutomationElement.FromHandle(window);
            AutomationElement? Find(string id) => host.FindFirst(TreeScope.Descendants,
                new PropertyCondition(AutomationElement.AutomationIdProperty, id));
            Until(() => Find("ready") != null);
            step = "native providers";
            expected = "named grid with page-relative coordinates, column headers and selection";
            var grid = Find(shape.Id)!;
            Check(grid.Current.ControlType == ControlType.DataGrid && grid.Current.Name == shape.Name);
            var table = (TablePattern)grid.GetCurrentPattern(TablePattern.Pattern);
            var cells = (GridPattern)grid.GetCurrentPattern(GridPattern.Pattern);
            var selection = (SelectionPattern)grid.GetCurrentPattern(SelectionPattern.Pattern);
            Check(cells.Current.RowCount == 500 && cells.Current.ColumnCount == shape.Columns);
            var first = cells.GetItem(0, 0);
            var item = (GridItemPattern)first.GetCurrentPattern(GridItemPattern.Pattern);
            Check(item.Current.Row == 0 && item.Current.Column == 0);
            ((SelectionItemPattern)first.GetCurrentPattern(SelectionItemPattern.Pattern)).Select();
            Until(() => selection.Current.GetSelection().Length == 1);

            step = "pointer resize";
            expected = "widen then narrow C1 with released capture";
            AutomationElement Header() => table.Current.GetColumnHeaders().First(h => h.Current.Name == "C1");
            double Width() => Header().Current.BoundingRectangle.Width;
            var initial = Width();
            Drag(Header(), 0.35, () => Find("captured") != null);
            Until(() => Width() > initial && Find("captured") == null);
            var wider = Width();
            Drag(Header(), -0.15, () => Find("captured") != null);
            Until(() => Width() < wider && Find("captured") == null);

            step = "rectangle and copy";
            expected = "four selected cells and exact synthetic TSV delivered to memory";
            Click(first);
            WithModifier(0x10, () => Click(cells.GetItem(1, 1)));
            Until(() => selection.Current.GetSelection().Length == 4);
            WithModifier(0x11, () => { Key(0x43, false); Key(0x43, true); });
            Until(() => Find("copied") != null);
            step = "scroll and release";
            expected = "dual-axis recycling, retained draft/selection, row copy, eviction and disposal";
            ((InvokePattern)Find("exercise")!.GetCurrentPattern(InvokePattern.Pattern)).Invoke();
            Until(() => Find("finished") != null || process.HasExited, 45);
            Check(!process.HasExited);
            ((WindowPattern)host.GetCurrentPattern(WindowPattern.Pattern)).Close();
            Check(process.WaitForExit(5000) && process.ExitCode == 0);
        }
        finally
        {
            if (!process.HasExited) { process.Kill(); Check(process.WaitForExit(5000)); }
        }
    }

    private static void Check(bool ok)
    {
        if (!ok) throw new InvalidOperationException(step);
    }

    private static void Until(Func<bool> condition, int seconds = 10)
    {
        if (!SpinWait.SpinUntil(condition, TimeSpan.FromSeconds(seconds))) throw new TimeoutException(step);
    }

    private static void Move(double x, double y)
    {
        Check(GetForegroundWindow() == window && SetCursorPos((int)Math.Round(x), (int)Math.Round(y)));
    }

    private static void Drag(AutomationElement header, double fraction, Func<bool> captured)
    {
        var rect = header.Current.BoundingRectangle;
        Check(!rect.IsEmpty && rect.Width > 0);
        double x = Math.Floor(rect.Right) - 1, y = rect.Top + rect.Height / 2;
        Move(x, y);
        mouse_event(2, 0, 0, 0, 0);
        try
        {
            Until(captured);
            for (int i = 1; i <= 8; i++) Move(x + rect.Width * fraction * i / 8, y);
        }
        finally { mouse_event(4, 0, 0, 0, 0); }
    }

    private static void Click(AutomationElement element)
    {
        var point = element.GetClickablePoint();
        Move(point.X, point.Y);
        mouse_event(2, 0, 0, 0, 0);
        mouse_event(4, 0, 0, 0, 0);
    }

    private static void WithModifier(byte key, Action action)
    {
        Check(GetForegroundWindow() == window);
        Key(key, false);
        try { action(); }
        finally { Key(key, true); }
    }

    private static void Key(byte key, bool up) => keybd_event(key, 0, up ? 2u : 0u, 0);

    [DllImport("user32.dll")] private static extern nint GetForegroundWindow();
    [DllImport("user32.dll")] private static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] private static extern void mouse_event(uint flags, uint x, uint y, uint data, nuint extra);
    [DllImport("user32.dll")] private static extern void keybd_event(byte key, byte scan, uint flags, nuint extra);
}

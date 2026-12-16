using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text.Json;
using System.Windows.Automation;
using Sqarvo.Core.Grid;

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
                    var diagnostic = Path.Combine(root, "logs", $"{shape.Rows}.log");
                    Console.WriteLine($"Test: {test} | Step: {step} | Expected: {expected} | Actual: {actual} | Error: UIA | Diagnostic: {diagnostic}");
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
            UseShellExecute = false,
            RedirectStandardError = true
        };
        foreach (var key in new[] { "APPDATA", "LOCALAPPDATA", "DOTNET_CLI_HOME" })
            start.Environment[key] = Directory.CreateDirectory(Path.Combine(dir, key)).FullName;
        using var process = Process.Start(start)!;
        var errors = process.StandardError.ReadToEndAsync();
        var trace = new List<string>();
        string observed = "host starting";
        AutomationElement? state = null, capture = null;
        void Await(string phase, string target, Func<bool> test, int seconds = 10)
        {
            step = phase;
            expected = target;
            observed = "pending";
            bool Ready()
            {
                if (process.HasExited) throw new InvalidOperationException($"host exit {process.ExitCode}");
                try { return test(); }
                catch (ElementNotAvailableException) { observed = "element unavailable"; return false; }
            }
            if (!SpinWait.SpinUntil(Ready, TimeSpan.FromSeconds(seconds)))
                throw new TimeoutException(observed);
            trace.Add($"{phase}: {target} ({observed})");
        }

        bool success = false;
        try
        {
            Await("launch", "host window", () => { process.Refresh(); return (window = process.MainWindowHandle) != 0; });
            var host = AutomationElement.FromHandle(window);
            AutomationElement? Find(string id) => host.FindFirst(TreeScope.Descendants,
                new PropertyCondition(AutomationElement.AutomationIdProperty, id));
            Await("load", "first page ready", () =>
            {
                state ??= Find("grid.state");
                capture ??= Find("grid.capture");
                observed = state?.Current.Name ?? "no state";
                return observed == "ready" && capture != null;
            });
            step = "native providers";
            expected = "named grid with page-relative coordinates, column headers and selection";
            var grid = Find(shape.Id) ?? throw new InvalidOperationException($"missing {shape.Id}");
            observed = Describe(grid);
            Check(grid.Current.ControlType == ControlType.DataGrid && grid.Current.Name == shape.Name);
            var table = (TablePattern)grid.GetCurrentPattern(TablePattern.Pattern);
            var cells = (GridPattern)grid.GetCurrentPattern(GridPattern.Pattern);
            var selection = (SelectionPattern)grid.GetCurrentPattern(SelectionPattern.Pattern);
            observed = $"rows={cells.Current.RowCount} columns={cells.Current.ColumnCount}";
            Check(cells.Current.RowCount == 500 && cells.Current.ColumnCount == shape.Columns);
            var first = cells.GetItem(0, 0);
            Check(Address(first) == (0, 0));
            ((SelectionItemPattern)first.GetCurrentPattern(SelectionItemPattern.Pattern)).Select();

            bool Selected(params (int, int)[] wanted)
            {
                var actual = selection.Current.GetSelection();
                var positions = actual.Take(8).Select(Address).ToArray();
                observed = $"count={actual.Length} cells={string.Join(" ", positions)}";
                return actual.Length == wanted.Length && positions.ToHashSet().SetEquals(wanted);
            }
            Await("provider select", "only R1C1", () => Selected((0, 0)));

            // WPF's Table provider only reads an existing presenter peer. Walk the header
            // branch first and cross-check the realized item against both native providers.
            AutomationElement Header()
            {
                AutomationElement? result = null;
                Await("header association", "R1C1 linked to table HeaderItem C1", () =>
                {
                    var presenter = grid.FindFirst(TreeScope.Children,
                        new PropertyCondition(AutomationElement.ControlTypeProperty, ControlType.Header));
                    var realized = presenter?.FindFirst(TreeScope.Children, new AndCondition(
                        new PropertyCondition(AutomationElement.ControlTypeProperty, ControlType.HeaderItem),
                        new PropertyCondition(AutomationElement.NameProperty, "C1")));
                    var cell = cells.GetItem(0, 0);
                    var item = (TableItemPattern)cell.GetCurrentPattern(TableItemPattern.Pattern);
                    var linked = item.Current.GetColumnHeaderItems();
                    var headers = table.Current.GetColumnHeaders();
                    observed = $"presenter={presenter != null} realized={realized != null} " +
                        $"linked={DescribeHeaders(linked)} table={DescribeHeaders(headers)}";
                    if (linked.Length != 1 || !IsFirstHeader(linked[0]) || !headers.Any(IsFirstHeader))
                        return false;
                    result = realized ?? linked[0];
                    return !result.Current.IsOffscreen && !result.Current.BoundingRectangle.IsEmpty;
                });
                return result!;
            }

            void Resize(double fraction, string direction)
            {
                var header = Header();
                var rect = Bounds(header);
                var x = Math.Floor(rect.Right) - 1;
                var y = rect.Top + rect.Height / 2;
                Await(direction, "fixture owns foreground", () => GetForegroundWindow() == window);
                Move(x, y);
                mouse_event(2, 0, 0, 0, 0);
                try
                {
                    Await(direction + " down", "grid captured pointer", () =>
                        (observed = capture!.Current.Name) == "captured");
                    for (int i = 1; i <= 8; i++) Move(x + rect.Width * fraction * i / 8, y);
                    Await(direction + " drag", "C1 width changed in requested direction while captured", () =>
                    {
                        double delta = Bounds(header).Width - rect.Width;
                        string owner = capture!.Current.Name;
                        observed = $"capture={owner} change={Math.Sign(delta)}";
                        return owner == "captured" && delta * fraction > 0;
                    });
                }
                finally { mouse_event(4, 0, 0, 0, 0); }

                Await(direction + " up", "pointer released and width retained", () =>
                {
                    double delta = Bounds(header).Width - rect.Width;
                    string owner = capture!.Current.Name;
                    observed = $"capture={owner} change={Math.Sign(delta)}";
                    return owner == "released" && delta * fraction > 0;
                });
            }

            Resize(0.35, "widen");
            Resize(-0.15, "narrow");

            void WaitForState(string phase, string value) =>
                Await(phase, value, () => (observed = state!.Current.Name) == value);

            void TurnPage(int index)
            {
                var button = Find("grid.turn") ?? throw new InvalidOperationException("missing grid.turn");
                ((InvokePattern)button.GetCurrentPattern(InvokePattern.Pattern)).Invoke();
                WaitForState("turn page", $"page {index}");
            }

            void Copy(string value) => WithModifier(0x11, () =>
            {
                Key(0x43, false);
                Key(0x43, true);
                WaitForState("copy", value);
            });

            void ClickRow(int localRow, string numbers)
            {
                step = "row header";
                expected = $"row {localRow} linked header";
                var cell = cells.GetItem(localRow, 0);
                Check(Address(cell) == (localRow, 0));
                var item = (TableItemPattern)cell.GetCurrentPattern(TableItemPattern.Pattern);
                var headers = item.Current.GetRowHeaderItems();
                observed = DescribeHeaders(headers);
                Check(headers.Length == 1 && headers[0].Current.ControlType == ControlType.HeaderItem);
                Click(headers[0]);
                WaitForState("selected rows", "rows " + numbers);
            }

            // Establish a real native mouse anchor, then cross the page boundary in both directions.
            first = cells.GetItem(0, 0);
            Click(first);
            Await("old page anchor", "focused R1C1", () => first.Current.HasKeyboardFocus && Selected((0, 0)));
            TurnPage(1);
            WithModifier(0x10, () => ClickRow(2, "503"));
            string rowStatus = shape.Columns > GridTsv.ColumnLimit ? "Limit" : "Copied";
            Copy($"verified {rowStatus} 503");
            WithModifier(0x10, () => ClickRow(1, "502,503"));
            ClickRow(2, "503");
            WithModifier(0x11, () => ClickRow(0, "501,503"));
            Copy($"verified {rowStatus} 501,503");
            TurnPage(0);
            WithModifier(0x10, () =>
            {
                Click(cells.GetItem(2, 1));
                Await("new page cell anchor", "R3C2 only", () => Selected((2, 1)));
            });
            Copy("copied R3C2");
            WithModifier(0x10, () =>
            {
                Click(cells.GetItem(2, 0));
                Await("new page range", "R3C1 through R3C2", () => Selected((2, 0), (2, 1)));
            });
            WithModifier(0x11, () =>
            {
                Click(cells.GetItem(0, 1));
                Await("cell gap", "R1C2 and R3C1 through R3C2", () => Selected((0, 1), (2, 0), (2, 1)));
            });
            Copy("InvalidSelection");

            step = "rectangle anchor";
            expected = "pointer click R1C1";
            first = cells.GetItem(0, 0);
            Click(first);
            Await("anchor", "R1C1 focused and selected", () =>
            {
                bool selected = Selected((0, 0));
                bool focused = first.Current.HasKeyboardFocus;
                observed += $" focused={focused}";
                return selected && focused;
            });
            var end = cells.GetItem(1, 1);
            Check(Address(end) == (1, 1));
            WithModifier(0x10, () =>
            {
                Click(end);
                Await("rectangle", "four cells R1C1 through R2C2", () =>
                    Selected((0, 0), (0, 1), (1, 0), (1, 1)));
            });
            Copy("copied");
            step = "scroll and release";
            expected = "dual-axis recycling, retained draft/selection, row copy, eviction and disposal";
            var exercise = Find("exercise") ?? throw new InvalidOperationException("missing exercise");
            ((InvokePattern)exercise.GetCurrentPattern(InvokePattern.Pattern)).Invoke();
            Await(step, expected, () => (observed = state!.Current.Name) == "finished", 45);
            step = "close";
            expected = "normal host exit";
            ((WindowPattern)host.GetCurrentPattern(WindowPattern.Pattern)).Close();
            Check(process.WaitForExit(5000) && process.ExitCode == 0);
            success = true;
        }
        finally
        {
            if (!success)
            {
                trace.Add($"{step}: expected {expected}, observed {observed}");
                trace.Add($"state={ReadName(state)} capture={ReadName(capture)} foreground={GetForegroundWindow() == window}");
            }
            if (!process.HasExited) { process.Kill(); Check(process.WaitForExit(5000)); }
            if (!success)
            {
                trace.Add(errors.GetAwaiter().GetResult());
                var logs = Directory.CreateDirectory(Path.Combine(root, "logs"));
                File.WriteAllLines(Path.Combine(logs.FullName, $"{shape.Rows}.log"), trace);
            }
        }
    }

    private static string ReadName(AutomationElement? element)
    {
        try { return element?.Current.Name ?? "missing"; }
        catch (Exception error) { return error.GetType().Name; }
    }

    private static bool IsFirstHeader(AutomationElement header) =>
        header.Current.ControlType == ControlType.HeaderItem && header.Current.Name == "C1";

    private static string Describe(AutomationElement element) =>
        $"{element.Current.ControlType.ProgrammaticName} id='{element.Current.AutomationId}' name='{element.Current.Name}'";

    private static string DescribeHeaders(AutomationElement[] headers) =>
        $"{headers.Length} [{string.Join(", ", headers.Take(2).Select(Describe))}]";

    private static (int Row, int Column) Address(AutomationElement cell)
    {
        var item = (GridItemPattern)cell.GetCurrentPattern(GridItemPattern.Pattern);
        return (item.Current.Row, item.Current.Column);
    }

    private static void Check(bool ok)
    {
        if (!ok) throw new InvalidOperationException(step);
    }

    private static System.Windows.Rect Bounds(AutomationElement element)
    {
        var rect = element.Current.BoundingRectangle;
        if (rect.IsEmpty || rect.Width <= 0 || rect.Height <= 0 || element.Current.IsOffscreen)
            throw new InvalidOperationException("no pointer target for " + Describe(element));
        return rect;
    }

    private static void Move(double x, double y)
    {
        if (GetForegroundWindow() != window) throw new InvalidOperationException("host lost foreground");
        if (!SetPhysicalCursorPos((int)Math.Round(x), (int)Math.Round(y)))
            throw new InvalidOperationException("pointer move rejected");
    }

    private static void Click(AutomationElement cell)
    {
        var rect = Bounds(cell);
        Move(rect.Left + rect.Width / 2, rect.Top + rect.Height / 2);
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
    [DllImport("user32.dll")] private static extern bool SetPhysicalCursorPos(int x, int y);
    [DllImport("user32.dll")] private static extern void mouse_event(uint flags, uint x, uint y, uint data, nuint extra);
    [DllImport("user32.dll")] private static extern void keybd_event(byte key, byte scan, uint flags, nuint extra);
}

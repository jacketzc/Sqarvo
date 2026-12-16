using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Threading;
using Sqarvo.Core.Editor;
using Sqarvo.Desktop.Controls.Editor;

internal static class Program
{
    internal const string EditorName = "SQL 编辑器";

    [STAThread]
    private static int Main(string[] args)
    {
        if (args is ["--isolated-ui"] or ["--manual"]) return RunWindow(args[0] == "--manual");
        if (args is not ["--check"]) return 3;

        // Exercise detached WPF controls only. No Window, keyboard, clipboard or UIA client.
        var dispatcher = Dispatcher.CurrentDispatcher;
        var status = 1;
        dispatcher.InvokeAsync(async () =>
        {
            try
            {
                await Checks.RunAsync();
                status = 0;
            }
            catch (Exception ex) { Console.Error.WriteLine(ex); }
            finally { dispatcher.InvokeShutdown(); }
        });
        Dispatcher.Run();
        return status;
    }

    private static int RunWindow(bool manual)
    {
        var app = new Application();
        using var first = new SqlEditor(SqlEditorMode.Query, EditorName);
        using var second = new SqlEditor(SqlEditorMode.Query, EditorName);
        var tabs = new TabControl();
        tabs.Items.Add(new TabItem { Header = "1", Content = first.View });
        tabs.Items.Add(new TabItem { Header = "2", Content = second.View });
        int gestures = 0;
        var window = new Window { Title = "EditorHost 0", Content = tabs };
        AutomationProperties.SetAutomationId(window, "editor.host");
        // Diagnostic only. UIA still has to prove focus, ancestry and exact Value independently.
        void ReportFocus(object? sender, EventArgs args)
        {
            var page = tabs.SelectedIndex == 0 ? first : second;
            AutomationProperties.SetItemStatus(window,
                $"active={window.IsActive} tab={tabs.SelectedIndex} visible={page.View.IsVisible} within={page.View.IsKeyboardFocusWithin} composing={page.IsComposing}");
        }
        window.Activated += ReportFocus;
        window.Deactivated += ReportFocus;
        first.InputStateChanged += ReportFocus;
        second.InputStateChanged += ReportFocus;
        tabs.SelectionChanged += ReportFocus;
        var watchdog = manual ? null :
            new Timer(_ => Environment.Exit(1), null, TimeSpan.FromSeconds(90), Timeout.InfiniteTimeSpan);
        using (watchdog)
        {
            window.ContentRendered += async (_, _) =>
            {
                try
                {
                    if (await first.LoadAsync("a'中'\r\nb\nc\rd") != EditorResult.Applied ||
                        await second.LoadAsync("second") != EditorResult.Applied) app.Shutdown(1);
                    else
                    {
                        if (!window.IsActive) window.Activate();
                        first.FocusEditor();
                        ReportFocus(null, EventArgs.Empty);
                    }
                }
                catch (Exception) { app.Shutdown(1); }
            };
            bool minimized = false;
            window.StateChanged += (_, _) =>
            {
                if (minimized && window.WindowState != WindowState.Minimized)
                    (tabs.SelectedIndex == 0 ? first : second).FocusEditor();
                minimized = window.WindowState == WindowState.Minimized;
            };
            window.PreviewKeyDown += (_, e) =>
            {
                var active = tabs.SelectedIndex == 0 ? first : second;
                if (active.CanExecuteQuery && (e.Key == Key.F5 ||
                    e.Key == Key.Enter && e.KeyboardDevice.Modifiers.HasFlag(ModifierKeys.Control)))
                {
                    e.Handled = true;
                    window.Title = $"EditorHost {++gestures}";
                    return;
                }
                if (e.Key != Key.F6 || first.IsComposing || second.IsComposing) return;
                e.Handled = true;
                tabs.SelectedIndex = 1 - tabs.SelectedIndex;
                (tabs.SelectedIndex == 0 ? first : second).FocusEditor();
            };
            return app.Run(window);
        }
    }
}

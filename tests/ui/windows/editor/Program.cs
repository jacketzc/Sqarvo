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
        if (args is ["--isolated-ui"]) return RunWindow();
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

    private static int RunWindow()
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
        var watchdog = new Timer(_ => Environment.Exit(1), null, TimeSpan.FromSeconds(90), Timeout.InfiniteTimeSpan);
        using (watchdog)
        {
            window.Loaded += async (_, _) =>
            {
                try
                {
                    if (await first.LoadAsync("a'中'\r\nb\nc\rd") != EditorResult.Applied ||
                        await second.LoadAsync("second") != EditorResult.Applied) app.Shutdown(1);
                    else first.FocusEditor();
                }
                catch (Exception) { app.Shutdown(1); }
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

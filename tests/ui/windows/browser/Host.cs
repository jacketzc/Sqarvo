using System;
using System.Threading;
using System.Threading.Tasks;
using System.Windows;
using System.Windows.Controls;
using Sqarvo.Core.Layout;
using Sqarvo.Desktop.Browser;
using Sqarvo.Desktop.Display;
using Sqarvo.Desktop.Inspection;

internal static class Host
{
    [STAThread]
    public static int Main(string[] args)
    {
        if (args is not (["Browse"] or ["Paging"])) return 3;
        var app = new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown };
        app.Startup += async (_, _) =>
        {
            using var limit = new CancellationTokenSource(TimeSpan.FromMinutes(2));
            try
            {
                using var display = new DisplayService(app, new DisplayPreferences(Language: "en"));
                await BrowserFixture.RunAsync(args[0] == "Paging", async reader =>
                {
                    using var browser = new BrowserView(reader, "sqlite");
                    using var inspector = new InspectorView(reader, "sqlite");
                    browser.SelectionChanged += target => inspector.Select(target);
                    var panels = new DockPanel();
                    browser.Navigation.Width = (double)app.FindResource("sidebar_width");
                    inspector.Width = (double)app.FindResource("inspector_width");
                    DockPanel.SetDock(inspector, Dock.Right);
                    panels.Children.Add(browser.Navigation);
                    panels.Children.Add(inspector);
                    panels.Children.Add(browser.Objects);
                    var window = new Window { Title = "Sqarvo Browser Fixture", Content = panels,
                        Width = Math.Min(SystemParameters.WorkArea.Width, ((Size)app.FindResource("layout_reference_window")).Width),
                        Height = Math.Min(SystemParameters.WorkArea.Height, ((Size)app.FindResource("layout_reference_window")).Height) };
                    var closed = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
                    System.Windows.Automation.AutomationProperties.SetAutomationId(window, "qa.browser");
                    window.Closed += (_, _) => closed.TrySetResult();
                    window.Show();
                    inspector.SetVisible(true);
                    await browser.LoadAsync(limit.Token);
                    await closed.Task.WaitAsync(limit.Token);
                }, limit.Token);
                app.Shutdown(0);
            }
            catch (Exception error)
            {
                Console.Error.WriteLine(error.GetType().Name);
                app.Shutdown(1);
            }
        };
        return app.Run();
    }
}

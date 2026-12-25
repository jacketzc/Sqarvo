using System.Windows;
using Sqarvo.Desktop.Display;
using Sqarvo.Desktop.Views;
using Sqarvo.Infrastructure.Settings;

namespace Sqarvo.Desktop;

public partial class App : Application
{
    protected override async void OnStartup(StartupEventArgs e)
    {
        base.OnStartup(e);
        // Explicit launch options are ephemeral. In particular, UI tests supplying
        // all three options must not read or update the account's window state.
        var settings = e.Args.Length == 0 ? await WindowSettings.OpenAsync() : null;
        var preferences = settings?.Display ?? await DisplayReader.LoadAsync(e.Args);
        if (Dispatcher.HasShutdownStarted) return;
        MainWindow? shell = null;
        var display = new DisplayService(this, preferences,
            () => shell?.WorkArea() ?? SystemParameters.WorkArea);
        shell = new MainWindow(display, settings);
        MainWindow = shell;
        ShutdownMode = ShutdownMode.OnMainWindowClose;
        shell.Show();
    }
}

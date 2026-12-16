using System.Diagnostics;
using System.Globalization;
using System.Windows;
using Sqarvo.Desktop.Views;
using Sqarvo.Infrastructure.Settings;

namespace Sqarvo.Desktop;

public partial class App : Application
{
    protected override async void OnStartup(StartupEventArgs e)
    {
        base.OnStartup(e);
        var preferences = await DisplayReader.LoadAsync(e.Args);
        if (Dispatcher.HasShutdownStarted) return;

        // WPF 10 marks the code setter experimental. Limit its use to startup,
        // before any window is created, with the same native Fluent modes as XAML.
#pragma warning disable WPF0001
        ThemeMode = SystemParameters.HighContrast ? ThemeMode.System : preferences.Theme switch
        {
            "system" => ThemeMode.System,
            "light" => ThemeMode.Light,
            _ => ThemeMode.Dark
        };
#pragma warning restore WPF0001
        string language = preferences.ResolveLanguage(CultureInfo.CurrentUICulture.Name);
        var resources = Resources.MergedDictionaries;
        resources.Add(LoadDensity(preferences.Tier, SystemParameters.WorkArea));
        resources.Add(Catalog($"Strings.{language}"));
        MainWindow = new MainWindow();
        ShutdownMode = ShutdownMode.OnMainWindowClose;
        MainWindow.Show();
    }

    private static ResourceDictionary Catalog(string name) => new()
    {
        Source = new Uri($"/Sqarvo;component/Generated/{name}.xaml", UriKind.Relative)
    };

    private static ResourceDictionary LoadDensity(string tier, Rect area)
    {
        while (true)
        {
            var dictionary = Catalog($"Resources.{tier}");
            if (tier == "compact" || (area.Width >= (double)dictionary["min_window_width"] &&
                area.Height >= (double)dictionary["min_window_height"]))
                return dictionary;
            Trace.TraceInformation("Saved density {0} exceeds current work area", tier);
            tier = tier == "large" ? "comfortable" : "compact";
        }
    }
}

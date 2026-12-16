using System.Windows;

namespace GridTests;

internal static class Program
{
    [STAThread]
    private static int Main(string[] args)
    {
        if (args is ["--core"])
        {
            CoreTests.Run().WaitAsync(TimeSpan.FromSeconds(90)).GetAwaiter().GetResult();
            return 0;
        }
        if (args is ["--uia"] or ["--uia", "-IsolatedDesktop"])
            return GridScenarios.Run(args.Length == 2);
        if (args is not ["--host", var rows, "-IsolatedDesktop"]) return 3;
        var shape = Fixtures.Shapes.Single(s => s.Rows.ToString() == rows);
        using var watchdog = new Timer(_ => Environment.Exit(1), null, TimeSpan.FromSeconds(100), Timeout.InfiniteTimeSpan);
        var app = new Application();
#pragma warning disable WPF0001 // Match the product's Fluent ThemeMode in this isolated host.
        app.ThemeMode = ThemeMode.Dark;
#pragma warning restore WPF0001
        app.Resources.MergedDictionaries.Add(new ResourceDictionary
        {
            Source = new Uri("Generated/Resources.compact.xaml", UriKind.Relative)
        });
        return app.Run(new GridHost(shape));
    }
}

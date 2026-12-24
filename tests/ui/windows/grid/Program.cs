using System.Windows;

namespace GridTests;

internal static class Program
{
    [STAThread]
    private static int Main(string[] args)
    {
        if (args is ["--core"])
        {
            WheelRouting.CheckMessages();
            CoreTests.Run().WaitAsync(TimeSpan.FromSeconds(90)).GetAwaiter().GetResult();
            CoreTests.CellContent(CreateApplication());
            return 0;
        }
        if (args is ["--uia"] or ["--uia", "-IsolatedDesktop"])
            return GridScenarios.Run(args.Length == 2);
        bool manual = args is ["--manual", _];
        bool wheelOnly = args is ["--wheel", "-IsolatedDesktop"];
        if (!manual && !wheelOnly && args is not ["--host", _, "-IsolatedDesktop"]) return 3;
        var shape = wheelOnly ? Fixtures.Shapes[^1] : Fixtures.Shapes.SingleOrDefault(s => s.Rows.ToString() == args[1]);
        if (shape == null) return 3;
        using var watchdog = manual ? null :
            new Timer(_ => Environment.Exit(1), null, TimeSpan.FromSeconds(100), Timeout.InfiniteTimeSpan);
        return CreateApplication().Run(new GridHost(shape, manual, wheelOnly));
    }

    private static Application CreateApplication()
    {
        var app = new Application();
#pragma warning disable WPF0001 // Match the product's Fluent ThemeMode in this isolated host.
        app.ThemeMode = ThemeMode.Dark;
#pragma warning restore WPF0001
        app.Resources.MergedDictionaries.Add(new ResourceDictionary
        {
            Source = new Uri("Generated/Resources.compact.xaml", UriKind.Relative)
        });
        app.Resources.MergedDictionaries.Add(new ResourceDictionary
        {
            Source = new Uri("Generated/Strings.zh.xaml", UriKind.Relative)
        });
        return app;
    }
}

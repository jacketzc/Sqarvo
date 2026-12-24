// Headless checks for object_tree.tree and objects_page.table. No service or desktop.
using System;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using Sqarvo.Desktop.Browser;
using Sqarvo.Infrastructure.Metadata;

#if BROWSER_CONTROLS
using System.Reflection;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Threading;
using Sqarvo.Desktop.Display;

// object_tree.tree.row, object_tree.tree.row.expander, object_tree.tree.row.group,
// object_tree.search.box, objects_page.filter, objects_page.table, objects_page.status.
// Reuse the inspection fixture's in-memory CallInvoker. No Window, service or SQL analysis.
internal static class BrowserControls
{
    [STAThread]
    public static void Main()
    {
        var app = new Application();
        using var display = new DisplayService(app, new(Language: "en"));
        var fixture = new Host();
        var reader = (MetadataReader)Activator.CreateInstance(typeof(MetadataReader),
            BindingFlags.Instance | BindingFlags.NonPublic, null, [fixture, "fixture"], null)!;
        var frame = new DispatcherFrame();
        var test = Dispatcher.CurrentDispatcher.InvokeAsync(() => Run(reader, display, fixture)).Task.Unwrap()
            .WaitAsync(TimeSpan.FromSeconds(20));
        _ = test.ContinueWith(_ => frame.Continue = false, TaskScheduler.Default);
        Dispatcher.PushFrame(frame);
        test.GetAwaiter().GetResult();
        Console.WriteLine("PASS browser controls: scope, toolbar, selection, local clear, retirement");
    }

    private static async Task Run(MetadataReader reader, DisplayService display, Host fixture)
    {
        using var browser = new BrowserView(reader, "sqlite");
        int changes = 0, activations = 0;
        browser.KindChanged += () => changes++;
        browser.ScopeActivated += () => activations++;
        await browser.ActivateKindAsync(MetadataKind.View);
        Check(!browser.AvailableKinds.Any() && browser.ActiveKind == null && activations == 0, "no namespace");
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(10));
        await browser.LoadAsync(timeout.Token);
        Check(browser.AvailableKinds.SequenceEqual([MetadataKind.Table, MetadataKind.View, MetadataKind.Trigger])
            && browser.ActiveKind == MetadataKind.Table && changes == 1, "SQLite main");
        await browser.ActivateKindAsync(MetadataKind.Function);
        Check(changes == 1 && activations == 0, "unsupported kind");
        var host = new DockPanel();
        host.Children.Add(browser.Navigation);
        host.Children.Add(browser.Objects);
        var size = (Size)Application.Current.FindResource("layout_reference_window");
        host.Measure(size);
        host.Arrange(new Rect(size));
        var tree = ((DockPanel)browser.Navigation).Children.OfType<TreeView>().Single();
        var catalog = tree.Items.OfType<TreeViewItem>().Single();
        var tables = catalog.Items.OfType<TreeViewItem>().First();
        var views = catalog.Items.OfType<TreeViewItem>().ElementAt(1);
        var toggle = (ToggleButton)catalog.Template.FindName("Expander", catalog);
        toggle.IsChecked = false;
        Check(!catalog.IsExpanded && activations == 0 && changes == 1, "collapse only");
        toggle.IsChecked = true;
        Check(catalog.IsExpanded && activations == 0 && changes == 1, "expand only");
        ((FrameworkElement)tables.Header).RaiseEvent(new MouseButtonEventArgs(
            Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left) { RoutedEvent = Mouse.PreviewMouseDownEvent });
        Check(tables.IsSelected && activations == 1 && changes == 1, "press current category");
        await browser.ActivateKindAsync(MetadataKind.View);
        var rows = (DataGrid)browser.Objects.FindName("Rows");
        Check(browser.ActiveKind == MetadataKind.View && changes == 2 && activations == 2
            && rows.Items[0].ToString()!.Contains("v_first") && tables.IsSelected, "toolbar preserves navigation");
        rows.SelectedIndex = 0;
        Check(tables.IsSelected && activations == 2 && changes == 2, "preview keeps scope");
        int Calls() => (int)typeof(Host).GetField("calls", BindingFlags.NonPublic | BindingFlags.Instance)!
            .GetValue(fixture)!;
        var before = Calls();
        var filter = (TextBox)browser.Objects.FindName("Filter");
        filter.Text = "missing";
        Check(rows.Items.Count == 0, "filtered");
        await browser.ActivateKindAsync(MetadataKind.View);
        Check(filter.Text == "missing" && changes == 2 && activations == 3, "reactivation");
        Clear(filter);
        Check(rows.Items.Count == 1, "restore loaded objects");
        var search = ((DockPanel)browser.Navigation).Children.OfType<DockPanel>().Single()
            .Children.OfType<TextBox>().Single();
        search.Text = "Tables";
        Check(views.Visibility == Visibility.Collapsed, "tree filter");
        display.SetLanguage("zh");
        display.SetTheme("light");
        host.Measure(size);
        host.Arrange(new Rect(size));
        Clear(search);
        Check(views.Visibility == Visibility.Visible && tables.IsSelected && changes == 2, "restore tree");
        Check(Calls() == before, "filter, clear and reactivation must be local");
        await browser.ActivateKindAsync(MetadataKind.Table);
        var late = browser.ActivateKindAsync(MetadataKind.View);
        await browser.ActivateKindAsync(MetadataKind.Table);
        await late;
        Check(changes == 5 && rows.Items[0].ToString()!.Contains("t_first"), "latest scope wins");
        await browser.LoadAsync(timeout.Token);
        Check(browser.ActiveKind == MetadataKind.Table && changes == 5, "same scope refresh");
        browser.Dispose();
        await browser.ActivateKindAsync(MetadataKind.View);
        Check(changes == 6 && browser.ActiveKind == null && !browser.AvailableKinds.Any(), "retired");
    }

    private static void Clear(TextBox box)
    {
        box.ApplyTemplate();
        var button = (Button)box.Template.FindName("Clear", box);
        Check(button.Visibility == Visibility.Visible && AutomationProperties.GetName(button).Length != 0 &&
            AutomationProperties.GetAutomationId(button) == AutomationProperties.GetAutomationId(box) + ".clear",
            "named clear");
        button.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        Check(box.Text == "" && button.Visibility == Visibility.Collapsed, "clear");
    }

    private static void Check(bool result, string step)
    {
        if (!result) throw new InvalidDataException(step);
    }
}
#else
var schema = new MetadataObject("session", "Db", "", "Sales", MetadataKind.Schema);
var target = new MetadataObject("session", "Db", "Sales", " %_表 ", MetadataKind.Table);
var query = new NodeQuery(schema, Kinds: [MetadataKind.Table], IncludeListMetadata: true);
MetadataPage Reply(MetadataObject item, string next = "") =>
    new("session", schema, [new(item, "alias", false, "", null)], next, 0, false, null);
void Check(bool result, string name)
{
    if (!result) throw new InvalidDataException(name);
}

var delayed = new TaskCompletionSource<MetadataPage>();
var calls = 0;
using var page = new BrowserPage(query, (request, ct) =>
{
    if (request.PageToken != "")
        Check(request == (query with { PageToken = "opaque" }), "continuation changed scope");
    return ++calls switch
    {
        1 => delayed.Task,
        2 => Task.FromResult(Reply(target, "opaque")),
        3 => throw new InvalidDataException("private"),
        4 => Task.FromResult(Reply(target with { Name = "Beta" })),
        5 => Task.FromResult(Reply(target with { Schema = "sales" })),
        6 => Task.FromResult(Reply(target with { Catalog = "db" })),
        7 => Task.FromResult(Reply(target with { Kind = MetadataKind.View })),
        8 => Task.FromResult(Reply(target with { SessionId = "other" })),
        _ => Task.FromResult(Reply(target))
    };
});
var stale = page.RefreshAsync();
await page.RefreshAsync();
delayed.SetResult(Reply(target with { Name = "old" }));
await stale;
Check(page.Nodes.Single().Reference == target && page.HasMore, "late response");
await page.ContinueAsync();
Check(page.Error == "metadata.page" && page.Nodes.Count == 1, "keep data on page error");
await page.ContinueAsync();
Check(page.Error == null && !page.HasMore && page.Nodes.Count == 2, "retry continuation");
Check(page.Match("bET").Single().Reference.Name == "Beta" &&
    page.Match(" %_").Single().Reference == target && calls == 4, "local literal filter");
for (int i = 0; i < 4; i++)
{
    await page.RefreshAsync();
    Check(page.Error == "metadata.page" && page.Nodes.Count == 2, "wrong namespace, kind or session");
}
await page.ContinueAsync();
Check(page.Error == null && page.Nodes.Single().Reference == target, "retry refresh");
await page.RefreshAsync(new CancellationToken(true));
Check(page.Error == "cancelled" && page.Nodes.Count == 1, "cancellation");
var pending = new TaskCompletionSource<MetadataPage>();
var retired = new BrowserPage(query, (_, _) => pending.Task);
var task = retired.RefreshAsync();
retired.Dispose();
pending.SetResult(Reply(target));
await task;
Check(retired.Nodes.Count == 0, "disposed completion");

var catalogRoot = new MetadataObject("sqlite-session", "", "", "", MetadataKind.Catalog);
var catalog = catalogRoot with { Catalog = "main", Name = "main" };
var view = catalog with { Kind = MetadataKind.View, Name = "v_first" };
using var catalogs = new BrowserPage(new(catalogRoot), (request, _) =>
    Task.FromResult(new MetadataPage("sqlite-session", request.Parent,
        [new(catalog, "main", true, "", null)], "", 1, false, null)));
await catalogs.RefreshAsync();
Check(catalogs.Nodes.Single().Reference == catalog, "catalog identity");
var second = new TaskCompletionSource<MetadataPage>();
var reads = 0;
using var views = new BrowserPage(new(catalog, Kinds: [MetadataKind.View, MetadataKind.MaterializedView]),
    (request, _) => ++reads == 1
        ? Task.FromResult(new MetadataPage("sqlite-session", catalog, [new(view, "", false, "", null)],
            "next", null, false, null))
        : second.Task);
await views.RefreshAsync();
var continuation = views.ContinueAsync();
Check(!await views.ContinueAsync() && reads == 2, "duplicate page");
second.SetResult(new("sqlite-session", catalog, [new(view with { Name = "v_second" }, "", false, "", null)],
    "", 2, false, null));
Check(await continuation && views.Appended && views.Nodes.Count == 2, "SQLite views append");
Console.WriteLine("PASS browser page: identity, paging, filtering, retry, cancellation, stale, disposal");
#endif

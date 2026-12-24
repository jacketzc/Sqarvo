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
using System.Windows.Media;
using System.Windows.Threading;
using Sqarvo.Desktop.Display;

// object_tree.tree.row, object_tree.tree.row.expander, object_tree.tree.row.group, object_tree.header.collapse_all,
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
        Console.WriteLine("PASS browser controls: scope, toolbar, collapse, selection, clear focus, retirement");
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
        FocusManager.SetIsFocusScope(host, true);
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
        static void Press(TreeViewItem item) => ((FrameworkElement)item.Header).RaiseEvent(new MouseButtonEventArgs(
            Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left) { RoutedEvent = Mouse.PreviewMouseDownEvent });
        Press(tables);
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
        Clear(filter, escape: false);
        Check(rows.Items.Count == 1, "restore loaded objects");
        var search = ((DockPanel)browser.Navigation).Children.OfType<DockPanel>().Single()
            .Children.OfType<TextBox>().Single();
        search.Text = "Tables";
        Check(views.Visibility == Visibility.Collapsed, "tree filter");
        display.SetLanguage("zh");
        display.SetTheme("light");
        host.Measure(size);
        host.Arrange(new Rect(size));
        Clear(search, escape: false);
        Check(views.Visibility == Visibility.Visible && tables.IsSelected && changes == 2, "restore tree");
        Check(Calls() == before, "filter, clear and reactivation must be local");

        Press(views);
        filter.Text = "v_f";
        rows.SelectedIndex = 0;
        var preview = rows.SelectedItem;
        Check(views.IsSelected && tree.SelectedItem == views && preview != null, "selected filtered Views");
        int previews = 0, navigationChanges = 0;
        browser.SelectionChanged += _ => previews++;
        browser.Navigation.AddHandler(TreeView.SelectedItemChangedEvent,
            new RoutedPropertyChangedEventHandler<object>((_, _) => navigationChanges++));
        var active = activations;
        void CheckPreserved(string step)
        {
            Check(views.IsSelected && tree.SelectedItem == views && !catalog.IsSelected &&
                browser.ActiveKind == MetadataKind.View && filter.Text == "v_f" && rows.SelectedItem == preview &&
                navigationChanges == 0 && previews == 0 && changes == 2 && activations == active &&
                Calls() == before, step);
        }
        toggle.SetCurrentValue(ToggleButton.IsCheckedProperty, false);
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        Check(!catalog.IsExpanded, "collapsed main");
        CheckPreserved("collapse main with selected Views");
        toggle.SetCurrentValue(ToggleButton.IsCheckedProperty, true);
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        Check(catalog.IsExpanded, "expanded main");
        CheckPreserved("reopen main with selected Views");
        views.IsExpanded = true;
        while (!views.Items.OfType<TreeViewItem>().Any(item => item.Tag is MetadataObject))
            await Task.Delay(5, timeout.Token);
        before = Calls();
        search.Text = "Views";
        browser.CollapseAll();
        Check(!catalog.IsExpanded && !views.IsExpanded, "collapse filtered branches");
        CheckPreserved("filtered collapse all");
        search.Clear();
        Check(catalog.IsExpanded && views.IsExpanded, "restore ordinary expansion after search");
        browser.CollapseAll();
        browser.CollapseAll();
        Check(!catalog.IsExpanded && !views.IsExpanded, "collapse all loaded branches");
        CheckPreserved("repeat collapse all");
        catalog.IsExpanded = true;
        CheckPreserved("reopen after collapse all");
        filter.Text = "missing";
        Clear(filter, escape: true);
        Check(rows.Items.Count == 1, "restore loaded objects after Escape");
        search.Text = "Views";
        Clear(search, escape: true);
        Check(tables.Visibility == Visibility.Visible && views.IsSelected, "restore tree after Escape");
        Check(Calls() == before, "clear must be local");
        previews = 0;
        views.IsExpanded = true;
        var leaf = views.Items.OfType<TreeViewItem>().Single(item => item.Tag is MetadataObject);
        leaf.IsSelected = true;
        Check(tree.SelectedItem == leaf && navigationChanges == 1 && previews == 1, "explicit object selection");
        browser.CollapseAll();
        catalog.IsExpanded = views.IsExpanded = true;
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        Check(tree.SelectedItem == leaf && leaf.IsSelected && navigationChanges == 1 && previews == 1 &&
            activations == active && Calls() == before, "nested selection survives collapse all");
        await browser.ActivateKindAsync(MetadataKind.Table);
        var late = browser.ActivateKindAsync(MetadataKind.View);
        await browser.ActivateKindAsync(MetadataKind.Table);
        await late;
        Check(changes == 5 && rows.Items[0].ToString()!.Contains("t_first"), "latest scope wins");
        search.Text = "Views";
        browser.CollapseAll();
        await browser.LoadAsync(timeout.Token);
        Check(browser.ActiveKind == MetadataKind.Table && changes == 5, "same scope refresh");
        before = Calls();
        var loaded = Levels(browser).Count;
        search.Clear();
        Check(Levels(browser).Count == loaded && Calls() == before, "clear after root refresh must not read metadata");
        var refreshed = tree.Items.OfType<TreeViewItem>().Single();
        Check(refreshed.IsExpanded && refreshed.Items.OfType<TreeViewItem>().ElementAt(1).IsExpanded,
            "refresh during search preserves pre-search expansion");
        host.Measure(size);
        host.Arrange(new Rect(size));
        refreshed.Items.OfType<TreeViewItem>().First().IsSelected = true;
        rows.SelectedIndex = 0;
        var selectedRow = rows.SelectedItem;
        int previewChanges = previews;
        typeof(BrowserView).GetMethod("ClearTreeSelection", BindingFlags.Instance | BindingFlags.NonPublic)!
            .Invoke(browser, null);
        Check(tree.SelectedItem == null && selectedRow != null && selectedRow == rows.SelectedItem &&
            previews == previewChanges, "clear tree without losing row preview");
        var group = refreshed.Items.OfType<TreeViewItem>().First();
        group.IsExpanded = true;
        string? TableName() => group.Items.OfType<TreeViewItem>().Select(i => i.Tag)
            .OfType<MetadataObject>().SingleOrDefault()?.Name;
        while (TableName() == null) await Task.Delay(5, timeout.Token);
        Check(TableName() == "t_first", "original name");
        search.Text = "t_";
        fixture.TableName = "t_after";
        var reload = ((DockPanel)browser.Navigation).Children.OfType<DockPanel>().Single()
            .Children.OfType<Button>().Single(b => AutomationProperties.GetAutomationId(b) == "object_tree.refresh");
        reload.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        for (var i = 0; i < 200 && (TableName() != "t_after" ||
            rows.Items.Count != 1 || !rows.Items[0].ToString()!.Contains("t_after")); i++)
            await Task.Delay(5, timeout.Token);
        Check(TableName() == "t_after" && rows.Items.Count == 1 && rows.Items[0].ToString()!.Contains("t_after"),
            "refresh connection updates renamed table in tree and Objects");
        search.Clear();
        Check(TableName() == "t_after", "renamed object after clearing filter");
        Console.WriteLine("PASS SQLite connection refresh updates renamed object in tree and Objects");
        browser.Dispose();
        browser.CollapseAll();
        await browser.ActivateKindAsync(MetadataKind.View);
        Check(changes == 6 && browser.ActiveKind == null && !browser.AvailableKinds.Any(), "retired");
        fixture.SchemaFixture = true;
        foreach (var driver in new[] { "postgresql", "sqlserver", "mysql", "mariadb" })
            await NestedRefresh(reader, driver, fixture, Calls, timeout.Token);
    }

    private static System.Collections.IDictionary Levels(BrowserView browser) =>
        (System.Collections.IDictionary)typeof(BrowserView).GetField("levels",
            BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(browser)!;

    private static async Task NestedRefresh(MetadataReader reader, string driver, Host fixture,
        Func<int> calls, CancellationToken ct)
    {
        fixture.CatalogCount = 4;
        bool schemas = driver is "postgresql" or "sqlserver";
        using var browser = new BrowserView(reader, driver);
        await browser.LoadAsync(ct);
        var panel = (DockPanel)browser.Navigation;
        var tree = panel.Children.OfType<TreeView>().Single();
        var search = panel.Children.OfType<DockPanel>().Single().Children.OfType<TextBox>().Single();
        var levels = Levels(browser);
        static bool Loading(object page) => (bool)page.GetType().GetProperty("Loading")!.GetValue(page)!;
        async Task Expand(TreeViewItem item)
        {
            item.IsExpanded = true;
            while (levels[item] is { } page && Loading(page)) await Task.Delay(5, ct);
        }
        var catalogs = tree.Items.OfType<TreeViewItem>().ToArray();
        Check(catalogs.Length == 4, "fixture catalogs");
        foreach (var catalog in catalogs)
        {
            await Expand(catalog);
            var parent = catalog;
            if (schemas)
            {
                parent = catalog.Items.OfType<TreeViewItem>().Single();
                await Expand(parent);
            }
            foreach (TreeViewItem group in parent.Items)
            {
                await Expand(group);
                Check(group.Items.OfType<TreeViewItem>().Any(i => i.Tag is MetadataObject), "primed branch");
            }
        }
        var cache = levels.Values.Cast<object>().ToArray();
        Check(cache.Length > 9, "more open branches than the reader admission limit");
        search.Text = "item";
        browser.CollapseAll();
        int before = calls();
        await browser.LoadAsync(ct);
        // ReadLevelAsync registers its page before scheduling RPC. Identity and
        // Loading therefore expose queued reads even before the fake sees them.
        void CheckCache() => Check(cache.Length == levels.Count &&
            cache.All(p => levels.Values.Cast<object>().Contains(p) && !Loading(p) &&
                p.GetType().GetProperty("Error")!.GetValue(p) == null) &&
            calls() == before + cache.Length, driver + " refresh each established level exactly once");
        CheckCache();
        search.Clear();
        CheckCache();
        foreach (TreeViewItem catalog in tree.Items)
        {
            var parent = schemas ? catalog.Items.OfType<TreeViewItem>().Single() : catalog;
            Check(catalog.IsExpanded && parent.IsExpanded &&
                parent.Items.OfType<TreeViewItem>().All(group => group.IsExpanded), driver + " restore nested branch");
        }
        search.Text = "item";
        fixture.CatalogCount = 3;
        await browser.LoadAsync(ct);
        Check(tree.Items.Count == 3 && levels.Count == 1 + (cache.Length - 1) / 4 * 3,
            "only missing namespaces release their child pages");
        if (driver == "mysql")
        {
            before = calls();
            var gate = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            fixture.ChildGate = gate.Task;
            fixture.RootPaging = true;
            var reload = browser.LoadAsync(ct);
            while (calls() < before + 2) await Task.Delay(1, ct);
            var note = (TreeViewItem)tree.Items[^1];
            var more = ((StackPanel)note.Header).Children.OfType<Button>().Single();
            more.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            Check(Loading(levels[tree]!), "root paging scheduled during child refresh");
            gate.SetResult();
            await reload;
            while (Loading(levels[tree]!)) await Task.Delay(1, ct);
            Check(calls() == before + levels.Count + 1 && tree.Items.Count == 4,
                "root pagination must not cancel child refresh");
            fixture.ChildGate = null;
            fixture.RootPaging = false;
            Console.WriteLine("PASS root pagination interleaved with queued child refresh");
        }
        before = calls();
        var stopGate = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        fixture.ChildGate = stopGate.Task;
        var pending = browser.LoadAsync(ct);
        while (calls() < before + 2) await Task.Delay(1, ct);
        var atDisposal = calls();
        browser.Dispose();
        stopGate.SetResult();
        await pending;
        fixture.ChildGate = null;
        Check(levels.Count == 0 && calls() == atDisposal, "dispose stops queued child reads");
        Console.WriteLine("PASS " + driver + " filtered refresh, cached branches, zero reads on clear and disposal");
    }

    // KeyEventArgs requires a source. Keep the routed event and logical focus in the detached tree.
    private sealed class DetachedSource : PresentationSource
    {
        public override Visual RootVisual { get; set; } = null!;
        public override bool IsDisposed => false;
        protected override CompositionTarget GetCompositionTargetCore() => null!;
    }

    private static void Clear(TextBox box, bool escape)
    {
        box.ApplyTemplate();
        var button = (Button)box.Template.FindName("Clear", box);
        Check(button.Visibility == Visibility.Visible && AutomationProperties.GetName(button).Length != 0 &&
            AutomationProperties.GetAutomationId(button) == AutomationProperties.GetAutomationId(box) + ".clear",
            "named clear");
        var scope = FocusManager.GetFocusScope(box);
        FocusManager.SetFocusedElement(scope, button);
        Check(FocusManager.GetFocusedElement(scope) == button, "clear button logical focus");
        if (escape)
        {
            var key = new KeyEventArgs(Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, Key.Escape)
                { RoutedEvent = Keyboard.PreviewKeyDownEvent };
            button.RaiseEvent(key);
            Check(key.Handled, "Escape from clear button");
        }
        else button.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        Check(box.Text == "" && button.Visibility == Visibility.Collapsed, "clear");
        Check(FocusManager.GetFocusedElement(scope) == box, "focus returns to input");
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

global using System;
global using System.Linq;
global using System.Threading;
global using System.Threading.Tasks;
using System.Reflection;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Grpc.Core;
using Sqarvo.Core.Editor;
using Sqarvo.Common.V1;
using Sqarvo.Desktop.Display;
using Sqarvo.Desktop.Browser;
using System.Windows.Threading;
using System.Windows.Input;
using Sqarvo.Desktop.Inspection;
using Sqarvo.Infrastructure.Metadata;
using Sqarvo.Services.V1;

// Call the real generated client and reader with synthetic in-memory responses only.
internal sealed class Host : CallInvoker
{
    private static readonly MetadataObject Table = new("fixture", "main", "", "t", MetadataKind.Table);
    private static readonly MetadataObject Other = Table with { Catalog = "temp" };
    private const string Raw = "CREATE TABLE t(id INT,x TEXT)";
    private readonly TaskCompletionSource<object> late = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly TaskCompletionSource started = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private int calls;
    private CancellationToken delayedToken;

    [STAThread]
    public static int Main(string[] args)
    {
        var host = new Host();
        var reader = (MetadataReader)Activator.CreateInstance(typeof(MetadataReader),
            BindingFlags.Instance | BindingFlags.NonPublic, null, [host, Table.SessionId], null)!;
        if (args is ["--isolated-uia"]) return host.Show(reader);
        if (args.Length == 0)
            host.Check(reader).WaitAsync(TimeSpan.FromSeconds(15)).GetAwaiter().GetResult();
        else if (args is not ["--switches-only"])
            return 3;
        CheckResources(reader);
        try { host.Switches(reader); }
        catch (Exception e) { Console.Error.WriteLine(e); return 1; }
        return 0;
    }

    private static void CheckResources(MetadataReader reader)
    {
        var app = new Application();
        foreach (string catalog in new[] { "Strings.en", "Resources.compact" })
            app.Resources.MergedDictionaries.Add(new ResourceDictionary
            {
                Source = new Uri($"/Sqarvo;component/Generated/{catalog}.xaml", UriKind.Relative)
            });
        using var view = new InspectorView(reader, "sqlite");
        view.Select(Table);
        Require(AutomationProperties.GetName(view) == "Inspector", "resource lookup");
        var fields = (Expander)view.FindName("Fields");
        fields.ApplyTemplate();
        Require(fields.Template.FindName("HeaderSite", fields) is System.Windows.Controls.Primitives.ToggleButton,
            "expander template");
        view.Select(null);
        Console.WriteLine("PASS inspector: compiled resources and unloaded component");
    }

    // Detached production controls, no HWND, account, clipboard or visual checks.
    private void Switches(MetadataReader reader)
    {
        var app = Application.Current;
        app.Resources.MergedDictionaries.Clear();
        using var display = new DisplayService(app, new(Language: "en"));
        using var browser = new BrowserView(reader, "sqlite");
        using var view = new InspectorView(reader, "sqlite");
        var shell = (Window)Activator.CreateInstance(typeof(Sqarvo.Desktop.Views.MainWindow),
            BindingFlags.Instance | BindingFlags.NonPublic, null, [display, null], null)!;
        // Construct BAML only. Never show the shell or run its Loaded/production startup path.
        var themes = (MenuItem)shell.FindName("themeMenu");
        void Theme(string value) => themes.Items.OfType<MenuItem>().Single(m => (string)m.Tag == value)
            .RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        var root = new DockPanel();
        root.Resources.MergedDictionaries.Add(app.Resources);
        browser.Navigation.Width = view.Width = (double)app.FindResource("sidebar_width");
        root.Children.Add(browser.Navigation);
        root.Children.Add(view);
        root.Children.Add(browser.Objects);
        var frame = new DispatcherFrame();
        Exception? failure = null;
        Dispatcher.CurrentDispatcher.InvokeAsync(async () =>
        {
            try
            {
                using var limit = new CancellationTokenSource(TimeSpan.FromSeconds(20));
                await ShellChecks.RunAsync(shell, display, reader).WaitAsync(limit.Token);
                var session = typeof(InspectorView).GetField("session", BindingFlags.Instance | BindingFlags.NonPublic)!
                    .GetValue(view)!;
                view.Select(Table);
                await (Task)session.GetType().GetMethod("SetVisibleAsync", BindingFlags.NonPublic | BindingFlags.Instance)!
                    .Invoke(session, [true])!;
                await InspectorActions(view, display, limit.Token);
                var operations = (FrameworkElement)browser.Objects.FindName("Operations");
                Require(operations is { Visibility: Visibility.Collapsed }, "hide unused Objects actions");
                await browser.LoadAsync(limit.Token);
                Require(operations.Visibility == Visibility.Visible, "show active Objects summary");
                var tree = ((DockPanel)browser.Navigation).Children.OfType<TreeView>().Single();
                var catalog = tree.Items.OfType<TreeViewItem>().Single();
                var tables = catalog.Items.OfType<TreeViewItem>().First();
                var views = catalog.Items.OfType<TreeViewItem>().Skip(1).First();
                var grid = (DataGrid)browser.Objects.FindName("Rows");
                Require(grid.Items.Count == 1, "initial table");
                var activations = 0;
                browser.ScopeActivated += () => activations++;
                void Press(TreeViewItem item)
                {
                    int before = activations;
                    ((FrameworkElement)item.Header).RaiseEvent(new MouseButtonEventArgs(
                        Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left)
                    { RoutedEvent = Mouse.PreviewMouseDownEvent });
                    Require(activations == before + 1 && item.IsSelected, "category press");
                }
                var size = (Size)app.FindResource("layout_reference_window");
                for (int pass = 0; pass < 6; pass++)
                {
                    root.Measure(size);
                    root.Arrange(new Rect(size));
                    Theme("light");
                    await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
                    Require(display.EffectiveTheme == "light" || display.HighContrast, "light command");
                    Theme("dark");
                    await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
                    Require(display.EffectiveTheme == "dark" || display.HighContrast, "dark command");
                    Require(((ListBox)view.FindName("Rows")).Items.Count == 2, "lost inspector");
                    Press(views);
                    Require(grid.Items.Count == 0 || grid.Items[0].ToString()!.Contains("v_first"), "stale table");
                    if (pass == 0)
                    {
                        while (grid.Items.Count == 0) await Task.Delay(5, limit.Token);
                        Require(grid.Items[0].ToString()!.Contains("v_first"), "missing view");
                        Press(views);
                    }
                    Press(tables);
                    while (grid.Items.Count == 0)
                        await Task.Delay(5, limit.Token);
                    Require(grid.Items[0].ToString()!.Contains("t_first"), "stale view");
                }
                await Task.Delay(60, limit.Token);
                Require(grid.Items.Count == 1 && grid.Items[0].ToString()!.Contains("t_first"), "late view");
                Console.WriteLine("PASS shell.theme, inspector and objects: six live round trips, rapid scope changes");
            }
            catch (Exception error) { failure = error; }
            finally { frame.Continue = false; }
        });
        Dispatcher.PushFrame(frame);
        if (failure != null) throw new InvalidOperationException("Switching", failure);
    }

    internal static FrameworkElement? Find(DependencyObject parent, string id)
    {
        foreach (var child in LogicalTreeHelper.GetChildren(parent).OfType<FrameworkElement>())
        {
            if (AutomationProperties.GetAutomationId(child) == id) return child;
            if (Find(child, id) is { } nested) return nested;
        }
        return null;
    }

    // inspector.header, inspector.object.info, inspector.object.info.more, inspector.object.info.refresh,
    // inspector.object.info.columns.row, inspector.column.back, inspector.pane_switch.
    // Use the detached menu item directly. Opening a popup requires an interactive desktop.
    private async Task InspectorActions(InspectorView view, DisplayService display, CancellationToken token)
    {
        string? Header(string part) => Find(view, "inspector.header." + part) is { } line
            ? AutomationProperties.GetName(line) : null;
        var rows = (ListBox)view.FindName("Rows");
        var pages = (FrameworkElement)view.FindName("Pages");
        var fields = (Expander)view.FindName("Fields");
        var more = (Button)Find(view, "inspector.object.info.more")!;
        var refresh = more.ContextMenu.Items.OfType<MenuItem>()
            .Single(item => AutomationProperties.GetAutomationId(item) == "inspector.object.info.refresh");
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        int before = calls;
        Require(Header("name") == Table.Name && Header("catalog") == Table.Catalog &&
            Header("connection") == null && Header("type") == "Table", "identity without alias");
        Require(more.Visibility == Visibility.Visible && AutomationProperties.GetName(more) == display.Text("inspector.more")
            && (string)refresh.Header == display.Text("inspector.refresh"), "refresh in More");
        Require(fields.IsExpanded && ((Expander)view.FindName("Basic")).IsExpanded &&
            (string)fields.Tag == "2", "initial groups and count");
        fields.ApplyTemplate();
        var toggle = (System.Windows.Controls.Primitives.ToggleButton)fields.Template.FindName("HeaderSite", fields);
        toggle.SetCurrentValue(System.Windows.Controls.Primitives.ToggleButton.IsCheckedProperty, false);
        Require(!fields.IsExpanded, "collapse from group header");
        toggle.SetCurrentValue(System.Windows.Controls.Primitives.ToggleButton.IsCheckedProperty, true);
        Require(fields.IsExpanded, "expand from group header");
        var row = (Button)rows.ItemTemplate.LoadContent();
        row.DataContext = rows.Items[0];
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        Require(AutomationProperties.GetName(row) == "id · INT" && (string)row.ToolTip == "id · INT", "field identity");
        row.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        view.ConnectionName = "Fixture_alias";
        Require(Header("connection") == "Fixture_alias" && pages.Visibility == Visibility.Collapsed &&
            ((FrameworkElement)view.FindName("ColumnDetail")).Visibility == Visibility.Visible, "late alias in detail");
        ((Button)Find(view, "inspector.column.back")!).RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        Require(pages.Visibility == Visibility.Visible && calls == before, "detail round trip without reads");
        display.SetLanguage("zh");
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        Require(Header("type") == display.Text("object_tree.kind_table"), "localized identity");
        Require((string)refresh.Header == display.Text("inspector.refresh"), "localized refresh");
        display.SetLanguage("en");
        refresh.RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        while (rows.Items.Count != 2) await Task.Delay(5, token);
        Require(calls == before + 1 && Header("connection") == "Fixture_alias", "refresh exactly once");
        var longName = new string('t', 200);
        view.Select(Other with { Schema = "other_schema", Name = longName }, true);
        while (rows.Items.Count != 2) await Task.Delay(5, token);
        Require(Header("name") == longName && (string)Find(view, "inspector.header.name")!.ToolTip == longName &&
            Header("catalog") == Other.Catalog && Header("schema") == "other_schema" &&
            Header("connection") == "Fixture_alias", "preview namespace");
        ((Button)view.FindName("Restore")).RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        while (rows.Items.Count != 2) await Task.Delay(5, token);
        Require(Header("catalog") == Table.Catalog && Header("schema") == null, "restored namespace");

        // inspector.object.ddl, inspector.object.ddl.copy, inspector.object.ddl.enlarge.
        // Inject an in-memory writer. Never touch the desktop clipboard.
        async Task<ISqlEditor> ReadyDefinition()
        {
            FrameworkElement? ddl;
            while ((ddl = Find(view, "inspector.object.ddl"))?.Visibility != Visibility.Visible)
                await Task.Delay(5, token);
            var pane = ((ContentControl)view.FindName("Definition")).Content;
            var editor = (ISqlEditor)pane.GetType().GetField("editor", BindingFlags.Instance | BindingFlags.NonPublic)!
                .GetValue(pane)!;
            Require(editor.Mode == SqlEditorMode.ReadOnly && editor.Position is { Length: 0, Caret: 0 } &&
                !ddl.IsKeyboardFocusWithin && !ApplicationCommands.Copy.CanExecute(null, ddl),
                "fresh DDL has no selection or copy target");
            Require(Find(view, "inspector.object.ddl.copy") is Button { IsEnabled: true } &&
                Find(view, "inspector.object.ddl.enlarge") is Button { IsEnabled: true },
                "raw copy and independent snapshot available without selection");
            return editor;
        }
        void OpenDefinition() => ((RadioButton)Find(view, "inspector.pane_switch.ddl")!).IsChecked = true;
        OpenDefinition();
        var first = await ReadyDefinition();
        first.Select(first.Capture().Raw.IndexOf("TABLE", StringComparison.Ordinal), "TABLE".Length);
        var selection = first.Position;
        var definition = ((ContentControl)view.FindName("Definition")).Content;
        string? copied = null;
        Action<string> capture = text => copied = text;
        var copy = definition.GetType().GetMethod("CopyRaw", BindingFlags.Instance | BindingFlags.NonPublic,
            null, [typeof(Action<string>)], null);
        Require(copy != null, "raw copy writer");
        copy!.Invoke(definition, [capture]);
        Require(copied == Raw && first.IsCurrent(selection), "copy full source independently of selection and formatting");
        var body = Find(view, "inspector.object.ddl")!;
        var input = (FrameworkElement)body.GetType().GetProperty("TextArea")!.GetValue(body)!;
        display.SetLanguage("zh");
        display.SetTheme("light");
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        Require(first.IsCurrent(selection) && ApplicationCommands.Copy.CanExecute(null, input),
            "manual DDL selection survives resource changes");
        Require(AutomationProperties.GetName(body) == display.Text("inspector.synthesized_ddl_text") &&
            AutomationProperties.GetName(input) == AutomationProperties.GetName(body), "localized DDL input");
        display.SetLanguage("en");
        display.SetTheme("dark");
        refresh.RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        var refreshed = await ReadyDefinition();
        refreshed.Select(0, 6);
        view.Select(Table with { Name = "t_first" });
        while (rows.Items.Count != 2) await Task.Delay(5, token);
        OpenDefinition();
        var switched = await ReadyDefinition();
        Require(switched.Capture().Raw.Contains("t_first"), "new object definition");
        Console.WriteLine("PASS inspector.object.ddl: open, selection, complete raw copy, localization, refresh and object switch");
        view.Select(null);
        Require(more.Visibility == Visibility.Collapsed && Header("connection") == null, "empty inspector");
        view.Select(Table);
        while (rows.Items.Count != 2) await Task.Delay(5, token);
        Console.WriteLine("PASS inspector: identity, alias, More refresh, column detail, preview and restore");
    }

    private async Task Check(MetadataReader reader)
    {
        using var model = new InspectionSession(reader, "sqlite");
        await model.SelectAsync(Table);
        await model.SelectAsync(Other);
        Require(calls == 0, "hidden");
        await model.SetVisibleAsync(true);
        await model.SelectAsync(Other);
        Require(calls == 1 && model.Columns?.Target == Other, "resume latest and deduplicate");
        var first = model.SelectAsync(Table with { Name = "slow" });
        await started.Task;
        await model.SetVisibleAsync(false);
        Require(delayedToken.IsCancellationRequested, "cancellation");
        await model.SelectAsync(Table);
        late.SetResult(new GetColumnsResponse());
        await first;
        Require(model.Columns == null && calls == 2, "late reply");
        await model.SetVisibleAsync(true);
        await model.SetPageAsync(true);
        var snapshot = model.Definition!;
        Require(snapshot.Source.Raw == Raw && snapshot.Source.SourceDetail == "fixture" &&
            !snapshot.Source.Exact && snapshot.Source.GeneratorVersion == "v7" &&
            snapshot.Display == "CREATE TABLE t (\n    id INT,\n    x TEXT\n)", "ABI and raw split");
        await model.SelectAsync(Other, true);
        Require(!model.Ddl && model.Columns?.Target == Other && model.Definition == null, "preview");
        await model.RestoreAsync();
        Require(model.Ddl && model.Definition?.Source.Target == Table && calls == 6, "restore");
        await model.SetPageAsync(false);
        Require(model.Columns?.Target == Table && calls == 7, "read again");
        await model.SelectAsync(Table with { Name = "big", Kind = MetadataKind.Trigger });
        Require(model.Definition?.Display.Length == 65537 &&
            model.Definition.Display == model.Definition.Source.Raw, "refused formatting");
        await model.SelectAsync(Table with { SessionId = "different" });
        Require(model.Columns == null && model.Definition == null && calls == 8, "foreign session");
        await model.SelectAsync(null);
        Require(model.Target == null && snapshot.Source.Raw == Raw, "disconnect");
        Console.WriteLine("PASS inspector: hidden, cancellation, identity, preview, restore, raw, ABI, fallback, disconnect");
    }

    private int Show(MetadataReader reader)
    {
        var app = new Application();
        using var display = new DisplayService(app, new(Language: "en"));
        using var view = new InspectorView(reader, "sqlite");
        var panel = new DockPanel();
        var window = new Window { Content = panel, Title = "Synthetic Inspector" };
        AutomationProperties.SetAutomationId(window, "qa.inspection");
        void Add(string id, Action run)
        {
            var button = new Button { Content = id };
            AutomationProperties.SetAutomationId(button, id);
            button.Click += (_, _) => run();
            DockPanel.SetDock(button, Dock.Top);
            panel.Children.Add(button);
        }
        Add("qa.preview", () => view.Select(Other, true));
        Add("qa.disconnect", () => view.Select(null));
        panel.Children.Add(view);
        view.Select(Table);
        view.SetVisible(true);
        app.Run(window);
        return calls == 4 ? 0 : 1;
    }

    private static void Require(bool condition, string step)
    {
        if (!condition) throw new InvalidOperationException(step);
    }

    internal bool EmptyTemp { get; set; }
    internal bool SchemaFixture { get; set; }
    internal int CatalogCount { get; set; } = 4;
    internal bool RootPaging { get; set; }
    internal Task? ChildGate { get; set; }
    internal Task? InspectionGate { get; set; }
    internal string TableName { get; set; } = "t_first";

    public override AsyncUnaryCall<TResponse> AsyncUnaryCall<TRequest, TResponse>(
        Method<TRequest, TResponse> method, string? host, CallOptions options, TRequest request)
    {
        Interlocked.Increment(ref calls);
        async Task<TResponse> Reply()
        {
            object value;
            if (SchemaFixture && request is ListNodesRequest nested)
            {
                var reply = new ListNodesResponse { Page = new() };
                var root = string.IsNullOrEmpty(nested.Parent?.Name);
                var schemas = nested.Filter?.Kinds.Contains(ObjectKind.Schema) == true;
                if (!root) await (ChildGate ?? Task.Delay(15)).WaitAsync(options.CancellationToken);
                bool more = root && nested.Page.PageToken == "next";
                if (root && RootPaging && !more) reply.Page.NextPageToken = "next";
                for (int i = more ? CatalogCount : 0; i < (root ? CatalogCount + (more ? 1 : 0) : 1); i++)
                {
                    var name = root ? "catalog" + i : schemas ? "public" : "item";
                    reply.Nodes.Add(new ObjectNode { DisplayName = name, Reference = new ObjectRef
                    {
                        SessionId = Table.SessionId, Name = name,
                        Catalog = root ? "" : nested.Parent!.Kind == ObjectKind.Catalog
                            ? nested.Parent.Name : nested.Parent.Catalog,
                        Schema = !root && nested.Parent!.Kind == ObjectKind.Schema ? nested.Parent.Name : "",
                        Kind = root ? ObjectKind.Catalog : schemas ? ObjectKind.Schema :
                            nested.Filter!.Kinds.First()
                    } });
                }
                value = reply;
            }
            else if (request is ListNodesRequest nodes)
            {
                var catalog = nodes.Parent.Name == "";
                var isView = nodes.Filter?.Kinds.Contains(ObjectKind.View) == true;
                var name = catalog ? "main" : isView ? "v_first" : TableName;
                if (isView) await Task.Delay(30);
                var reply = new ListNodesResponse
                {
                    Page = new(),
                    Nodes = { new ObjectNode { DisplayName = name, Reference = new ObjectRef
                    {
                        SessionId = Table.SessionId, Name = name, Catalog = catalog ? "" : "main",
                        Kind = catalog ? ObjectKind.Catalog : isView ? ObjectKind.View : ObjectKind.Table
                    } } }
                };
                if (EmptyTemp && catalog)
                    reply.Nodes.Add(new ObjectNode { DisplayName = "temp", Reference = new ObjectRef
                    {
                        SessionId = Table.SessionId, Name = "temp", Kind = ObjectKind.Catalog
                    } });
                if (EmptyTemp && nodes.Parent.Name == "temp") reply.Nodes.Clear();
                value = reply;
            }
            else if (request is GetColumnsRequest columns)
            {
                if (InspectionGate is { } gate) await gate;
                Require(!columns.RequireNoTransaction && columns.Object.SessionId == Table.SessionId, "identity");
                if (columns.Object.Name == "slow")
                {
                    delayedToken = options.CancellationToken;
                    started.SetResult();
                    value = await late.Task;
                }
                else value = new GetColumnsResponse
                {
                    Columns = { new ColumnMeta { Name = "id", Type = new() { OriginalTypeName = "INT" } },
                        new ColumnMeta { Name = "x", Type = new() { OriginalTypeName = "TEXT" } } }
                };
            }
            else if (request is GetDdlRequest ddl)
            {
                if (InspectionGate is { } gate) await gate;
                Require(ddl.Object.Catalog == "main", "catalog");
                value = new GetDdlResponse { Source = DdlSource.Synthesized, SourceDetail = "fixture",
                    GeneratorVersion = "v7", Ddl = ddl.Object.Name switch
                    {
                        "big" => new string('x', 65537),
                        "t_first" => "CREATE TABLE t_first (id INTEGER PRIMARY KEY, label TEXT NOT NULL);",
                        _ => Raw
                    } };
            }
            else throw new InvalidOperationException();
            return (TResponse)value;
        }
        return new(Reply(), Task.FromResult(new Grpc.Core.Metadata()), () => Status.DefaultSuccess, () => new(), () => { });
    }

    public override TResponse BlockingUnaryCall<TRequest, TResponse>(Method<TRequest, TResponse> method,
        string? host, CallOptions options, TRequest request) => throw new NotSupportedException();
    public override AsyncClientStreamingCall<TRequest, TResponse> AsyncClientStreamingCall<TRequest, TResponse>(
        Method<TRequest, TResponse> method, string? host, CallOptions options) => throw new NotSupportedException();
    public override AsyncServerStreamingCall<TResponse> AsyncServerStreamingCall<TRequest, TResponse>(
        Method<TRequest, TResponse> method, string? host, CallOptions options, TRequest request) => throw new NotSupportedException();
    public override AsyncDuplexStreamingCall<TRequest, TResponse> AsyncDuplexStreamingCall<TRequest, TResponse>(
        Method<TRequest, TResponse> method, string? host, CallOptions options) => throw new NotSupportedException();
}

global using System;
global using System.Linq;
global using System.Threading;
global using System.Threading.Tasks;
using System.Collections.Generic;
using System.Reflection;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Media;
using Grpc.Core;
using Sqarvo.Core.Editor;
using Sqarvo.Common.V1;
using Sqarvo.Desktop.Display;
using Sqarvo.Desktop.Browser;
using System.Windows.Threading;
using System.Windows.Input;
using InputKey = System.Windows.Input.Key;
using Sqarvo.Desktop.Inspection;
using Sqarvo.Infrastructure.Metadata;
using Sqarvo.Services.V1;

// Call the real generated client and reader with synthetic in-memory responses only.
internal sealed class Host : CallInvoker
{
    private static readonly MetadataObject Table = new("fixture", "main", "", "t", MetadataKind.Table);
    private static readonly MetadataObject Other = Table with { Catalog = "temp" };
    private static readonly string LongColumn = "parcel_" + new string('x', 180);
    private static readonly string LongType = "DECIMAL(38, 12) " + new string('a', 100);
    private static readonly string[] OrderFields = ["id", LongColumn, "account_id", "region", "status", "created_at",
        "updated_at", "quantity", "amount", "currency", "discount", "tax", "shipping", "total", "paid", "notes"];
    private static string OrderType(string name) => name is "id" or "account_id" or "quantity" or "paid" ? "INTEGER" :
        name is "amount" or "discount" or "tax" or "shipping" or "total" ? "NUMERIC" : "TEXT";
    private const string Raw = "CREATE TABLE t(id INT,x TEXT)";
    private readonly TaskCompletionSource<object> late = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly TaskCompletionSource started = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private int calls;
    private int keyCalls, childCalls;
    internal int Requests => Volatile.Read(ref calls) + Volatile.Read(ref keyCalls) + Volatile.Read(ref childCalls);
    internal bool Materialized { get; set; }
    internal TaskCompletionSource? ColumnsStarted { get; set; }
    private Func<GetPrimaryKeyRequest, Task<GetPrimaryKeyResponse>>? keyRead;
    private Func<ListNodesRequest, Task<ListNodesResponse>>? childRead;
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
                await InspectorActions(view, display, session, limit.Token);
                await new Host().CheckStructure(display, limit.Token);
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

    internal static FrameworkElement? Find(DependencyObject parent, string id) =>
        Descendants<FrameworkElement>(parent).FirstOrDefault(child => AutomationProperties.GetAutomationId(child) == id);

    private static IEnumerable<T> Descendants<T>(DependencyObject parent) where T : FrameworkElement
    {
        foreach (var child in LogicalTreeHelper.GetChildren(parent).OfType<FrameworkElement>())
        {
            if (child is T match) yield return match;
            foreach (var nested in Descendants<T>(child)) yield return nested;
        }
    }

    // inspector.header, inspector.object.info, inspector.object.info.more, inspector.object.info.refresh,
    // inspector.object.info.columns.row, inspector.column.back, inspector.pane_switch.
    // Use the detached menu item directly. Opening a popup requires an interactive desktop.
    private async Task InspectorActions(InspectorView view, DisplayService display, object session, CancellationToken token)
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
        // inspector.object.info, inspector.field. A reference and a column count are not table facts.
        void NoBasicFacts()
        {
            Require(!Descendants<Expander>(view).Any(group => group.Visibility == Visibility.Visible &&
                    Equals(group.Header, display.Text("inspector.section_basic"))) &&
                !Descendants<TextBox>(view).Any(box => AutomationProperties.GetLabeledBy(box) is TextBlock label &&
                    (label.Text == display.Text("inspector.fact_driver") ||
                     label.Text == display.Text("inspector.fact_loaded_rows"))),
                "omit the entire basic group without object facts");
        }
        NoBasicFacts();
        Require(fields.IsExpanded && (string)fields.Tag == "2", "initial fields and count");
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
        Require(calls == before, "opening detail uses the loaded columns");
        var gate = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        InspectionGate = gate.Task;
        var identity = Find(view, "inspector.header");
        var detail = (ScrollViewer)view.FindName("Detail");
        var nameBox = Descendants<TextBox>(detail).Single(box => box.Text == "id");
        nameBox.SelectAll();
        refresh.RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        while (calls == before) await Task.Delay(5, token);
        Require(pages.Visibility == Visibility.Collapsed && nameBox.SelectedText == "id" &&
            Descendants<TextBox>(detail).Contains(nameBox), "pending refresh keeps the field detail active");
        InspectionGate = null;
        gate.SetResult();
        while (rows.Items.Count != 2 || fields.Tag is not "2") await Task.Delay(5, token);
        Require(ReferenceEquals(identity, Find(view, "inspector.header")) && pages.Visibility == Visibility.Collapsed &&
            Descendants<TextBox>(detail).Contains(nameBox) && nameBox.SelectedText == "id" && calls == before + 1,
            "unchanged field refresh preserves identity and selected text");
        before = calls;
        ((Button)Find(view, "inspector.column.back")!).RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        Require(pages.Visibility == Visibility.Visible && calls == before, "detail round trip without reads");
        display.SetLanguage("zh");
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        Require(Header("type") == display.Text("object_tree.kind_table"), "localized identity");
        Require((string)refresh.Header == display.Text("inspector.refresh"), "localized refresh");
        display.SetLanguage("en");
        identity = Find(view, "inspector.header");
        refresh.RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        while (rows.Items.Count != 2 || fields.Tag is not "2") await Task.Delay(5, token);
        Require(calls == before + 1 && Header("connection") == "Fixture_alias" &&
            ReferenceEquals(identity, Find(view, "inspector.header")), "refresh exactly once without replacing identity");
        var longName = new string('t', 200);
        view.Select(Other with { Schema = "other_schema", Name = longName }, true);
        while (rows.Items.Count != 2) await Task.Delay(5, token);
        Require(Header("name") == longName && (string)Find(view, "inspector.header.name")!.ToolTip == longName &&
            Header("catalog") == Other.Catalog && Header("schema") == "other_schema" &&
            Header("connection") == "Fixture_alias", "preview namespace");
        Require(AutomationProperties.GetHelpText(Find(view, "inspector.header")!) == "Fixture_alias / temp / other_schema",
            "full preview path available to assistive technology");
        Require(Equals(Find(view, "inspector.header.connection")!.ToolTip, "Fixture_alias / temp / other_schema"),
            "full preview path in the connection tooltip");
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
        view.Select(Other, true);
        while (rows.Items.Count != 2) await Task.Delay(5, token);
        Require(Find(view, "inspector.pane_switch.info") is RadioButton { IsChecked: true } &&
            Header("catalog") == Other.Catalog, "preview starts on its own info page");
        ((Button)Find(view, "inspector.header.restore")!).RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        await ReadyDefinition();
        Require(Find(view, "inspector.pane_switch.ddl") is RadioButton { IsChecked: true } &&
            Header("catalog") == Table.Catalog, "restoring the original target remembers DDL");
        view.Select(Table with { Name = "t_first" });
        while (rows.Items.Count != 2) await Task.Delay(5, token);
        OpenDefinition();
        var switched = await ReadyDefinition();
        Require(switched.Capture().Raw.Contains("t_first"), "new object definition");
        Console.WriteLine("PASS inspector.object.ddl: open, selection, complete raw copy, localization, refresh and object switch");

        // inspector.catalog, inspector.empty, inspector.header, inspector.field.
        var temp = new MetadataObject(Table.SessionId, "", "", "temp", MetadataKind.Catalog);
        var main = temp with { Name = "main" };
        var status = (TextBlock)view.FindName("Status");
        void CheckCleared()
        {
            Require(rows.Items.Count == 0 && fields.Tag == null && fields.Visibility == Visibility.Collapsed &&
                pages.Visibility == Visibility.Collapsed && ((ContentControl)view.FindName("Definition")).Content == null &&
                ((ScrollViewer)view.FindName("Detail")).Content == null && status.Visibility == Visibility.Collapsed,
                "no previous columns, field detail, definition, count or status");
        }
        before = calls;
        view.Select(temp);
        CheckCleared();
        Require(Header("name") == "temp" && Header("type") == display.Text("object_tree.kind_catalog") &&
            Header("connection") == "Fixture_alias" && Header("catalog") == null, "empty database identity");
        var overview = (Expander)Find(view, "inspector.catalog")!;
        Require(overview is { Visibility: Visibility.Collapsed }, "unknown counts omitted");
        var update = typeof(InspectorView).GetMethod("UpdateCatalogCounts", BindingFlags.Instance | BindingFlags.NonPublic)!;
        void Counts(MetadataObject target, int? tables, int? views, bool complete) =>
            update.Invoke(view, [target, tables, views, complete]);
        TextBox? ValueBox(string key) => ((Grid)overview.Content).Children.OfType<TextBox>()
            .SingleOrDefault(box => box.IsReadOnly && AutomationProperties.GetLabeledBy(box) is TextBlock label &&
                label.Text == display.Text(key));
        string? Fact(string key) => ValueBox(key)?.Text;
        Counts(temp, 0, null, true);
        Require(!overview.IsExpanded && overview.Visibility == Visibility.Visible &&
            (string)overview.Header == display.Text("inspector.section_overview"), "known catalog overview");
        overview.IsExpanded = true;
        ValueBox("inspector.label_tables_count")!.SelectAll();
        view.Select(temp);
        Counts(temp, 0, null, true);
        Counts(main, 12, 3, false);
        Require(overview.IsExpanded && ValueBox("inspector.label_tables_count")?.SelectedText == "0" &&
            Fact("inspector.label_views_count") == null && Fact("inspector.label_count_note") == null,
            "known zero, unknown views and late counts from another catalog");
        display.SetLanguage("zh");
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        Require(Fact("inspector.label_tables_count") == display.Text("inspector.value_count").Replace("{n}", "0") &&
            Header("type") == display.Text("object_tree.kind_catalog"), "live localized catalog facts");
        view.Select(main);
        Counts(main, 100, 0, false);
        Require(!overview.IsExpanded && Fact("inspector.label_count_note") == display.Text("inspector.count_note_body") &&
            Fact("inspector.label_views_count") == display.Text("inspector.value_count").Replace("{n}", "0"),
            "partial counts identified");
        Counts(main, 101, 0, true);
        Require(Fact("inspector.label_count_note") == null &&
            Fact("inspector.label_tables_count") == display.Text("inspector.value_count").Replace("{n}", "101"),
            "completed counts replace partial facts");
        var schema = main with { Kind = MetadataKind.Schema, Name = "public", Catalog = "main" };
        view.Select(schema);
        Counts(main, 1, 0, true);
        Require(Header("name") == schema.Name && Header("catalog") == schema.Catalog && Header("schema") == null &&
            overview.Visibility == Visibility.Collapsed && overview.Content == null, "schema identity without old counts");
        display.SetLanguage("en");
        view.Select(null);
        Counts(schema, 0, 0, true);
        CheckCleared();
        Require(more.Visibility == Visibility.Collapsed && Header("connection") == null && Header("name") == null &&
            overview.Content == null && calls == before, "empty inspector, local facts only");
        Console.WriteLine("PASS inspector.catalog: identity, known zero, partial, localized and obsolete counts, no RPC");

        // inspector.object.info.columns, inspector.object.info.status, inspector.state.
        var pending = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        InspectionGate = pending.Task;
        var read = (Task)session.GetType().GetMethod("SelectAsync", BindingFlags.Instance | BindingFlags.NonPublic)!
            .Invoke(session, [Table, false])!;
        while (calls == before) await Task.Delay(5, token);
        Require(status.Text == display.Text("inspector.info_loading") && fields.Visibility == Visibility.Collapsed &&
            fields.Tag == null, "loading is not a known empty field list");
        NoBasicFacts();
        view.Select(temp);
        InspectionGate = null;
        pending.SetResult();
        await read.WaitAsync(token);
        CheckCleared();
        Require(Header("name") == "temp", "late field response cannot replace a catalog");
        view.Select(Table with { Name = "empty_fields", Kind = MetadataKind.View });
        while (fields.Tag == null) await Task.Delay(5, token);
        NoBasicFacts();
        Require((string)fields.Header == display.Text("inspector.section_output_columns") && (string)fields.Tag == "0" &&
            rows.Items.Count == 0 && fields.Visibility == Visibility.Visible &&
            view.FindName("EmptyFields") is TextBlock { Visibility: Visibility.Visible } empty &&
            empty.Text == display.Text("inspector.note_empty_columns"), "successful empty view fields");
        view.Select(Table with { Name = "denied_fields" });
        while (status.Text == display.Text("inspector.info_loading")) await Task.Delay(5, token);
        string Denied() => display.Text("data_page.err_permission_denied_head") + "（metadata.permission_denied）";
        Require(status.Text == Denied() && status.Visibility == Visibility.Visible &&
            fields.Visibility == Visibility.Collapsed && fields.Tag == null, "failed read has no count");
        NoBasicFacts();
        display.SetLanguage("zh");
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        Require(status.Text == Denied(), "localized failure with stable code only");
        display.SetLanguage("en");
        view.Select(Table);
        while (rows.Items.Count != 2) await Task.Delay(5, token);
        Require(status.Visibility == Visibility.Collapsed && status.Text == "" && fields.Tag is "2",
            "fields recover after failure");
        row.DataContext = rows.Items[1];
        row.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        Require(((ScrollViewer)view.FindName("Detail")).Content != null, "field open before namespace switch");
        view.Select(temp);
        row.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        CheckCleared();
        view.Select(Table);
        while (rows.Items.Count != 2) await Task.Delay(5, token);
        Require(pages.Visibility == Visibility.Visible, "return without re-entering old field");
        Console.WriteLine("PASS inspector.object.info.columns: pending, late, empty, permission failure and recovery");
        Console.WriteLine("PASS inspector: absent table/view facts, identity, alias, detail refresh, preview and restore");
        await CheckFieldTypes(view, display, rows, (Button)Find(view, "inspector.column.back")!, token);
        await CheckLargeFieldList(view, display, rows, refresh, token);
        view.Select(Table);
        while (rows.Items.Count != 2) await Task.Delay(5, token);
    }

    // inspector.object.info.columns.row, inspector.column, inspector.field, inspector.column.back.
    private async Task CheckFieldTypes(InspectorView view, DisplayService display, ListBox rows, Button back,
        CancellationToken token)
    {
        view.Select(Table with { Name = "field_types" });
        while (rows.Items.Count != 6) await Task.Delay(5, token);
        int before = calls;
        var detail = (ScrollViewer)view.FindName("Detail");
        var row = (Button)rows.ItemTemplate.LoadContent();
        row.Resources.MergedDictionaries.Add(Application.Current.Resources);
        string? Fact(string key) => Descendants<TextBox>(detail).SingleOrDefault(box => box.IsReadOnly &&
            AutomationProperties.GetLabeledBy(box) is TextBlock label && label.Text == display.Text(key))?.Text;

        async Task Check(string name, string? expected)
        {
            var column = rows.Items.OfType<MetadataColumn>().Single(c => c.Name == name);
            row.DataContext = column;
            await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
            void CheckRowAndDetail()
            {
                var type = expected ?? display.Text("data_page.type_fallback_unknown");
                var title = $"{name} · {type}";
                Require(Descendants<TextBlock>(row).Any(text => text.Text == type), $"field type text for {name}");
                Require(AutomationProperties.GetName(row) == title && (string)row.ToolTip == title,
                    $"field type in accessible name and tooltip for {name}");
                Require(ReferenceEquals(row.DataContext, column) && Fact("inspector.column_label_name") == name &&
                    Fact("inspector.column_label_type") == type, $"field identity and type detail for {name}");
            }
            row.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            CheckRowAndDetail();
            if (expected == null)
            {
                foreach (var language in new[] { "zh", "en" })
                {
                    display.SetLanguage(language);
                    await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
                    CheckRowAndDetail();
                }
            }
            back.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        }
        await Check("untyped", "binary");
        await Check("blank", "datetime");
        await Check(LongColumn, LongType);
        await Check("unknown", null);
        await Check("unsupported", "unsupported");
        await Check("declared", " VaRcHaR(32) ");
        Require(calls == before, "field type and language changes reuse the original metadata");
        Console.WriteLine("PASS inspector field types: long name/type, blank, unknown en/zh/en, unsupported, verbatim and no reread");
    }

    // inspector.object.info.columns, inspector.object.info.columns.row, inspector.column, inspector.state.
    private async Task CheckLargeFieldList(InspectorView view, DisplayService display, ListBox rows,
        MenuItem refresh, CancellationToken token)
    {
        fieldCount = 512;
        view.Select(Table with { Name = "many_fields" });
        while (rows.Items.Count != fieldCount) await Task.Delay(5, token);
        var size = (Size)view.FindResource("layout_reference_window");
        async Task Layout()
        {
            view.Measure(size);
            view.Arrange(new Rect(size));
            await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        }
        await Layout();
        var containers = rows.ItemContainerGenerator;
        var last = fieldCount - 1;
        Require(containers.ContainerFromIndex(0) != null && containers.ContainerFromIndex(last) == null,
            "long field list realizes only the visible range and cache");
        var lastColumn = (MetadataColumn)rows.Items[last];
        rows.ScrollIntoView(lastColumn);
        while (containers.ContainerFromIndex(last) == null)
        {
            token.ThrowIfCancellationRequested();
            await Layout();
        }
        var item = (ListBoxItem)containers.ContainerFromIndex(last);
        Require(ReferenceEquals(item.DataContext, lastColumn), "scrolling realizes the requested field");
        // Detached ScrollIntoView can realize a transient container before scrolling the viewport.
        // Complete an explicit End command before sampling the container for refresh.
        rows.SelectedIndex = last;
        var scroll = FindVisual<ScrollViewer>(rows)!;
        scroll.ScrollToEnd();
        await Layout();
        await Layout();
        item = containers.ContainerFromIndex(last) as ListBoxItem ??
            throw new InvalidOperationException("last container remains realized after selection settles");
        await RepeatRefresh(refresh, (Expander)view.FindName("Fields"), token);
        await Layout();
        Require(rows.SelectedIndex == last, $"repeated refresh retains virtualized selection, got {rows.SelectedIndex}");
        Require(ReferenceEquals(rows.Items[last], lastColumn), "repeated refresh retains virtualized field object");
        Require(ReferenceEquals(containers.ContainerFromIndex(last), item),
            $"repeated refresh retains last container, realized={containers.ContainerFromIndex(last) != null}");
        var row = (Button)rows.ItemTemplate.LoadContent();
        row.DataContext = item.DataContext;
        row.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        var detail = (ScrollViewer)view.FindName("Detail");
        Require(Descendants<TextBox>(detail).Any(box => box.Text == lastColumn.Name), "last field detail");
        InspectionGate = Task.FromException(new RpcException(new Status(StatusCode.Unavailable, "fixture")));
        refresh.RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        var status = (TextBlock)Find(view, "inspector.state")!;
        while (status.Text == display.Text("inspector.info_loading")) await Task.Delay(5, token);
        InspectionGate = null;
        Require(status.Text.Contains(display.Text("inspector.not_updated")) &&
            status.Text.Contains(display.Text("data_page.err_unavailable_head")) &&
            Descendants<TextBox>(detail).Any(box => box.Text == lastColumn.Name),
            "failed detail refresh identifies the retained snapshot");
        fieldCount--;
        refresh.RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        while (rows.Items.Count != fieldCount) await Task.Delay(5, token);
        Require(detail.Content == null && Find(view, "inspector.pane_switch")?.Visibility == Visibility.Visible &&
            status.Visibility == Visibility.Visible &&
            status.Text == display.Text("inspector.state_column_gone_head"),
            "removed field clears detail and restores the refreshed parent");
        // Use the actual button generated by the refreshed, virtualized list.
        int before = calls;
        await Layout();
        rows.ScrollIntoView(rows.Items[0]);
        await Layout();
        var first = containers.ContainerFromIndex(0) is ListBoxItem firstItem
            ? FindVisual<Button>(firstItem, "inspector.object.info.columns.row") : null;
        Require(first != null && AutomationProperties.GetName(first) == "field_0 · TEXT" &&
            ReferenceEquals(first.DataContext, rows.Items[0]), "realized first field after removal");
        first!.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        foreach (var language in new[] { "en", "zh", "en" })
        {
            display.SetLanguage(language);
            await Layout();
            Require(view.FindName("ColumnDetail") is FrameworkElement { Visibility: Visibility.Visible } &&
                Descendants<TextBox>(detail).Any(box => box.Text == "field_0" &&
                    AutomationProperties.GetLabeledBy(box) is TextBlock label && label.Text == display.Text("inspector.column_label_name")),
                $"valid field detail after removal ({language})");
            Require(status.Visibility == Visibility.Collapsed && status.Text == "",
                $"previous removal notice cleared ({language}), got {status.Visibility} '{status.Text}'");
        }
        Require(calls == before, "opening a surviving field and changing language reuse refreshed columns");
        Console.WriteLine("PASS inspector fields: virtualization, failed refresh, removal and valid detail without stale status en/zh/en");
    }

    private static T? FindVisual<T>(DependencyObject parent, string? id = null) where T : FrameworkElement
    {
        if (parent is T match && (id == null || AutomationProperties.GetAutomationId(match) == id)) return match;
        for (int i = 0; i < VisualTreeHelper.GetChildrenCount(parent); i++)
            if (FindVisual<T>(VisualTreeHelper.GetChild(parent, i), id) is { } item) return item;
        return null;
    }

    // inspector.object.info.refresh. Hold the first read across the second menu activation.
    private async Task RepeatRefresh(MenuItem refresh, Expander fields, CancellationToken token, Action? pending = null)
    {
        var gate = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        int before = calls;
        object count = fields.Tag;
        InspectionGate = gate.Task;
        try
        {
            refresh.RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
            while (calls == before) await Task.Delay(5, token);
            Require(fields.Tag == null, "no total during refresh");
            pending?.Invoke();
            refresh.RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        }
        finally
        {
            InspectionGate = null;
            gate.SetResult();
        }
        while (!Equals(fields.Tag, count)) await Task.Delay(5, token);
        Require(calls == before + 2, "exactly two column reads for two refresh commands");
    }

    private sealed class DetachedSource : PresentationSource
    {
        public override Visual RootVisual { get; set; } = null!;
        public override bool IsDisposed => false;
        protected override CompositionTarget GetCompositionTargetCore() => null!;
    }

    // inspector.pane_switch.info, inspector.pane_switch.ddl. WPF completes navigation
    // outside the detached tree. Check routing here, without faking a focus transfer.
    private static bool RouteKey(ButtonBase button, InputKey key, bool release = false)
    {
        var input = new KeyEventArgs(Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, key);
        input.RoutedEvent = release ? Keyboard.PreviewKeyUpEvent : Keyboard.PreviewKeyDownEvent;
        button.RaiseEvent(input);
        input.RoutedEvent = release ? Keyboard.KeyUpEvent : Keyboard.KeyDownEvent;
        button.RaiseEvent(input);
        return input.Handled;
    }

    private static void PointerPreview(ButtonBase button)
    {
        foreach (var action in new[] { Mouse.PreviewMouseDownEvent, Mouse.PreviewMouseUpEvent })
        {
            var input = new MouseButtonEventArgs(Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left)
                { RoutedEvent = action };
            button.RaiseEvent(input);
            Require(!input.Handled, "inspector leaves pointer activation to the native button");
        }
    }

    // No HWND or pointer capture. Exercise the toggle after the preview pair.
    private static void Activate(ToggleButton button)
    {
        PointerPreview(button);
        typeof(ToggleButton).GetMethod("OnClick", BindingFlags.Instance | BindingFlags.NonPublic)!.Invoke(button, null);
    }

    private static void PressSpace(RadioButton button)
    {
        int clicks = 0;
        void CountClick(object sender, RoutedEventArgs e) => clicks++;
        button.Click += CountClick;
        Require(RouteKey(button, InputKey.Space) && WorkspaceFocus.GetKeyboardInput(button), "keyboard press on page");
        RouteKey(button, InputKey.Space, release: true);
        button.Click -= CountClick;
        // Without an HWND there is no native capture to release on Space up.
        button.RaiseEvent(new MouseEventArgs(Mouse.PrimaryDevice, Environment.TickCount)
            { RoutedEvent = Mouse.LostMouseCaptureEvent });
        Require(clicks == 1 && !button.IsPressed && button.IsChecked == true, $"Space activates {button.Name} once");
    }

    // inspector.pane_switch, inspector.object.info.columns, inspector.object.info.columns.row.
    // Exercise the local input mode without changing the desktop's keyboard focus.
    private static void CheckInputMode(ButtonBase button)
    {
        void FocusEvent(bool enter) => button.RaiseEvent(new KeyboardFocusChangedEventArgs(
            Keyboard.PrimaryDevice, Environment.TickCount, enter ? null : button, enter ? button : null)
            { RoutedEvent = enter ? Keyboard.GotKeyboardFocusEvent : Keyboard.LostKeyboardFocusEvent });

        // Expander and ListBox can handle bubbling arrows. Check the preview here,
        // and exercise both phases separately on the radio buttons.
        void Preview(InputKey key)
        {
            var input = new KeyEventArgs(Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, key)
                { RoutedEvent = Keyboard.PreviewKeyDownEvent };
            button.RaiseEvent(input);
            Require(!input.Handled && WorkspaceFocus.GetKeyboardInput(button), $"keyboard preview on {button.Name}");
        }

        FocusEvent(true);
        Preview(InputKey.Right);
        PointerPreview(button);
        Require(!WorkspaceFocus.GetKeyboardInput(button), "same button switches to pointer without focus loss");
        Preview(InputKey.Left);
        FocusEvent(false);
        Require(!WorkspaceFocus.GetKeyboardInput(button), "leaving resets the input mode");
        FocusEvent(true);
        Require(WorkspaceFocus.GetKeyboardInput(button) == (InputManager.Current.MostRecentInputDevice is KeyboardDevice),
            "focus entry samples the incoming device");
        FocusEvent(false);
    }

    private static GetPrimaryKeyResponse Key(string table)
    {
        var key = new GetPrimaryKeyResponse();
        if (table == "team_roles")
        {
            key.Columns.Add(new PrimaryKeyColumn { Name = "team_id", Position = 2 });
            key.Columns.Add(new PrimaryKeyColumn { Name = "role_id", Position = 1 });
        }
        else if (table is "parcel_rules" or "t_first" or "orders" or "case")
            key.Columns.Add(new PrimaryKeyColumn { Name = table == "case" ? "ID" : "id", Position = 1 });
        return key;
    }

    private static ListNodesResponse Page(ListNodesRequest request, string next, params string[] names)
    {
        var page = new ListNodesResponse { Page = new() { NextPageToken = next } };
        foreach (var name in names)
        {
            var item = request.Parent.Clone();
            item.Kind = name.StartsWith("tr_", StringComparison.Ordinal) ? ObjectKind.Trigger : ObjectKind.Index;
            item.Name = name;
            page.Nodes.Add(new ObjectNode { Reference = item, DisplayName = name });
        }
        return page;
    }

    // inspector.object.info, inspector.object.info.columns.row, inspector.object.info.pk,
    // inspector.object.info.children, inspector.object.info.children.load_more,
    // inspector.object.info.children.retry, inspector.object.info.status, inspector.field.
    private async Task CheckStructure(DisplayService display, CancellationToken token)
    {
        const BindingFlags flags = BindingFlags.NonPublic | BindingFlags.Instance;
        var reader = (MetadataReader)Activator.CreateInstance(typeof(MetadataReader), flags, null, [this, Table.SessionId], null)!;
        using var view = new InspectorView(reader, "unknown");
        // As in Switches, propagate live language changes to the detached control tree.
        view.Resources.MergedDictionaries.Add(Application.Current.Resources);
        var session = typeof(InspectorView).GetField("session", flags)!.GetValue(view)!;
        Task Run(string name, params object[] args) =>
            ((Task)session.GetType().GetMethod(name, flags)!.Invoke(session, args)!).WaitAsync(token);
        Task Select(string name, MetadataKind kind = MetadataKind.Table) =>
            Run("SelectAsync", Table with { Name = name, Kind = kind }, false);
        async Task Until(Func<bool> condition)
        {
            while (!condition()) await Task.Delay(5, token);
        }
        static void Click(Button button) => button.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        T Part<T>(string name) where T : FrameworkElement =>
            view.FindName(name) as T ?? throw new InvalidOperationException("missing inspector " + name);
        var fields = Part<Expander>("Fields");
        var rows = Part<ListBox>("Rows");
        var pk = Part<Expander>("PrimaryKey");
        var indexes = Part<Expander>("Indexes");
        var triggers = Part<Expander>("TriggerGroup");
        var basic = Part<Expander>("Basic");
        var divider = Part<FrameworkElement>("Divider");
        var next = Part<Button>("LoadChildren");
        var retry = Part<Button>("RetryChildren");
        var paging = Part<FrameworkElement>("Paging");
        var keys = Part<ListBox>("KeyNames");
        var ix = Part<ListBox>("IndexNames");
        var tr = Part<ListBox>("TriggerNames");
        static bool Visible(FrameworkElement part) => part.Visibility == Visibility.Visible;
        void UnknownCounts() => Require(indexes.Tag == null && triggers.Tag == null &&
            !Visible(Part<TextBlock>("EmptyIndexes")) && !Visible(Part<TextBlock>("EmptyTriggers")),
            "partial child pages never imply totals or empty results");
        var size = new Size((double)view.FindResource("inspector_min"),
            ((Size)view.FindResource("layout_reference_window")).Height);
        async Task Layout()
        {
            view.Measure(size);
            view.Arrange(new Rect(size));
            await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        }
        Button First() => FindVisual<Button>(rows, "inspector.object.info.columns.row")!;
        ContentControl Icon() => FindVisual<ContentControl>(First(), "inspector.primary_key")!;
        var parcel = Table with { Name = "parcel_rules" };
        Func<MetadataObject, string?> comment = target => target == parcel ? "fixture note" :
            target.Kind == MetadataKind.View ? "view note" : "  ";
        typeof(InspectorView).GetProperty("ResolveComment", flags)!.SetValue(view, comment);
        await Run("SetVisibleAsync", true);
        await Select("parcel_rules");
        await Layout();
        Require(calls == 1 && keyCalls == 1 && childCalls == 1 && fields.Tag is "11" && pk.Tag is "1" &&
            indexes.Tag is "2" && triggers.Tag is "0" && !pk.IsExpanded && !indexes.IsExpanded &&
            !triggers.IsExpanded && Visible(divider) && basic.IsExpanded && Visible(basic) &&
            Descendants<TextBox>(basic).Single().Text == "fixture note", "parcel_rules 11/1/2/0 and local comment");
        var basicHeader = (ContentControl)basic.Template.FindName("HeaderSite", basic);
        Require(AutomationProperties.GetItemStatus(basic) == "fixture note" &&
            Descendants<TextBlock>((FrameworkElement)basicHeader.Content).Where(text => text.Text.Length > 0)
                .Select(text => text.Text).SequenceEqual(new[] { display.Text("inspector.section_basic") }),
            "narrow inspector keeps the comment in the fact and accessible status, outside the group count");
        Require(Visible(Icon()) && Icon().Content != null &&
            AutomationProperties.GetName(Icon()) == display.Text("inspector.section_primary_key") &&
            AutomationProperties.GetHelpText(First()) == display.Text("inspector.section_primary_key") &&
            AutomationProperties.GetName(First()) == "id · INTEGER", "accessible confirmed field key");
        var original = First();
        // inspector.pane_switch, inspector.object.info.columns, inspector.object.info.columns.row.
        // Drive the protected pressed state without pointer capture, a window or a click.
        var info = Part<RadioButton>("Info");
        var ddl = Part<RadioButton>("Ddl");
        var header = (ToggleButton)fields.Template.FindName("HeaderSite", fields);
        var pressed = typeof(ButtonBase).GetProperty(nameof(ButtonBase.IsPressed))!;
        int beforePress = Requests;
        view.Resources["display.highContrast"] = true;
        foreach (ButtonBase button in new ButtonBase[] { ddl, info, header, original })
        {
            pressed.SetValue(button, true);
            await Layout();
            Require(info.IsChecked == true && ddl.IsChecked == false && fields.IsExpanded &&
                AutomationProperties.GetItemStatus(fields) == "11" && Visible(Icon()) &&
                AutomationProperties.GetName(original) == "id · INTEGER" &&
                AutomationProperties.GetHelpText(original) == display.Text("inspector.section_primary_key") &&
                !Visible(Part<FrameworkElement>("ColumnDetail")), "press alone preserves pane, group and key identity");
            pressed.SetValue(button, false);
        }
        view.Resources.Remove("display.highContrast");
        await Layout();
        foreach (var button in new ButtonBase[] { info, ddl, header, original }) CheckInputMode(button);
        Require(ddl.IsChecked == false && !Visible(Part<FrameworkElement>("ColumnDetail")),
            "input mode changes alone do not activate another page or field");
        Require(Requests == beforePress && ReferenceEquals(original, First()) && info.IsChecked == true &&
            fields.IsExpanded, "cancelled presses leave the loaded inspector intact");
        Console.WriteLine("PASS inspector: cancelled segment, group and field presses with synthetic high contrast");
        await Run("RefreshAsync");
        await Layout();
        Require(ReferenceEquals(original, First()) && Visible(Icon()) && (calls, keyCalls, childCalls) == (2, 2, 2),
            "explicit refresh of identical metadata preserves realized fields");
        pk.IsExpanded = indexes.IsExpanded = triggers.IsExpanded = true;
        await Layout();
        Require(ix.Items.Cast<string>().SequenceEqual(new[] { "ux_parcel_code", "ix_parcel_region" }) &&
            keys.ItemContainerGenerator.ContainerFromIndex(0) is ListBoxItem { DataContext: "id（1）" } &&
            ix.ItemContainerGenerator.ContainerFromIndex(1) is ListBoxItem { DataContext: "ix_parcel_region" } &&
            Visible(Part<TextBlock>("EmptyTriggers")) && !Visible(paging), "expanded keys, indexes and confirmed empty triggers");
        var refresh = Part<Button>("More").ContextMenu.Items.OfType<MenuItem>()
            .Single(item => AutomationProperties.GetAutomationId(item) == "inspector.object.info.refresh");
        rows.SelectedIndex = 2;
        keys.SelectedIndex = 0;
        ix.SelectedIndex = 1;
        var selected = rows.Items[2];
        var container = rows.ItemContainerGenerator.ContainerFromIndex(2);
        var selectedButton = FindVisual<Button>(container, "inspector.object.info.columns.row")!;
        void SameSelection()
        {
            Require((rows.SelectedIndex, keys.SelectedIndex, ix.SelectedIndex) == (2, 0, 1) &&
                ReferenceEquals(selected, rows.Items[2]) && ReferenceEquals(container, rows.ItemContainerGenerator.ContainerFromIndex(2)),
                "unchanged table refresh retains field, key and index selections and field container");
        }
        await RepeatRefresh(refresh, fields, token, () =>
        {
            Require(selectedButton.IsEnabled && Visible(selectedButton), "pending row remains available");
            Click(selectedButton);
            Require(Descendants<TextBox>(Part<ScrollViewer>("Detail")).Any(box => box.Text == "rule_name") &&
                Part<TextBlock>("Status").Text == display.Text("inspector.info_loading"), "open snapshot during pending refresh");
            Click(Part<Button>("Back"));
            SameSelection();
        });
        await Until(() => pk.Tag is "1" && indexes.Tag is "2");
        await Layout();
        SameSelection();
        Click(selectedButton);
        Require(Descendants<TextBox>(Part<ScrollViewer>("Detail")).Any(box => box.Text == "rule_name"),
            "field still opens after repeated refresh");
        Click(Part<Button>("Back"));
        keyRead = _ => Task.FromResult(Key("team_roles"));
        childRead = request => Task.FromResult(Page(request, "", "ix_new", "tr_added"));
        await Run("RefreshAsync");
        Require(pk.Tag is "2" && !Visible(Icon()) && ix.Items.Cast<string>().Single() == "ix_new" &&
            tr.Items.Cast<string>().Single() == "tr_added", "changed structure replaces the previous snapshot");
        keyRead = null;
        childRead = null;
        var previousRow = (Button)rows.ItemTemplate.LoadContent();
        previousRow.DataContext = selected;
        var blocked = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        InspectionGate = blocked.Task;
        var otherTable = Run("SelectAsync", parcel with { Catalog = "temp" }, false);
        try
        {
            Click(previousRow);
            Require(rows.Items.Count == 0 && Part<ScrollViewer>("Detail").Content == null &&
                ix.SelectedIndex == -1 && keys.SelectedIndex == -1 && !Visible(basic) &&
                string.IsNullOrEmpty(AutomationProperties.GetItemStatus(basic)),
                "same name in another catalog cannot use a retained snapshot");
        }
        finally
        {
            InspectionGate = null;
            blocked.SetResult();
        }
        await otherTable;
        Click(previousRow);
        Require(Part<ScrollViewer>("Detail").Content == null && !ReferenceEquals(rows.Items[2], selected),
            "identical metadata across catalogs has distinct field identity");
        Console.WriteLine("PASS inspector refresh: pending drill-down, repeated refresh, selections and changed structure");

        // inspector.header, inspector.object.info.columns.row, inspector.object.info.pk,
        // inspector.object.info.children, inspector.column.back, inspector.pane_switch.
        await Select("orders");
        await Layout();
        Require(fields.Tag is "16" && pk.Tag is "1" && indexes.Tag is "3" && triggers.Tag is "1" &&
            rows.Items.Count == 16 && Visible(Icon()) && keys.Items.Cast<string>().Single() == "id（1）" &&
            ix.Items.Count == 3 && tr.Items.Cast<string>().Single() == "tr_orders_insert",
            "orders column, primary key, index and trigger metadata");
        var reads = Requests;
        Require(info.Focusable && info.IsTabStop && ddl.Focusable && ddl.IsTabStop &&
            AutomationProperties.GetName(info) == display.Text("inspector.toggle_info") &&
            AutomationProperties.GetName(ddl) == display.Text("inspector.toggle_ddl") &&
            !RouteKey(info, InputKey.Tab) && !RouteKey(info, InputKey.Right), "native page navigation and names");
        Activate(info);
        Require(!WorkspaceFocus.GetKeyboardInput(info), "mouse activates the already checked page");
        PressSpace(info);
        Require(Requests == reads, "Space on the current page does not reload metadata");
        var ordersHeader = (ToggleButton)fields.Template.FindName("HeaderSite", fields);
        Activate(ordersHeader);
        Require(!fields.IsExpanded && fields.Tag is "16", "collapse retains field count");
        Activate(ordersHeader);
        await Layout();
        var longRow = FindVisual<Button>(rows.ItemContainerGenerator.ContainerFromIndex(1),
            "inspector.object.info.columns.row")!;
        Require(fields.IsExpanded && AutomationProperties.GetName(longRow) == LongColumn + " · TEXT" &&
            Equals(longRow.ToolTip, AutomationProperties.GetName(longRow)) &&
            !Visible(FindVisual<ContentControl>(longRow, "inspector.primary_key")!), "orders long non-key field");
        Require(RouteKey(longRow, InputKey.Enter) && !Visible(Part<FrameworkElement>("Pages")) &&
            Descendants<TextBox>(Part<ScrollViewer>("Detail")).Any(box => box.Text == LongColumn), "orders Enter drill-down");
        CheckInputMode(Part<Button>("Back"));
        Click(Part<Button>("Back"));
        Require(Visible(Part<FrameworkElement>("Pages")) && info.IsChecked == true && Requests == reads,
            "return and same-page activation reuse orders");
        PressSpace(ddl);
        Activate(ddl);
        await Until(() => Part<ContentControl>("Definition").Content != null);
        Require(!WorkspaceFocus.GetKeyboardInput(ddl) && ddl.IsChecked == true && info.IsChecked == false && Requests == reads + 1,
            "one DDL read across repeated activations");
        Require(!RouteKey(ddl, InputKey.Left) && WorkspaceFocus.GetKeyboardInput(ddl) && ddl.IsChecked == true,
            "keyboard navigation from DDL without another activation");
        Console.WriteLine("PASS inspector input: keyboard, pointer, focus exit and re-entry, Space and same-page activation");
        Activate(info);
        await Until(() => fields.Tag is "16" && indexes.Tag is "3" && pk.Tag is "1");
        Require(info.IsChecked == true && ddl.IsChecked == false && Requests == reads + 4 &&
            Part<ContentControl>("Definition").Content == null, "return loads only the three info reads");
        Console.WriteLine("PASS inspector orders 16/1/3/1: navigation routing, repeated activation, collapse and drill-down");

        await Select("no_key");
        await Layout();
        Require(!Visible(basic) && pk.Tag is "0" && !Visible(Icon()) && Visible(Part<TextBlock>("EmptyKey")) &&
            !pk.IsExpanded && !indexes.IsExpanded && !triggers.IsExpanded, "id alone never implies a key");
        await Select("case");
        await Layout();
        Require(pk.Tag is "1" && !Visible(Icon()), "case-sensitive exact field matching");
        await Select("team_roles");
        await Layout();
        Require(pk.Tag is "2" && keys.Items.Cast<string>().SequenceEqual(new[] { "role_id（1）", "team_id（2）" }) &&
            tr.Items.Cast<string>().Single() == "tr_role_insert", "position order independent of columns and wire order");
        Click(First());
        Require(Descendants<TextBox>(Part<ScrollViewer>("Detail")).Any(box =>
            AutomationProperties.GetLabeledBy(box) is TextBlock label &&
            label.Text == display.Text("inspector.column_pk_position") && box.Text == "2"), "field key position");
        Click(Part<Button>("Back"));
        var counts = (keyCalls, childCalls);
        await Select("v_first", MetadataKind.View);
        Require(fields.Tag is "2" && counts == (keyCalls, childCalls) && !Visible(pk) && !Visible(indexes) &&
            !Visible(triggers) && !Visible(divider) && Descendants<TextBox>(basic).Single().Text == "view note",
            "views use output columns and local comment only");

        static RpcException Failure(string code, StatusCode status = StatusCode.Unavailable) =>
            new(new Status(status, "fixture"), new Grpc.Core.Metadata { { "sqarvo-error-code", code } });
        keyRead = _ => throw Failure("metadata.permission_denied");
        await Select("parcel_rules");
        await Layout();
        var first = First();
        var retryKey = Part<Button>("RetryKey");
        Require(first != null && !Visible(Icon()) && pk.Tag == null && Visible(retryKey) && indexes.Tag is "2",
            "key failure retains fields and children");
        var pending = new TaskCompletionSource<GetPrimaryKeyResponse>(TaskCreationOptions.RunContinuationsAsynchronously);
        keyRead = _ => pending.Task;
        var budget = (calls, keyCalls, childCalls);
        Click(retryKey);
        Click(retryKey);
        await Until(() => keyCalls > budget.keyCalls);
        pending.SetResult(Key("parcel_rules"));
        await Until(() => pk.Tag is "1");
        await Layout();
        Require((calls, keyCalls, childCalls) == (budget.calls, budget.keyCalls + 1, budget.childCalls) &&
            ReferenceEquals(first, First()) && Visible(Icon()), "late key updates the existing row after a local retry");
        keyRead = null;
        InspectionGate = Task.FromException(Failure("metadata.permission_denied"));
        await Select("team_roles");
        Require(fields.Tag == null && !Visible(divider) && pk.Tag is "2" && triggers.Tag is "1",
            "structure survives a failed overview read");
        InspectionGate = null;
        budget = (calls, keyCalls, childCalls);
        Click(Part<Button>("RetryColumns"));
        await Until(() => fields.Tag is "3");
        Require(Visible(divider) && (calls, keyCalls, childCalls) == (budget.calls + 1, budget.keyCalls, budget.childCalls),
            "local column retry");
        childRead = _ => throw Failure("metadata.permission_denied");
        await Select("t_first");
        UnknownCounts();
        Require(fields.Tag is "2" && pk.Tag is "1" && Visible(Part<FrameworkElement>("ChildError")) &&
            Part<TextBlock>("ChildFailure").Text.Contains(display.Text("data_page.err_permission_denied_head")) &&
            !Visible(paging), "child failure reported even with both groups collapsed");
        budget = (calls, keyCalls, childCalls);
        childRead = null;
        indexes.IsExpanded = true;
        Require(Visible(paging) && Visible(retry), "first page retry available from indexes");
        Click(retry);
        await Until(() => indexes.Tag is "0");
        Require((calls, keyCalls, childCalls) == (budget.calls, budget.keyCalls, budget.childCalls + 1) &&
            !Visible(Part<FrameworkElement>("ChildError")), "local first page retry clears failure");
        Console.WriteLine("PASS inspector structure: parcel_rules, no_key, exact match, team_roles, v_first, independent retries");

        int attempts = 0;
        childRead = request => Task.FromResult(request.Page.PageToken switch
        {
            "" => Page(request, "next", "ix_one"),
            "next" when attempts++ == 0 => throw Failure("metadata.busy"),
            "next" => Page(request, "", "tr_two", "ix_two"),
            _ => throw new InvalidOperationException("wrong continuation")
        });
        await Select("paged");
        UnknownCounts();
        Require(!Visible(paging) && ix.Items.Count == 1, "no implicit continuation");
        triggers.IsExpanded = true;
        Require(Visible(paging) && Visible(next) &&
            AutomationProperties.GetName(next) == display.Text("inspector.load_more_children"), "shared paging");
        budget = (calls, keyCalls, childCalls);
        Click(next);
        Click(next);
        await Until(() => Visible(retry));
        UnknownCounts();
        Require(ix.Items.Count == 1 && !Visible(next), "failed continuation retains prior page");
        Click(retry);
        await Until(() => triggers.Tag is "1");
        Require(indexes.Tag is "2" && ix.Items.Count == 2 && !Visible(paging) &&
            (calls, keyCalls, childCalls) == (budget.calls, budget.keyCalls, budget.childCalls + 2),
            "continuation retried once without replaying completed reads");

        childRead = request => Task.FromResult(request.Page.PageToken switch
        {
            "" => Page(request, "a", "ix_first"),
            "a" => Page(request, "b", "tr_second"),
            _ => Page(request, "a", "ix_bad")
        });
        await Select("cycle");
        indexes.IsExpanded = true;
        Click(next);
        await Until(() => tr.Items.Count == 1);
        Click(next);
        await Until(() => Visible(retry));
        UnknownCounts();
        Require(ix.Items.Count == 1 && tr.Items.Count == 1, "cycle rejected before append");
        childRead = request => Task.FromResult(request.Page.PageToken == "" ? Page(request, "", "ix_fresh") :
            throw new InvalidOperationException("invalid cursor reused"));
        Click(retry);
        await Until(() => indexes.Tag is "1");
        Require(ix.Items.Cast<string>().Single() == "ix_fresh" && triggers.Tag is "0", "atomic first page restart");
        childRead = request =>
        {
            var page = Page(request, "");
            page.Page.Truncated = true;
            return Task.FromResult(page);
        };
        await Select("truncated");
        triggers.IsExpanded = true;
        UnknownCounts();
        Require(Visible(paging) && !Visible(next) && !Visible(retry), "terminal truncation");
        childRead = request =>
        {
            var page = Page(request, "");
            page.Page.TotalSize = 4;
            return Task.FromResult(page);
        };
        await Select("missing_page");
        indexes.IsExpanded = true;
        UnknownCounts();
        Require(Visible(paging) && Visible(retry), "inconsistent terminal total cannot imply zero");
        childRead = request => Task.FromResult(request.Page.PageToken == "" ? Page(request, "stale", "ix_old") :
            throw Failure("config.invalid", StatusCode.InvalidArgument));
        await Select("invalid_cursor");
        indexes.IsExpanded = true;
        Click(next);
        await Until(() => Visible(retry));
        UnknownCounts();
        Require(ix.Items.Count == 1, "server rejected cursor retains prior results");
        foreach (string language in new[] { "en", "zh", "en" })
        {
            display.SetLanguage(language);
            await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
            var failure = Part<TextBlock>("ChildFailure").Text;
            Require(failure == display.Text("data_page.err_page_token_invalid_head") + "（config.invalid）",
                $"localized expired cursor ({language}), got '{failure}'");
        }
        childRead = request => Task.FromResult(request.Page.PageToken == "" ? Page(request, "") :
            throw new InvalidOperationException("expired token reused"));
        Click(retry);
        await Until(() => indexes.Tag is "0");
        Require(Visible(Part<TextBlock>("EmptyIndexes")) && ix.Items.Count == 0, "restart with confirmed zero");
        childRead = null;
        await Select("parcel_rules");
        indexes.IsExpanded = triggers.IsExpanded = true;
        ix.SelectedIndex = 1;
        Require(indexes.Tag is "2" && pk.Tag is "1" && Visible(divider), "previously supported structure");
        keyRead = _ => throw Failure("capability.unsupported", StatusCode.Unimplemented);
        childRead = _ => throw Failure("capability.unsupported", StatusCode.Unimplemented);
        budget = (calls, keyCalls, childCalls);
        refresh.RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        await Until(() => fields.Tag is "11" && !Visible(pk) && Visible(Part<FrameworkElement>("ChildError")));
        UnknownCounts();
        Require((calls, keyCalls, childCalls) == (budget.calls + 1, budget.keyCalls + 1, budget.childCalls + 1) &&
            ix.Items.Count == 0 && tr.Items.Count == 0 && ix.SelectedIndex == -1 &&
            !Visible(indexes) && !Visible(triggers) && !Visible(divider) && !Visible(paging) &&
            !Visible(next) && !Visible(retry) && !Visible(retryKey) && Visible(basic),
            "refresh to unsupported clears previous structure and paging but retains the overview");
        await Select("unsupported");
        Require(fields.Tag is "2" && pk.Tag == null && !Visible(pk) && !Visible(indexes) && !Visible(triggers) &&
            !Visible(divider) && !Visible(retryKey), "unsupported structure cannot imply empty");
        keyRead = null;
        // inspector.object.info.refresh, inspector.object.info.children.load_more. Revalidate only
        // the new first page, even if another page had been loaded before both menu activations.
        var pageNames = Enumerable.Range(1, 100).Select(n => $"ix_{n}").ToArray();
        childRead = request => Task.FromResult(request.Page.PageToken switch
        {
            "" => Page(request, "tail", pageNames),
            "tail" => Page(request, "", "ix_101"),
            _ => throw new InvalidOperationException("unexpected continuation")
        });
        await Select("t_first");
        indexes.IsExpanded = true;
        Require(ix.Items.Count == 100 && Visible(next), "one full index page");
        Click(next);
        await Until(() => indexes.Tag is "101");
        ix.SelectedIndex = 0;
        await RepeatRefresh(refresh, fields, token);
        await Until(() => Visible(next) && next.IsEnabled);
        UnknownCounts();
        Require(ix.Items.Cast<string>().SequenceEqual(pageNames) && ix.SelectedIndex == 0 &&
            ix.SelectedItem is "ix_1", "repeated refresh keeps confirmed index selection and removes the old tail");
        Click(next);
        await Until(() => indexes.Tag is "101");
        Require(ix.SelectedIndex == 0 && ix.Items[100] is "ix_101", "reloaded tail leaves first selection intact");
        ix.SelectedIndex = 100;
        await Run("RefreshAsync");
        Require(ix.Items.Count == 100 && ix.SelectedIndex == -1, "unconfirmed tail selection removed");
        Click(next);
        await Until(() => indexes.Tag is "101");
        Require(ix.SelectedIndex == -1, "no deferred restoration of an old selection");

        ix.SelectedIndex = 0;
        childRead = request => Task.FromResult(Page(request, "", "ix_2", "ix_1", "tr_old"));
        await Run("RefreshAsync");
        Require(ix.SelectedIndex == 1 && ix.SelectedItem is "ix_1", "confirmed index follows its identity after reorder");
        childRead = request =>
        {
            var page = Page(request, "", "ix_2", "ix_1", "tr_old");
            page.Nodes[1].DisplayName = "label";
            return Task.FromResult(page);
        };
        await Run("RefreshAsync");
        Require(ix.SelectedIndex == 1 && ix.SelectedItem is "label", "confirmed index retains selection on label change");
        tr.SelectedIndex = 0;
        childRead = request =>
        {
            var page = Page(request, "", "ix_2", "ix_replacement", "tr_replacement");
            page.Nodes[1].DisplayName = "label";
            page.Nodes[2].DisplayName = "tr_old";
            return Task.FromResult(page);
        };
        await Run("RefreshAsync");
        Require(ix.Items[1] is "label" && tr.Items[0] is "tr_old" && ix.SelectedIndex == -1 && tr.SelectedIndex == -1,
            $"same display name cannot transfer selection, got index={ix.SelectedIndex}, trigger={tr.SelectedIndex}");
        childRead = request =>
        {
            bool firstPage = request.Page.PageToken == "";
            var page = Page(request, firstPage ? "tail" : "", firstPage ? "tr_first" : "tr_second");
            page.Nodes[0].DisplayName = "same label";
            return Task.FromResult(page);
        };
        await Run("RefreshAsync");
        triggers.IsExpanded = true;
        Click(next);
        await Until(() => triggers.Tag is "2");
        tr.SelectedIndex = 1;
        await Run("RefreshAsync");
        Require(tr.Items.Count == 1 && tr.SelectedIndex == -1, "duplicate trigger label cannot inherit tail selection");
        tr.SelectedIndex = 0;
        await Run("SelectAsync", Other with { Name = "t_first" }, false);
        Require(tr.Items.Count == 1 && tr.SelectedIndex == -1, "same child name under a different parent has no selection");
        triggers.IsExpanded = true;
        childRead = _ => throw Failure("metadata.object_kind_unsupported");
        Click(next);
        await Until(() => Visible(Part<FrameworkElement>("ChildError")));
        Require(ix.Items.Count == 0 && tr.Items.Count == 0 && !Visible(indexes) && !Visible(triggers) &&
            pk.Tag is "1" && Visible(divider) && !Visible(next) && !Visible(retry),
            "unsupported continuation clears the cursor and preserves the independent primary key");
        Console.WriteLine("PASS inspector children: capability loss, 100+1 refresh, reorder and exact selection identity");

        var gate = new TaskCompletionSource<ListNodesResponse>(TaskCreationOptions.RunContinuationsAsynchronously);
        var startedPage = new TaskCompletionSource<ListNodesRequest>(TaskCreationOptions.RunContinuationsAsynchronously);
        childRead = request =>
        {
            startedPage.SetResult(request);
            return gate.Task;
        };
        var slow = Select("slow_children");
        var old = await startedPage.Task.WaitAsync(token);
        await Run("SetVisibleAsync", false);
        budget = (calls, keyCalls, childCalls);
        await Select("parcel_rules");
        childRead = null;
        gate.SetResult(Page(old, "", "tr_old"));
        await slow;
        Require((calls, keyCalls, childCalls) == budget && tr.Items.Count == 0 && pk.Tag == null, "hidden pause and late child");
        await Run("SetVisibleAsync", true);
        Require(triggers.Tag is "0" && indexes.Tag is "2", "resume latest table");
        var requested = new TaskCompletionSource<ObjectRef>(TaskCreationOptions.RunContinuationsAsynchronously);
        var delayed = new TaskCompletionSource<GetPrimaryKeyResponse>(TaskCreationOptions.RunContinuationsAsynchronously);
        keyRead = request =>
        {
            requested.SetResult(request.Object);
            return delayed.Task;
        };
        var other = Other with { Name = "no_key", Schema = "nested" };
        var abandoned = Run("SelectAsync", other, false);
        Require(await requested.Task.WaitAsync(token) is
            { SessionId: "fixture", Catalog: "temp", Schema: "nested", Name: "no_key", Kind: ObjectKind.Table },
            "full key identity");
        keyRead = null;
        var interim = Select("team_roles");
        var latest = Run("SelectAsync", other, false);
        delayed.SetResult(Key("parcel_rules"));
        await Task.WhenAll(abandoned, interim, latest);
        await Layout();
        Require(pk.Tag is "0" && !Visible(Icon()) && tr.Items.Count == 0 && !Visible(basic),
            "late key after A-B-A cannot mark the current id");
        childRead = _ => throw Failure("session.not_found", StatusCode.NotFound);
        await Select("expired");
        budget = (calls, keyCalls, childCalls);
        await Run("RefreshAsync");
        await Select("parcel_rules");
        Require((calls, keyCalls, childCalls) == budget && rows.Items.Count == 0 && pk.Tag == null &&
            tr.Items.Count == 0 && !Visible(basic) && !Visible(divider) &&
            Part<TextBlock>("Status").Text.Contains(display.Text("data_page.err_session_lost_head")),
            "session loss is terminal and clears all facts");
        Console.WriteLine("PASS inspector children: shared pages, retry, cursor cycle, truncation, unsupported, late, hidden and lost");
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

    internal string TableComment { get; set; } = "";
    internal bool EmptyTemp { get; set; }
    internal bool SchemaFixture { get; set; }
    internal int CatalogCount { get; set; } = 4;
    internal bool RootPaging { get; set; }
    internal Task? ChildGate { get; set; }
    internal Task? InspectionGate { get; set; }
    internal string TableName { get; set; } = "t_first";
    private int fieldCount;

    public override AsyncUnaryCall<TResponse> AsyncUnaryCall<TRequest, TResponse>(
        Method<TRequest, TResponse> method, string? host, CallOptions options, TRequest request)
    {
        // Keep the original columns/DDL/browser budget separate from the two table RPCs.
        if (request is GetPrimaryKeyRequest) Interlocked.Increment(ref keyCalls);
        else if (request is ListNodesRequest { Parent.Kind: ObjectKind.Table }) Interlocked.Increment(ref childCalls);
        else Interlocked.Increment(ref calls);
        async Task<TResponse> Reply()
        {
            object value;
            if (request is GetPrimaryKeyRequest key)
            {
                value = keyRead != null ? await keyRead(key) : Key(key.Object.Name);
            }
            else if (request is ListNodesRequest { Parent.Kind: ObjectKind.Table } children)
            {
                Require(children.Filter.Kinds.SequenceEqual(new[] { ObjectKind.Index, ObjectKind.Trigger }) &&
                    children.Filter.Name == null && children.Page.PageSize is > 0 and <= 500,
                    "one shared index/trigger request");
                value = childRead != null ? await childRead(children) : children.Parent.Name switch
                {
                    "parcel_rules" => Page(children, "", "ux_parcel_code", "ix_parcel_region"),
                    "orders" => Page(children, "", "ix_orders_date", "ix_orders_region", "ix_orders_status", "tr_orders_insert"),
                    "team_roles" => Page(children, "", "tr_role_insert"),
                    _ => Page(children, "")
                };
            }
            else if (SchemaFixture && request is ListNodesRequest nested)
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
                if (!catalog && ChildGate != null) await ChildGate;
                if (isView) await Task.Delay(30);
                var reply = new ListNodesResponse
                {
                    Page = new(),
                    Nodes = { new ObjectNode { DisplayName = name,
                        Comment = !catalog && (!isView || Materialized) ? TableComment : "", Reference = new ObjectRef
                    {
                        SessionId = Table.SessionId, Name = name, Catalog = catalog ? "" : "main",
                        Kind = catalog ? ObjectKind.Catalog : !isView ? ObjectKind.Table :
                            Materialized ? ObjectKind.MaterializedView : ObjectKind.View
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
                ColumnsStarted?.TrySetResult();
                if (InspectionGate is { } gate) await gate;
                Require(!columns.RequireNoTransaction && columns.Object.SessionId == Table.SessionId, "identity");
                if (columns.Object.Name == "slow")
                {
                    delayedToken = options.CancellationToken;
                    started.SetResult();
                    value = await late.Task;
                }
                else if (columns.Object.Name == "empty_fields") value = new GetColumnsResponse();
                else if (columns.Object.Name is "parcel_rules" or "team_roles" or "no_key" or "v_first" or "orders")
                {
                    string[] names = columns.Object.Name switch
                    {
                        "orders" => OrderFields,
                        "parcel_rules" => ["id", "rule_code", "rule_name", "category", "region", "enabled",
                            "priority", "effective_start_date", "status", "created_at", "updated_at"],
                        "team_roles" => ["team_id", "role_id", "label"],
                        _ => ["id", "label"]
                    };
                    var reply = new GetColumnsResponse();
                    foreach (var name in names)
                    {
                        var type = columns.Object.Name == "orders" ? OrderType(name) : "INTEGER";
                        reply.Columns.Add(new ColumnMeta { Name = name, Type = new() { OriginalTypeName = type } });
                    }
                    value = reply;
                }
                else if (columns.Object.Name == "many_fields")
                {
                    var reply = new GetColumnsResponse();
                    for (int i = 0; i < fieldCount; i++)
                        reply.Columns.Add(new ColumnMeta { Name = "field_" + i, Type = new() { OriginalTypeName = "TEXT" } });
                    value = reply;
                }
                else if (columns.Object.Name == "field_types") value = new GetColumnsResponse
                {
                    Columns =
                    {
                        new ColumnMeta { Name = "untyped", Type = new() { Kind = ColumnTypeKind.ColumnTypeBinary } },
                        new ColumnMeta { Name = "blank", Type = new()
                            { Kind = ColumnTypeKind.ColumnTypeDatetime, OriginalTypeName = " \t " } },
                        new ColumnMeta { Name = "unknown", Type = new() },
                        new ColumnMeta { Name = LongColumn, Type = new() { OriginalTypeName = LongType } },
                        new ColumnMeta { Name = "unsupported", Type = new() { Kind = ColumnTypeKind.ColumnTypeUnsupported } },
                        new ColumnMeta { Name = "declared", Type = new()
                            { Kind = ColumnTypeKind.ColumnTypeText, OriginalTypeName = " VaRcHaR(32) " } }
                    }
                };
                else if (columns.Object.Name == "denied_fields")
                    throw new RpcException(new Status(StatusCode.PermissionDenied, "fixture"),
                        new Grpc.Core.Metadata { { "sqarvo-error-code", "metadata.permission_denied" } });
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
                        "orders" => "CREATE TABLE orders (" + string.Join(", ", OrderFields.Select(name =>
                            name == "id" ? "id INTEGER PRIMARY KEY" : name + " " + OrderType(name))) + ");",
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

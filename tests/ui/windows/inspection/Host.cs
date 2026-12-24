global using System;
global using System.Linq;
global using System.Threading;
global using System.Threading.Tasks;
using System.Collections.Generic;
using System.Reflection;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;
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
    private static readonly string LongColumn = "parcel_" + new string('x', 180);
    private static readonly string LongType = "DECIMAL(38, 12) " + new string('a', 100);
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
                await InspectorActions(view, display, session, limit.Token);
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
        while (rows.Items.Count != 2) await Task.Delay(5, token);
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
        while (rows.Items.Count != 2) await Task.Delay(5, token);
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
        static Button? FieldButton(DependencyObject parent)
        {
            if (parent is Button button && AutomationProperties.GetAutomationId(button) == "inspector.object.info.columns.row")
                return button;
            for (int i = 0; i < VisualTreeHelper.GetChildrenCount(parent); i++)
                if (FieldButton(VisualTreeHelper.GetChild(parent, i)) is { } child) return child;
            return null;
        }
        int before = calls;
        await Layout();
        rows.ScrollIntoView(rows.Items[0]);
        await Layout();
        var first = containers.ContainerFromIndex(0) is ListBoxItem firstItem ? FieldButton(firstItem) : null;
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
    private int fieldCount;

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
                else if (columns.Object.Name == "empty_fields") value = new GetColumnsResponse();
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

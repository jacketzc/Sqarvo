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
using Grpc.Core;
using Grpc.Core.Interceptors;
using Sqarvo.Common.V1;
using Sqarvo.Services.V1;
using Sqarvo.Desktop.Display;

// object_tree.tree.row, object_tree.tree.row.expander, object_tree.tree.row.group, object_tree.header.collapse_all,
// object_tree.search.box, objects_page.filter, objects_page.toolbar.refresh, objects_page.table,
// objects_page.table.row, objects_page.status.
// Reuse the inspection fixture's in-memory CallInvoker. No Window, service or SQL analysis.
internal static class BrowserControls
{
    [STAThread]
    public static void Main()
    {
        var app = new Application();
        using var display = new DisplayService(app, new(Language: "en"), () => new Rect(0, 0, 3840, 2160));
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
        // Each search box needs a live, independently parented instance of action.search.
        FrameworkElement? previousSymbol = null;
        foreach (var box in new[] { search, filter })
        {
            box.ApplyTemplate();
            var icon = (ContentPresenter)box.Template.FindName("SearchIcon", box);
            Check(icon.Content is FrameworkElement symbol && !ReferenceEquals(symbol, previousSymbol),
                "navigation and Objects each resolve their own search symbol");
            previousSymbol = icon.Content as FrameworkElement;
            Check(!icon.IsHitTestVisible && !icon.Focusable && !KeyboardNavigation.GetIsTabStop(icon),
                "search decoration leaves clicks and keyboard navigation to the editor");
            var hint = (TextBlock)box.Template.FindName("Hint", box);
            Check(hint.Visibility == Visibility.Visible && hint.Text.Length > 0 &&
                hint.Text == AutomationProperties.GetName(box) && !hint.IsHitTestVisible, "accessible empty search");
            box.Text = "中文";
            Check(hint.Visibility == Visibility.Collapsed, "committed text replaces hint");
            var composition = new TextComposition(InputManager.Current, box, "", TextCompositionAutoComplete.Off);
            void Compose(RoutedEvent phase) => box.RaiseEvent(new TextCompositionEventArgs(
                Keyboard.PrimaryDevice, composition) { RoutedEvent = phase });
            Compose(TextCompositionManager.PreviewTextInputStartEvent);
            Compose(TextCompositionManager.PreviewTextInputUpdateEvent);
            foreach (var key in new[] { Key.Escape, Key.F5 })
            {
                var input = new KeyEventArgs(Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, key)
                    { RoutedEvent = Keyboard.PreviewKeyDownEvent };
                box.RaiseEvent(input);
                Check(!input.Handled && box.Text == "中文" && Calls() == before,
                    $"{AutomationProperties.GetAutomationId(box)} leaves {key} to IME");
            }
            var clear = (Button)box.Template.FindName("Clear", box);
            clear.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            Check(box.Text == "中文" && Calls() == before, "clear invocation cannot interrupt composition");
            Compose(TextCompositionManager.PreviewTextInputEvent);
            Clear(box, escape: true);
            Check(hint.Visibility == Visibility.Visible, "clear restores hint");
        }
        search.Text = "Tables";
        filter.Text = "v_first";
        // An empty result would bypass Down even without the IME guard. Give the
        // filter synthetic focus-within and exercise the same key after commit.
        SetFocusWithin(filter, true);
        try
        {
            bool Down()
            {
                var key = new KeyEventArgs(Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, Key.Down)
                    { RoutedEvent = Keyboard.PreviewKeyDownEvent };
                filter.RaiseEvent(key);
                return key.Handled;
            }
            Check(filter.IsKeyboardFocusWithin && rows.Items.Count == 1 && rows.SelectedIndex == -1,
                "Down has a matching row and a focused filter");
            var ime = new TextComposition(InputManager.Current, filter, "", TextCompositionAutoComplete.Off);
            filter.RaiseEvent(new TextCompositionEventArgs(Keyboard.PrimaryDevice, ime)
                { RoutedEvent = TextCompositionManager.PreviewTextInputStartEvent });
            Check(!Down() && rows.SelectedIndex == -1, "IME keeps Down while the match remains unselected");
            filter.RaiseEvent(new TextCompositionEventArgs(Keyboard.PrimaryDevice, ime)
                { RoutedEvent = TextCompositionManager.PreviewTextInputEvent });
            Check(Down() && rows.SelectedIndex == 0 && rows.CurrentCell.Column == rows.Columns[1],
                "Down navigates to the matching name after composition");
        }
        finally { SetFocusWithin(filter, false); }
        Console.WriteLine("PASS search composition protects clear and Down, then restores navigation to a matching row");
        foreach (var tier in new[] { "comfortable", "large", "compact" })
        {
            Check(display.TrySetTier(tier), "synthetic work area accepts density");
            var narrow = new Size((double)host.FindResource("min_window_width"), size.Height);
            browser.Navigation.Width = (double)host.FindResource("sidebar_min");
            host.Measure(narrow);
            host.Arrange(new Rect(narrow));
            Check(search.Text == "Tables" && views.Visibility == Visibility.Collapsed &&
                filter.Text == "v_first" && rows.Items.Count == 1 && search.IsEnabled && filter.IsEnabled,
                "independent search terms survive density and narrow host");
        }
        browser.Navigation.ClearValue(FrameworkElement.WidthProperty);
        Clear(filter, escape: false);
        Check(search.Text == "Tables", "clearing Objects preserves tree term");
        Check(views.Visibility == Visibility.Collapsed, "tree filter");
        display.SetLanguage("zh");
        search.Text = display.Text("shell.kind_views");
        Check(views.Visibility == Visibility.Visible && tables.Visibility == Visibility.Collapsed,
            "search follows localized group names");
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
        filter.Text = "T_";
        before = Calls();
        fixture.TableName = "t_local";
        var refresh = (Button)browser.Objects.FindName("Refresh");
        Check(AutomationProperties.GetAutomationId(refresh) == "objects_page.toolbar.refresh" &&
            refresh.IsEnabled && refresh.IsTabStop && AutomationProperties.GetName(refresh).Length > 0,
            "named Objects refresh");
        refresh.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        while (rows.Items.Count != 1 || !rows.Items[0].ToString()!.Contains("t_local")) await Task.Delay(5, timeout.Token);
        Check(Calls() == before + 1 && TableName() == "t_first" && search.Text == "t_" && filter.Text == "T_",
            "Objects refresh reads only current scope and preserves both terms");
        fixture.TableName = "t_after";
        var reload = ((DockPanel)browser.Navigation).Children.OfType<DockPanel>().Single()
            .Children.OfType<Button>().Single(b => AutomationProperties.GetAutomationId(b) == "object_tree.refresh");
        Check(reload.IsEnabled && reload.IsTabStop && AutomationProperties.GetName(reload).Length > 0,
            "named navigation refresh");
        reload.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        for (var i = 0; i < 200 && (TableName() != "t_after" ||
            rows.Items.Count != 1 || !rows.Items[0].ToString()!.Contains("t_after")); i++)
            await Task.Delay(5, timeout.Token);
        Check(TableName() == "t_after" && rows.Items.Count == 1 && rows.Items[0].ToString()!.Contains("t_after")
            && search.Text == "t_" && filter.Text == "T_",
            "refresh connection updates renamed table in tree and Objects");
        search.Clear();
        Check(TableName() == "t_after", "renamed object after clearing filter");
        Console.WriteLine("PASS SQLite connection refresh updates renamed object in tree and Objects");
        browser.Dispose();
        browser.CollapseAll();
        await browser.ActivateKindAsync(MetadataKind.View);
        Check(changes == 6 && browser.ActiveKind == null && !browser.AvailableKinds.Any(), "retired");
        await CatalogSelection(timeout.Token);
        await GridReselection(timeout.Token);
        await ObjectRows(display, timeout.Token);
        fixture.SchemaFixture = true;
        foreach (var driver in new[] { "postgresql", "sqlserver", "mysql", "mariadb" })
            await NestedRefresh(reader, driver, fixture, Calls, timeout.Token);
    }

    private static void Press(TreeViewItem item) => ((FrameworkElement)item.Header).RaiseEvent(new MouseButtonEventArgs(
        Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left) { RoutedEvent = Mouse.PreviewMouseDownEvent });

    // Extend the in-memory SQLite fixture with an optional empty catalog and table pagination.
    private sealed class CatalogReplies : Interceptor
    {
        internal int Calls;
        internal bool IncludeTemp = true;
        internal bool PagedTables;
        internal Task? RootGate;
        internal Task? TempGate;
        internal bool Denied;

        public override AsyncUnaryCall<TResponse> AsyncUnaryCall<TRequest, TResponse>(TRequest request,
            ClientInterceptorContext<TRequest, TResponse> context, AsyncUnaryCallContinuation<TRequest, TResponse> next)
        {
            var query = (ListNodesRequest)(object)request;
            async Task<TResponse> Reply()
            {
                var root = RootGate;
                var temp = TempGate;
                Interlocked.Increment(ref Calls);
                if (query.IncludeListMetadata && query.Filter.Kinds.Contains(ObjectKind.Trigger))
                {
                    var triggers = new ListNodesResponse { Page = new() };
                    for (int i = 0; i < 100; i++)
                    {
                        var name = $"trigger_{i:D2}";
                        triggers.Nodes.Add(new ObjectNode { DisplayName = name, Reference = new ObjectRef
                            { SessionId = "fixture", Catalog = "main", Name = name, Kind = ObjectKind.Trigger } });
                    }
                    return (TResponse)(object)triggers;
                }
                if (query.Parent.Name == "temp")
                {
                    if (temp != null) await temp; // Intentionally ignores cancellation.
                    if (Denied) throw new RpcException(new Status(StatusCode.PermissionDenied, ""),
                        new Metadata { { "sqarvo-error-code", "metadata.permission_denied" } });
                    return (TResponse)(object)new ListNodesResponse { Page = new() };
                }
                using var call = next(request, context);
                var reply = await call.ResponseAsync;
                if (query.Parent.Name == "")
                {
                    if (root != null) await root;
                    var list = (ListNodesResponse)(object)reply;
                    if (IncludeTemp) list.Nodes.Add(new ObjectNode { DisplayName = "temp", Reference = new ObjectRef
                        { SessionId = "fixture", Name = "temp", Kind = ObjectKind.Catalog } });
                }
                else if (PagedTables && query.IncludeListMetadata && query.Filter.Kinds.Contains(ObjectKind.Table))
                {
                    var list = (ListNodesResponse)(object)reply;
                    if (query.Page.PageToken == "") list.Page.NextPageToken = "next";
                    else list.Nodes[0].DisplayName = list.Nodes[0].Reference.Name = "t_second";
                }
                return reply;
            }
            return new(Reply(), Task.FromResult(new Metadata()), () => Status.DefaultSuccess, () => new(), () => { });
        }
    }

    // objects_page.table.row, objects_page.filter, objects_page.more, object_tree.tree.row.object,
    // object_tree.tree.row.catalog, object_tree.tree.row.group, inspector.object, inspector.empty.
    private static async Task GridReselection(CancellationToken ct)
    {
        var replies = new CatalogReplies { PagedTables = true, IncludeTemp = false };
        var reader = (MetadataReader)Activator.CreateInstance(typeof(MetadataReader),
            BindingFlags.Instance | BindingFlags.NonPublic, null, [new Host().Intercept(replies), "fixture"], null)!;
        using var browser = new BrowserView(reader, "sqlite");
        await browser.LoadAsync(ct);
        var tree = ((DockPanel)browser.Navigation).Children.OfType<TreeView>().Single();
        var main = tree.Items.OfType<TreeViewItem>().Single();
        var tables = (TreeViewItem)main.Items[0];
        var views = (TreeViewItem)main.Items[1];
        views.IsExpanded = true;
        while (!views.Items.OfType<TreeViewItem>().Any(i => i.Tag is MetadataObject)) await Task.Delay(5, ct);
        var view = views.Items.OfType<TreeViewItem>().Single();
        var rows = (DataGrid)browser.Objects.FindName("Rows");
        var filter = (TextBox)browser.Objects.FindName("Filter");
        var more = (Button)browser.Objects.FindName("More");
        filter.Text = "t_";
        more.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        while (rows.Items.Count != 2) await Task.Delay(5, ct);
        var size = (Size)Application.Current.FindResource("layout_reference_window");
        browser.Objects.Measure(size);
        browser.Objects.Arrange(new Rect(size));
        var first = rows.Items[0];
        var history = new System.Collections.Generic.List<MetadataObject?>();
        browser.SelectionChanged += history.Add;
        var before = replies.Calls;
        var table = new MetadataObject("fixture", "main", "", "t_first", MetadataKind.Table);

        void PressCell(int index = 0)
        {
            var cell = rows.Columns[1].GetCellContent(rows.Items[index]) ?? throw new InvalidDataException("table name cell");
            var press = new MouseButtonEventArgs(Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left)
                { RoutedEvent = Mouse.PreviewMouseDownEvent };
            cell.RaiseEvent(press);
            Check(!press.Handled, "native grid input remains available");
        }

        Press(view);
        PressCell();
        rows.SelectedItem = first;
        Check(history.Count == 2 && Equals(history[0], view.Tag) && history[1] == table, "initial tree to grid");
        foreach (var node in new[] { view, main, main, tables, tables })
        {
            Press(node);
            Check(history.Last() == (node.Tag as MetadataObject) && rows.SelectedItem == first, "tree takes preview");
            int count = history.Count;
            PressCell(1);
            Check(history.Count == count, "pressing a different row waits for native selection");
            PressCell();
            Check(history.Count == count + 1 && history.Last() == table && tree.SelectedItem == node,
                "reselecting the selected grid row restores the table after " + AutomationProperties.GetName(node));
            PressCell();
            Check(history.Count == count + 1 && rows.SelectedItem == first && rows.Items.Count == 2 &&
                filter.Text == "t_" && replies.Calls == before, "repeat press preserves pages and local filter");
        }
        rows.SelectedItems.Add(rows.Items[1]);
        Press(view);
        PressCell();
        Check(rows.SelectedItems.Count == 2 && Equals(history.Last(), view.Tag) && replies.Calls == before,
            "no speculative single preview during multi-selection");
        Console.WriteLine("PASS tree leaf, catalog and group to selected grid row, paging, filter and multi-selection");
    }

    // objects_page.table, objects_page.table.row, objects_page.table.row.menu, objects_page.filter,
    // objects_page.table.row.number, objects_page.table.row.name, objects_page.table.row.kind.
    // Triggers support opening DDL even while table and view data pages are unavailable.
    private static async Task ObjectRows(DisplayService display, CancellationToken ct)
    {
        var replies = new CatalogReplies { IncludeTemp = false };
        var reader = (MetadataReader)Activator.CreateInstance(typeof(MetadataReader),
            BindingFlags.Instance | BindingFlags.NonPublic, null, [new Host().Intercept(replies), "fixture"], null)!;
        using var browser = new BrowserView(reader, "sqlite");
        await browser.LoadAsync(ct);
        await browser.ActivateKindAsync(MetadataKind.Trigger);
        var panel = browser.Objects;
        var grid = (DataGrid)panel.FindName("Rows");
        var filter = (TextBox)panel.FindName("Filter");
        var size = (Size)panel.FindResource("layout_reference_window");
        FocusManager.SetIsFocusScope(panel, true);
        void Layout()
        {
            panel.Measure(size);
            panel.Arrange(new Rect(size));
            panel.UpdateLayout();
        }
        Layout();
        Check(grid.Items.Count == 100 && grid.SelectedItems.Count == 0, "new scope has no selection");
        var before = replies.Calls;
        var opened = new System.Collections.Generic.List<MetadataObject>();
        browser.OpenRequested += opened.Add;
        DataGridRow Row(int index) => grid.ItemContainerGenerator.ContainerFromIndex(index) as DataGridRow
            ?? throw new InvalidDataException($"missing Objects row {index}");
        FrameworkElement Cell(int index, int column) => grid.Columns[column].GetCellContent(grid.Items[index])
            ?? throw new InvalidDataException("missing Objects cell");
        void RightClick(int index, int column) => Cell(index, column).RaiseEvent(new MouseButtonEventArgs(
            Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Right) { RoutedEvent = Mouse.PreviewMouseDownEvent });
        void DoubleClick(int index, int column) => grid.RaiseEvent(new MouseButtonEventArgs(
            Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left)
            { RoutedEvent = Control.PreviewMouseDoubleClickEvent, Source = Cell(index, column) });
        // ObjectsPanel is internal to the desktop assembly. Read the mode inherited by the row.
        var keyboardInput = panel.GetType().GetMethod("GetKeyboardInput", BindingFlags.Public | BindingFlags.Static)!
            .CreateDelegate<Func<DependencyObject, bool>>();
        void Enter(int index)
        {
            // A detached panel has no HWND. Propagate WPF's focus-within state only along
            // this synthetic route, without changing the keyboard device or desktop focus.
            var cell = (DataGridCell)Cell(index, 1).Parent;
            SetFocusWithin(cell, true);
            try
            {
                Check(!keyboardInput(Row(index)), "right click enters the row in mouse mode");
                var arrow = new KeyEventArgs(Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, Key.Right)
                    { RoutedEvent = Keyboard.PreviewKeyDownEvent };
                cell.RaiseEvent(arrow);
                Check(!arrow.Handled, "preview leaves arrow navigation to the grid");
                Check(keyboardInput(Row(index)), "arrow enables keyboard input on the focused row");
                var next = (DataGridCell)Cell(index, 2).Parent;
                next.RaiseEvent(new KeyboardFocusChangedEventArgs(Keyboard.PrimaryDevice, Environment.TickCount, cell, next)
                    { RoutedEvent = Keyboard.PreviewGotKeyboardFocusEvent });
                Check(keyboardInput(Row(index)), "cell focus transfer preserves the initiating keyboard input");
                RightClick(index, 1);
                Check(!keyboardInput(Row(index)) && Row(index).IsKeyboardFocusWithin,
                    "mouse input resets keyboard mode without moving row focus");
                var key = new KeyEventArgs(Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, Key.Enter)
                    { RoutedEvent = Keyboard.PreviewKeyDownEvent };
                cell.RaiseEvent(key);
                Check(grid.IsKeyboardFocusWithin && Row(index).IsKeyboardFocusWithin && key.Handled,
                    "Enter handled in the focused row");
                Check(keyboardInput(Row(index)), "handled Enter restores keyboard input on the same row");
            }
            finally { SetFocusWithin(cell, false); }
        }

        RightClick(0, 0);
        Check(Row(0).IsSelected && grid.SelectedItems.Count == 1, "right click number selects row");
        grid.SelectedItems.Add(grid.Items[1]);
        RightClick(1, 2);
        DoubleClick(1, 1);
        Enter(1);
        Check(opened.Count == 0 && Row(0).IsSelected && Row(1).IsSelected,
            "right click preserves selection and activation ignores multiple rows");
        RightClick(2, 1);
        Check(grid.SelectedItems.Count == 1 && Row(2).IsSelected, "right click outside selection replaces it");
        Enter(2);
        var target = new MetadataObject("fixture", "main", "", "trigger_02", MetadataKind.Trigger);
        Check(opened.Single() == target && !grid.IsKeyboardFocusWithin && Row(2).IsSelected,
            "single Enter opens once and focus loss preserves selection");
        foreach (var column in grid.Columns)
        {
            grid.CurrentCell = new(grid.Items[2], column);
            var cell = (DataGridCell)Cell(2, column.DisplayIndex).Parent;
            Check(cell.Focusable && cell.IsTabStop, "each column remains a native keyboard target");
            FocusManager.SetFocusedElement(panel, cell);
            var tab = new KeyEventArgs(Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, Key.Tab)
                { RoutedEvent = Keyboard.PreviewKeyDownEvent };
            cell.RaiseEvent(tab);
            Check(!tab.Handled && keyboardInput(Row(2)), "Tab keeps native navigation in keyboard mode");
            var click = new MouseButtonEventArgs(Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left)
                { RoutedEvent = Mouse.PreviewMouseDownEvent };
            Cell(2, column.DisplayIndex).RaiseEvent(click);
            Check(!click.Handled && !keyboardInput(Row(2)), "left click restores pointer mode in every column");
            var modifier = new KeyEventArgs(Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, Key.LeftCtrl)
                { RoutedEvent = Keyboard.PreviewKeyDownEvent };
            cell.RaiseEvent(modifier);
            Check(!modifier.Handled && !keyboardInput(Row(2)), "modifier alone does not navigate a mouse selection");
            Check(FocusManager.GetFocusedElement(panel) == cell && Row(2).IsSelected &&
                grid.SelectedCells.Count == grid.Columns.Count, "column focus keeps full row selection");
        }
        FocusManager.SetFocusedElement(panel, filter);
        Check(FocusManager.GetFocusedElement(panel) == filter && Row(2).IsSelected, "focus leaves selection intact");
        // Tab from outside never reaches the grid's PreviewKeyDown handler. Replay
        // entry in the detached dispatcher without acquiring desktop focus.
        var input = InputManager.Current;
        var recent = typeof(InputManager).GetProperty(nameof(InputManager.MostRecentInputDevice))!;
        var previousDevice = input.MostRecentInputDevice;
        var entry = (DataGridCell)Cell(2, 1).Parent;
        try
        {
            foreach (var device in new InputDevice[] { Keyboard.PrimaryDevice, Mouse.PrimaryDevice, Keyboard.PrimaryDevice })
            {
                recent.SetValue(input, device);
                var arriving = new KeyboardFocusChangedEventArgs(Keyboard.PrimaryDevice, Environment.TickCount, filter, entry)
                    { RoutedEvent = Keyboard.PreviewGotKeyboardFocusEvent };
                entry.RaiseEvent(arriving);
                Check(!arriving.Handled && keyboardInput(Row(2)) == (device is KeyboardDevice) && Row(2).IsSelected,
                    "external entry and re-entry follow the initiating device without changing selection");
            }
        }
        finally { recent.SetValue(input, previousDevice); }
        var theme = display.Preferences.Theme;
        display.SetTheme(theme == "dark" ? "light" : "dark");
        Layout();
        Check(Row(2).IsSelected && grid.SelectedItems.Count == 1 && FocusManager.GetFocusedElement(panel) == filter,
            "theme change preserves selection without stealing focus");
        display.SetTheme(theme);
        Layout();
        DoubleClick(2, 2);
        Check(opened.Count == 2 && opened.Last() == target,
            "type cell opens selected identity once");

        grid.SelectedItems.Add(grid.Items[0]);
        filter.Text = "TRIGGER_02";
        Layout();
        Check(grid.Items.Count == 1 && Row(0).IsSelected &&
            AutomationProperties.GetAutomationId(Row(0)) == "objects_page.table.row.trigger_02",
            "filter intersects selected identities");
        filter.Clear();
        Layout();
        Check(grid.SelectedItems.Count == 1 && Row(2).IsSelected && !Row(0).IsSelected, "hidden selection stays cleared");
        var original = Enumerable.Range(0, grid.Items.Count)
            .Select(grid.ItemContainerGenerator.ContainerFromIndex).OfType<DataGridRow>().ToArray();
        var scroll = (ScrollViewer)grid.Template.FindName("DG_ScrollViewer", grid);
        async Task Scroll(bool end)
        {
            if (end) scroll.ScrollToEnd(); else scroll.ScrollToTop();
            Layout();
            await grid.Dispatcher.InvokeAsync(Layout, DispatcherPriority.ApplicationIdle, ct);
        }
        await Scroll(true);
        Check(grid.ItemContainerGenerator.ContainerFromIndex(2) == null &&
            original.Any(row => row.GetIndex() >= original.Length && !row.IsSelected) &&
            !Row(99).IsSelected && AutomationProperties.GetName(Row(99)).Contains("trigger_99"),
            "scroll retires selected container without selecting its replacement");
        await Scroll(false);
        Check(original.Any(row => row.GetIndex() >= 0) && Row(2).IsSelected && !Row(0).IsSelected &&
            grid.SelectedItems.Count == 1 && replies.Calls == before, "recycled rows restore selection locally");
        foreach (var (start, anchor) in new[] { (0, 0), (49, 50), (97, 99) })
        {
            scroll.ScrollToVerticalOffset(start);
            Layout();
            await grid.Dispatcher.InvokeAsync(Layout, DispatcherPriority.ApplicationIdle, ct);
            RightClick(anchor, 0);
            Check(grid.SelectedItems.Count == 1 && Row(anchor).IsSelected, "first, middle or last row");
            foreach (int index in Enumerable.Range(start, 3))
                if (index != anchor) grid.SelectedItems.Add(grid.Items[index]);
            RightClick(start + 2, 2);
            FocusManager.SetFocusedElement(panel, filter);
            Check(grid.SelectedItems.Count == 3 && grid.SelectedCells.Count == 3 * grid.Columns.Count &&
                Enumerable.Range(start, 3).All(i => Row(i).IsSelected &&
                    AutomationProperties.GetAutomationId(Row(i)) == $"objects_page.table.row.trigger_{i:D2}"),
                "contiguous selection spans all columns after recycling and focus transfer");
        }
        Check(replies.Calls == before && opened.Count == 2, "ranges neither fetch nor open objects");
        Console.WriteLine("PASS Objects full row, column focus, keyboard/mouse switching, right click, Enter, double click, filtering, recycling and contiguous ranges at first/middle/last");
    }

    // object_tree.tree.row.catalog, object_tree.tree.row.group, object_tree.tree.row.expander,
    // object_tree.search.status, objects_page.empty, inspector.catalog, inspector.empty.
    private static async Task CatalogSelection(CancellationToken ct)
    {
        var replies = new CatalogReplies();
        var reader = (MetadataReader)Activator.CreateInstance(typeof(MetadataReader),
            BindingFlags.Instance | BindingFlags.NonPublic, null, [new Host().Intercept(replies), "fixture"], null)!;
        using var browser = new BrowserView(reader, "sqlite");
        var navigation = (DockPanel)browser.Navigation;
        var tree = navigation.Children.OfType<TreeView>().Single();
        var search = navigation.Children.OfType<DockPanel>().Single().Children.OfType<TextBox>().Single();
        var status = navigation.Children.OfType<TextBlock>().Single();
        var rows = (DataGrid)browser.Objects.FindName("Rows");
        var scope = (TextBlock)browser.Objects.FindName("Scope");
        var counts = (TextBlock)browser.Objects.FindName("Status");
        var empty = (TextBlock)browser.Objects.FindName("Empty");
        var filter = (TextBox)browser.Objects.FindName("Filter");
        var retry = (Button)browser.Objects.FindName("Retry");
        var history = new System.Collections.Generic.List<MetadataObject?>();
        browser.SelectionChanged += history.Add;
        async Task Wait(Func<bool> ready, [System.Runtime.CompilerServices.CallerLineNumber] int line = 0)
        {
            try
            {
                while (!ready()) await Task.Delay(2, ct);
            }
            catch (OperationCanceledException)
            {
                throw new TimeoutException($"CatalogSelection line {line}, {scope.Text}, {counts.Text}, {replies.Calls} calls");
            }
        }
        static string Label(string key) => (string)Application.Current.FindResource(key);
        await browser.LoadAsync(ct);
        var main = tree.Items.OfType<TreeViewItem>().Single(i => i.Tag is MetadataObject { Name: "main" });
        var temp = tree.Items.OfType<TreeViewItem>().Single(i => i.Tag is MetadataObject { Name: "temp" });
        var tempId = new MetadataObject("fixture", "", "", "temp", MetadataKind.Catalog);
        var mainId = tempId with { Name = "main" };
        var tables = (TreeViewItem)temp.Items[0];
        var mainTables = (TreeViewItem)main.Items[0];
        mainTables.IsExpanded = true;
        await Wait(() => mainTables.Items.OfType<TreeViewItem>().Any(i => i.Tag is MetadataObject));
        var first = mainTables.Items.OfType<TreeViewItem>().Single();
        Press(first);
        Check(first.IsSelected && history.Single() is { Catalog: "main", Name: "t_first" }, "tree table preview");
        rows.SelectedIndex = 0;
        Check(history.Count == 1, "grid and tree share the same table identity");
        temp.IsExpanded = true;
        Check(history.Count == 1 && rows.SelectedIndex == 0 && !temp.IsSelected, "arrow only");
        Press(temp);
        Check(history.Count == 2 && history.Last() == tempId && temp.IsSelected && rows.SelectedItem == null &&
            scope.Text.StartsWith("temp "), "temp replaces table without transient or final empty preview");
        await Wait(() => empty.Visibility == Visibility.Visible);
        Check(empty.Text == Label("objects_page.status_empty") && history.Last() == tempId, "empty catalog");
        int before = replies.Calls;
        Press(tables);
        Check(tables.IsSelected && history.Last() == null && scope.Text.StartsWith("temp "), "empty group");
        Press(temp);
        Press(temp);
        Check(history.Last() == tempId && replies.Calls == before, "reselect without reads");
        tables.IsExpanded = true;
        await Wait(() => tables.Items.OfType<TreeViewItem>().Any(i => i.Header is StackPanel && replies.Calls > before &&
            AutomationProperties.GetName(i) != Label("objects_page.status_loading")));
        Check(AutomationProperties.GetName((TreeViewItem)tables.Items[0]) == Label("object_tree.kind_tables_empty"),
            "empty group uses its own resource");
        search.Text = "missing";
        Check(status.Visibility == Visibility.Visible && status.Text == Label("object_tree.search_local_empty") &&
            temp.Visibility == Visibility.Collapsed, "empty note is not a search match");
        search.Text = "  TeMp ";
        Check(status.Text == Label("object_tree.search_local_scope") && temp.Visibility == Visibility.Visible,
            "loaded catalog search");
        search.Clear();
        Check(temp.IsSelected && history.Last() == tempId && replies.Calls == before + 1, "clear restores temp");
        main.IsExpanded = false;
        search.Text = "t_first";
        Check(main.IsExpanded && first.Visibility == Visibility.Visible, "reveal loaded search result");
        main.IsExpanded = false;
        search.Text = "t_f";
        Check(!main.IsExpanded, "respect explicit collapse during filtering");
        search.Clear();
        Check(!main.IsExpanded && history.Last() == tempId && replies.Calls == before + 1,
            "search preserves normal expansion and reads no additional pages");

        Press(main);
        await Wait(() => rows.Items.Count == 1);
        rows.SelectedIndex = 0;
        Press(main);
        filter.Text = "missing";
        filter.Clear();
        Check(history.Last() == mainId && rows.Items.Count == 1, "same catalog beats previous grid preview");
        await browser.ActivateKindAsync(MetadataKind.View);
        Check(main.IsSelected && history.Last() == mainId, "toolbar keeps catalog preview");
        rows.SelectedIndex = 0;
        var enter = new KeyEventArgs(Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, Key.Enter)
            { RoutedEvent = Keyboard.PreviewKeyDownEvent };
        main.RaiseEvent(enter);
        Check(enter.Handled, $"Enter reaches selected catalog (selected={tree.SelectedItem == main}, " +
            $"visible={main.Visibility}, filtersEmpty={search.Text.Length == 0 && filter.Text.Length == 0})");
        Check(history.Last() == mainId, "Enter restores the catalog preview identity");
        Check(browser.ActiveKind == MetadataKind.Table, $"Enter reactivates Tables (actual={browser.ActiveKind})");
        await Wait(() => rows.Items.Count == 1);

        var root = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        replies.RootGate = root.Task;
        before = replies.Calls;
        var refresh = browser.LoadAsync(ct);
        await Wait(() => replies.Calls > before);
        Press(temp);
        // The session serializes reads. The identity must change before the queued page can start.
        Check(history.Last() == tempId && rows.Items.Count == 0, "queued temp has its own preview");
        int count = history.Count;
        root.SetResult();
        await refresh;
        await Wait(() => empty.Visibility == Visibility.Visible);
        Check(history.Count == count && history.Last() == tempId && temp.IsSelected, "late root preserves temp");
        Press(main);
        await Wait(() => rows.Items.Count == 1);
        var late = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        replies.TempGate = late.Task;
        before = replies.Calls;
        Press(temp);
        await Wait(() => replies.Calls > before);
        Check(counts.Text == Label("objects_page.status_loading"), "pending page has no confirmed counts");
        Press(main);
        late.SetResult();
        await Wait(() => rows.Items.Count == 1);
        Check(history.Last() == mainId && scope.Text.StartsWith("main "), "late empty response after return");
        replies.Denied = true;
        Press(temp);
        await Wait(() => retry.Visibility == Visibility.Visible);
        Check(history.Last() == tempId && empty.Visibility != Visibility.Visible, "failure retains catalog");
        Check(counts.Text == Label("objects_page.status_read_failed")
            .Replace("{headline}", Label("data_page.err_permission_denied_head"))
            .Replace("{code}", "metadata.permission_denied"), "failed first read is not an empty result");
        replies.Denied = false;
        retry.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        await Wait(() => empty.Visibility == Visibility.Visible);
        Check(history.Last() == tempId, "retry retains catalog");
        replies.IncludeTemp = false;
        await browser.LoadAsync(ct);
        Check(history.Last() == null && scope.Text == "" && browser.ActiveKind == null, "removed catalog");
        replies.IncludeTemp = true;
        await browser.LoadAsync(ct);
        Check(history.Last() == null && scope.Text == "" && tree.SelectedItem == null,
            "returning catalog requires explicit selection");
        Press(tree.Items.OfType<TreeViewItem>().Single(i => i.Tag is MetadataObject { Name: "temp" }));
        Check(history.Last() == tempId && scope.Text.StartsWith("temp "), "explicit reselection after removal");
        await Wait(() => empty.Visibility == Visibility.Visible);
        Console.WriteLine("PASS catalog identity, empty group, search, reactivation, Enter, late reads, retry and removal");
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
        if (schemas)
        {
            MetadataObject? preview = null;
            browser.SelectionChanged += item => preview = item;
            var rows = (DataGrid)browser.Objects.FindName("Rows");
            var schema = (TreeViewItem)catalogs[0].Items[0];
            Press(schema);
            while (rows.Items.Count == 0) await Task.Delay(5, ct);
            Check(Equals(preview, schema.Tag) && browser.ActiveKind == MetadataKind.Table,
                driver + " schema owns the preview and the Objects scope");
            rows.SelectedIndex = 0;
            int prior = calls();
            Press(catalogs[1]);
            Check(Equals(preview, catalogs[1].Tag) && rows.Items.Count == 0 && browser.ActiveKind == null &&
                calls() == prior, driver + " catalog cannot inherit the previous schema or read an inferred one");
        }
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
            Check(calls() == before + levels.Count + 1, "root pagination must not cancel child refresh");
            // The new catalog has no loaded matching child. Verify the complete
            // collection after clearing the projection, without any extra reads.
            search.Clear();
            Check(tree.Items.Count == 4 && calls() == before + levels.Count + 1,
                "root pagination retains the unfiltered catalog and all refreshed child reads");
            search.Text = "item";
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

    private static void SetFocusWithin(UIElement origin, bool focused)
    {
        var within = typeof(UIElement).GetField("FocusWithinProperty", BindingFlags.Static |
            BindingFlags.NonPublic)!.GetValue(null)!;
        var change = within.GetType().GetMethods(BindingFlags.Instance | BindingFlags.NonPublic)
            .Single(m => m.Name == "OnOriginValueChanged" && m.GetParameters().Length == 3);
        change.Invoke(within, [focused ? null : origin, focused ? origin : null, null]);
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
using var invalidEmpty = new BrowserPage(new(catalog), (_, _) =>
    Task.FromResult(new MetadataPage("other", catalog, [], "", 0, false, null)));
await invalidEmpty.RefreshAsync();
Check(invalidEmpty.Error == "metadata.page", "empty results must belong to the requested session");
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

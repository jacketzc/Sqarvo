using System;
using System.Linq;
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
using Sqarvo.Core.Workspace;
using Sqarvo.Desktop.Browser;
using Sqarvo.Desktop.Display;
using Sqarvo.Desktop.Views;
using Sqarvo.Infrastructure.Metadata;
using Sqarvo.Infrastructure.Rpc;
using Sqarvo.Services.V1;
using Sqarvo.Services.V1.Profiles;

// object_tree.tree.row.conn, object_tree.tree.row, object_tree.tree.row.expander.
// Detached BAML and synthetic profiles only. No Show, Loaded, backend or OS input.
internal static class TreeChecks
{
    private const BindingFlags Instance = BindingFlags.Instance | BindingFlags.NonPublic;
    private static int passed;

    private static void Check(bool condition, string action)
    {
        if (!condition) throw new InvalidOperationException(action);
        passed++;
    }

    [STAThread]
    public static int Main()
    {
        try
        {
            var app = new Application();
            bool contrast = true;
            using var display = new DisplayService(app, new(Language: "en"),
                () => new Rect(0, 0, 4096, 4096), () => contrast, () => "en");
            var frame = new DispatcherFrame();
            var test = app.Dispatcher.InvokeAsync(() => Profiles(display)).Task.Unwrap()
                .WaitAsync(TimeSpan.FromSeconds(20));
            _ = test.ContinueWith(_ => frame.Continue = false, TaskScheduler.Default);
            Dispatcher.PushFrame(frame);
            test.GetAwaiter().GetResult();
            foreach (string tier in new[] { "comfortable", "large", "compact" })
            {
                contrast = tier == "large";
                display.RefreshSystem();
                display.SetTheme(tier == "compact" ? "dark" : "light");
                Check(display.TrySetTier(tier), "select tier");
                Rows(display);
            }
            Console.WriteLine($"PASS tree navigation and profile accessibility ({passed})");
            return 0;
        }
        catch (Exception e)
        {
            Console.Error.WriteLine($"FAIL after {passed}: {e}");
            return 1;
        }
    }

    private static async Task Profiles(DisplayService display)
    {
        var shell = new MainWindow(display, null);
        void Invoke(string method, params object[] args) =>
            typeof(MainWindow).GetMethod(method, Instance)!.Invoke(shell, args);
        var list = (TreeView)typeof(MainWindow).GetField("connections", Instance)!.GetValue(shell)!;
        // object_tree.header, object_tree.search.box, object_tree.search.status, object_tree.tree.row.conn
        var sidebar = (DockPanel)list.Parent;
        var search = Host.Find(sidebar, "object_tree.search.box") as TextBox;
        Check(search != null && !search.IsEnabled && !string.IsNullOrEmpty(AutomationProperties.GetName(search)) &&
            search.ToolTip != null, "search remains present with no profiles");
        Invoke("ShowWorkspace");
        Check(Host.Find(sidebar, "object_tree.search.box") == search, "workspace retains the startup editor");
        var order = sidebar.Children.OfType<FrameworkElement>().ToList();
        var header = order.Single(row => Host.Find(row, "object_tree.header.more") != null);
        var bar = order.Single(row => Host.Find(row, "object_tree.search.box") != null);
        Check(order.IndexOf(header) < order.IndexOf(bar) && order.IndexOf(bar) < order.IndexOf(list),
            "navigation heading then fixed search then saved connections");
        TreeViewItem Add(string name, string? id = null, string storedName = "fixture.sqlite",
            ConnectionParams? server = null)
        {
            id ??= Guid.NewGuid().ToString();
            var saved = typeof(ProfileInfo).Assembly.GetType("Sqarvo.Infrastructure.Connections.SavedConnection", true)!;
            var raw = Activator.CreateInstance(saved, Instance | BindingFlags.Public, null,
                [new ConnectionProfile { ProfileId = id, Name = storedName, DisplayName = name, Revision = 1,
                    FilePath = server == null ? "fixture.sqlite" : "",
                    Params = server ?? new ConnectionParams { DriverId = "sqlite", Host = "fixture.sqlite" } }], null);
            Invoke("AddProfile", Activator.CreateInstance(typeof(ProfileInfo), Instance, null, [raw], null)!);
            return list.Items.OfType<TreeViewItem>().Single(i => AutomationProperties.GetAutomationId(i) == "profile." + id);
        }
        void Arrange(double width)
        {
            var available = new Size(width, 500);
            list.Measure(available);
            list.Arrange(new Rect(available));
            list.UpdateLayout();
        }
        var first = Add("Fixture");
        Arrange(500);
        Check(first.ToolTip == null && AutomationProperties.GetName(first) == "Fixture", "full name without echo");
        Arrange(60);
        Check(first.ToolTip is ToolTip { Content: "Fixture" }, "truncated name available");
        Arrange(30);
        Check(first.ToolTip is ToolTip { Content: "Fixture" }, "name still available when only the icon fits");
        Arrange(500);
        Check(first.ToolTip == null, "widen removes tooltip");
        var twin = Add("Fixture");
        Check(search!.IsEnabled, "disconnected profiles are searchable");
        search.Text = " 中文 ";
        Check(first.Visibility == Visibility.Collapsed && twin.Visibility == Visibility.Collapsed,
            "filter disconnected profiles");
        search.Clear();
        Arrange(500);
        foreach (var item in new[] { first, twin })
        {
            string identity = $"Fixture ({((ProfileInfo)item.Tag).Id})";
            Check(item.ToolTip is ToolTip tip && Equals(tip.Content, identity) &&
                AutomationProperties.GetHelpText(item) == identity && AutomationProperties.GetName(item) == "Fixture",
                "identical names distinguished");
        }
        first.IsSelected = true;
        twin.IsSelected = true;
        Check(!first.IsSelected && twin.IsSelected, "switch profile");
        var renamed = Add("中文连接" + new string('x', 200), ((ProfileInfo)twin.Tag).Id);
        search.Text = "中文";
        Check(first.Visibility == Visibility.Collapsed && renamed.Visibility == Visibility.Visible,
            "Chinese alias matches without connecting");
        search.Text = "FIXTURE.sqlite";
        Check(renamed.Visibility == Visibility.Visible, "profile name remains searchable behind an alias");
        search.Clear();
        Arrange(500);
        string firstId = ((ProfileInfo)first.Tag).Id;
        Check(first.ToolTip == null && !AutomationProperties.GetHelpText(first).Contains(firstId), "rename duplicate");
        Check(renamed.ToolTip is ToolTip full && Equals(full.Content, AutomationProperties.GetName(renamed)) &&
            Equals(full.Content, ((ProfileInfo)renamed.Tag).Name), "long name survives rename");
        var duplicate = Add("Fixture");
        var third = Add("Fixture");
        var distinct = Add("fixture");
        Arrange(500);
        Check(distinct.ToolTip == null && AutomationProperties.GetHelpText(third).Contains(((ProfileInfo)third.Tag).Id),
            "case-sensitive groups and third matching name");
        Invoke("RemoveProfile", third.Tag);
        Check(AutomationProperties.GetHelpText(first).Contains(firstId) && duplicate.ToolTip is ToolTip,
            "two remaining matches still need disambiguation");
        Invoke("RemoveProfile", duplicate.Tag);
        Check(first.ToolTip == null && !AutomationProperties.GetHelpText(first).Contains(firstId), "remove duplicate");
        Invoke("SetOnline", firstId, true);
        Check(AutomationProperties.GetItemStatus(first) == display.Text("object_tree.badge_connected"), "online status");
        await ReturnFocusToConnection(shell, list, first);
        var aliased = Add("Fixture 西区", storedName: "Archive-North");
        await LocalSearch(shell, list, aliased, distinct, Add("Fixture offline"), search);
        var fallback = Add("", storedName: "");
        search.Text = "fixture.sqlite";
        Check(AutomationProperties.GetName(fallback) == "fixture.sqlite" && fallback.Visibility == Visibility.Visible &&
            aliased.Visibility == Visibility.Collapsed, "only the visible fallback label exposes a file name");
        search.Clear();
        var server = Add("Warehouse", storedName: "Reporting", server: new ConnectionParams
        {
            DriverId = "mysql", Host = "private.invalid", Username = "hidden-account", Database = "hidden-db",
            CredentialRef = "sqarvo:conn/" + Guid.NewGuid()
        });
        foreach (var hidden in new[] { "private.invalid", "hidden-account", "hidden-db", "sqarvo:conn/" })
        {
            search.Text = hidden;
            Check(server.Visibility == Visibility.Collapsed, "hidden connection fields are not searchable");
        }
        search.Clear();
        Invoke("SetOnline", firstId, false);
        Check(AutomationProperties.GetItemStatus(first) == display.Text("object_tree.badge_disconnected"), "offline status");
        // ObserveAsync clears the two dictionaries and the list together on service loss.
        foreach (var field in new[] { "profiles", "nodes" })
            ((System.Collections.IDictionary)typeof(MainWindow).GetField(field, Instance)!.GetValue(shell)!).Clear();
        list.Items.Clear();
        Check(!search.IsEnabled && Host.Find(sidebar, "object_tree.search.box") == search, "offline search state");
        var restored = Add("Fixture", firstId);
        Arrange(500);
        Check(restored.ToolTip == null && AutomationProperties.GetHelpText(restored) == "",
            "service reset does not leave a duplicate");

        Invoke("RemoveProfile", restored.Tag);
        var savedProfiles = Enumerable.Range(0, 100).Select(i => Add($"profile_{i}")).ToArray();
        savedProfiles[0].IsSelected = true;
        foreach (var term in new[] { "", "profile_99", "profile_", "" })
        {
            search.Text = term;
            Arrange(500);
            await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
            int realized = Enumerable.Range(0, list.Items.Count)
                .Count(i => list.ItemContainerGenerator.ContainerFromIndex(i) != null);
            int matches = list.Items.OfType<TreeViewItem>().Count(row => row.Visibility == Visibility.Visible);
            Check(matches == (term == "profile_99" ? 1 : 100) && realized is > 0 and < 100,
                $"profile projection {term} realizes a bounded subset ({realized}/100)");
        }
        Check(list.SelectedItem == savedProfiles[0], "clearing sparse filter restores profile selection");
        search.Text = "profile_99";
        var extraMatch = Add("profile_99");
        Check(list.Items.Count == 2 && AutomationProperties.GetHelpText(extraMatch).Contains(((ProfileInfo)extraMatch.Tag).Id),
            "index added profile without losing duplicates during search");
        Invoke("RemoveProfile", savedProfiles[1].Tag);
        Invoke("RemoveProfile", extraMatch.Tag);
        Check(list.Items.Count == 1 && list.Items[0] == savedProfiles[99], "remove both hidden and matching profiles");
        search.Clear();
        Check(list.Items.Count == 99 && list.SelectedItem == savedProfiles[0], "full profile set and selection restored");
    }

    // Reuse Host's replies with separate physical identities. Never call a real channel.
    private sealed class SearchReplies : Interceptor
    {
        internal int Calls;
        internal string Name = "t_first";
        internal string? LastSession;
        internal TaskCompletionSource? PendingRoot;
        internal TaskCompletionSource? Release;
        internal bool FullPage;
        internal GetDdlRequest? Ddl;
        public override AsyncUnaryCall<TResponse> AsyncUnaryCall<TRequest, TResponse>(TRequest request,
            ClientInterceptorContext<TRequest, TResponse> context, AsyncUnaryCallContinuation<TRequest, TResponse> next)
        {
            async Task<TResponse> Reply()
            {
                if (request is GetDdlRequest ddl)
                {
                    // Verify the actual request and stop before the shell can open a definition window.
                    Ddl = ddl;
                    throw new RpcException(new Status(StatusCode.Unavailable, "fixture"));
                }
                if (request is ListNodesRequest nodes)
                {
                    LastSession = nodes.Parent.SessionId;
                    if (nodes.Parent.Name == "" && PendingRoot != null)
                    {
                        PendingRoot.TrySetResult();
                        await Release!.Task;
                    }
                }
                Interlocked.Increment(ref Calls);
                using var call = next(request, context);
                var response = await call.ResponseAsync;
                if (request is ListNodesRequest query && response is ListNodesResponse page)
                {
                    foreach (var node in page.Nodes)
                    {
                        node.Reference.SessionId = query.Parent.SessionId;
                        if (node.Reference.Name == "t_first") node.Reference.Name = node.DisplayName = Name;
                    }
                    if (FullPage && query.Parent.Name == "")
                    {
                        for (int i = 1; i < 100; i++)
                        {
                            var node = page.Nodes[0].Clone();
                            node.Reference.Name = node.DisplayName = $"catalog_{i}";
                            page.Nodes.Add(node);
                        }
                    }
                    if (query.Filter?.Kinds.Contains(ObjectKind.Trigger) == true)
                    {
                        page.Nodes[0].Reference.Kind = ObjectKind.Trigger;
                        page.Nodes[0].Reference.Name = page.Nodes[0].DisplayName = "match_trigger";
                    }
                    else if (FullPage && query.Filter?.Kinds.Contains(ObjectKind.Table) == true)
                    {
                        for (int i = 1; i < 100; i++)
                        {
                            var node = page.Nodes[0].Clone();
                            node.Reference.Name = node.DisplayName = $"match_{i}";
                            page.Nodes.Add(node);
                        }
                    }
                }
                return response;
            }
            return new(Reply(), Task.FromResult(new Metadata()), () => Status.DefaultSuccess, () => new(), () => { });
        }
    }

    private sealed record SessionTree(WorkspaceConnection Owner, BrowserView View, TreeView Tree,
        TreeViewItem Catalog, TreeViewItem Tables);

    private sealed class DetachedSource : PresentationSource
    {
        public override Visual RootVisual { get; set; } = null!;
        public override bool IsDisposed => false;
        protected override CompositionTarget GetCompositionTargetCore() => null!;
    }

    // object_tree.search.box, objects_page.filter, objects_page.toolbar.refresh.
    // Route keys from the two editors through the real window. A detached source
    // cannot set Keyboard.Modifiers, so pass the chords to the same target resolver.
    private static void SearchComposition(MainWindow shell, TextBox search, BrowserView browser, SearchReplies replies)
    {
        var filter = (TextBox)browser.Objects.FindName("Filter");
        int calls = replies.Calls;
        foreach (var box in new[] { search, filter })
        {
            FocusManager.SetFocusedElement(shell, box);
            box.ApplyTemplate();
            box.Text = "t_first";
            var ime = new TextComposition(InputManager.Current, box, "", TextCompositionAutoComplete.Off);
            void Compose(RoutedEvent phase) => box.RaiseEvent(new TextCompositionEventArgs(Keyboard.PrimaryDevice, ime)
                { RoutedEvent = phase });
            void Route(Key key, bool composing)
            {
                bool routed = false;
                void Observe(object sender, KeyEventArgs e)
                {
                    if (e.OriginalSource != box || e.Key != key) return;
                    routed = true;
                    if (key != Key.F) return;
                    Check(shell.SearchTarget(e, ModifierKeys.Control) == (composing ? null : search) &&
                        shell.SearchTarget(e, ModifierKeys.Control | ModifierKeys.Shift) == (composing ? null : filter),
                        "window search shortcuts respect the composing editor");
                }
                var input = new KeyEventArgs(Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, key)
                    { RoutedEvent = Keyboard.PreviewKeyDownEvent };
                shell.AddHandler(Keyboard.PreviewKeyDownEvent, new KeyEventHandler(Observe), true);
                try { box.RaiseEvent(input); }
                finally { shell.PreviewKeyDown -= Observe; }
                Check(routed && !input.Handled && box.Text == "t_first" && replies.Calls == calls,
                    $"{AutomationProperties.GetAutomationId(box)} routes {key} without changing scope");
            }
            Route(Key.F, false);
            Compose(TextCompositionManager.PreviewTextInputStartEvent);
            Compose(TextCompositionManager.PreviewTextInputUpdateEvent);
            Route(Key.F, true);
            Route(Key.F5, true);
            Route(Key.Escape, true);
            var clear = (Button)box.Template.FindName("Clear", box);
            clear.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            Check(box.Text == "t_first" && FocusManager.GetFocusedElement(shell) == box,
                "invocation during composition keeps the editor and committed text");
            Compose(TextCompositionManager.PreviewTextInputEvent);
            Route(Key.F, false);
            clear.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            Check(box.Text == "" && replies.Calls == calls && FocusManager.GetFocusedElement(shell) == box,
                "clear resumes after composition without reading metadata");
        }
        Console.WriteLine("PASS main window search IME, routed F/F5/Escape, synthetic Ctrl+F and Ctrl+Shift+F targets");
    }

    // object_tree.search.box, object_tree.search.status, object_tree.tree, object_tree.tree.row.group
    private static async Task LocalSearch(MainWindow shell, TreeView list, TreeViewItem a, TreeViewItem b,
        TreeViewItem offline, TextBox box)
    {
        object Field(string name) => typeof(MainWindow).GetField(name, Instance)!.GetValue(shell)!;
        object Make(Type type, params object?[] args) =>
            Activator.CreateInstance(type, Instance | BindingFlags.Public, null, args, null)!;
        var pages = (TabWorkspace)Field("pages");
        var active = (System.Collections.IDictionary)Field("active");
        var explorer = (ContentControl)Field("explorer");
        var replies = new SearchReplies();
        var size = (Size)shell.FindResource("layout_reference_window");
        async Task<SessionTree> Load(TreeViewItem row, string id)
        {
            var info = (ProfileInfo)row.Tag;
            var session = Make(typeof(ProfileInfo).Assembly.GetType("Sqarvo.Infrastructure.Connections.ConnectionSession", true)!,
                null, typeof(ProfileInfo).GetProperty("Source", Instance)!.GetValue(info),
                new ConnectResponse { ConnectionId = id + "-connection", SessionId = id });
            var reader = Make(typeof(MetadataReader), new Host().Intercept(replies), id);
            var owner = (WorkspaceConnection)Make(typeof(WorkspaceConnection), info, session, reader);
            var registration = pages.RegisterBrowseSession(pages.Backend!.Value,
                new(owner.ConnectionId, owner.SessionId)) ?? throw new InvalidOperationException("browse registration");
            ((System.Collections.IDictionary)Field("registrations")).Add(owner, registration);
            active.Add(info.Id, owner);
            await (Task)typeof(MainWindow).GetMethod("CreateBrowserAsync", Instance)!.Invoke(shell, [owner])!;
            var tree = (TreeView)(Host.Find(row, "object_tree.tree") ?? Host.Find(explorer, "object_tree.tree")!);
            tree.Measure(size);
            tree.Arrange(new Rect(size));
            var main = tree.Items.OfType<TreeViewItem>().Single(row => row.Tag is MetadataObject { Name: "main" });
            var tables = main.Items.OfType<TreeViewItem>().First();
            tables.IsExpanded = true;
            while (!tables.Items.OfType<TreeViewItem>().Any(x => x.Tag is MetadataObject)) await Dispatcher.Yield();
            var host = ((System.Collections.IDictionary)Field("browsers"))[owner]!;
            var view = (BrowserView)host.GetType().GetProperty("View", Instance)!.GetValue(host)!;
            return new(owner, view, tree, main, tables);
        }
        void Retire(WorkspaceConnection owner)
        {
            active.Remove(owner.Profile.Id);
            typeof(MainWindow).GetMethod("RetireBrowser", Instance)!.Invoke(shell, [owner]);
            var registration = pages.FindBrowseSession(pages.Backend!.Value, owner.SessionId)!;
            ((System.Collections.IDictionary)Field("registrations")).Remove(owner);
            Check(pages.ConfirmBrowseReleased(registration), "release synthetic session");
        }
        var left = await Load(a, "first");
        ((TreeViewItem)left.Tables.Items[0]).IsSelected = true;
        left.Catalog.IsExpanded = false;
        var right = await Load(b, "second");
        SearchComposition(shell, box, right.View, replies);
        var leaf = (TreeViewItem)right.Tables.Items[0];
        leaf.IsSelected = true;
        right.Tables.IsExpanded = false;
        var target = pages.Navigation;
        var scope = pages.ObjectsScope;
        int calls = replies.Calls;
        FocusManager.SetFocusedElement(shell, box);
        // object_tree.search.box: the inactive profile has distinct stored and visible
        // names. Its file name is neither, and filtering must not activate it.
        foreach (var name in new[] { "  ARCHIVE-north ", "西区" })
        {
            box.Text = name;
            Check(a.Visibility == Visibility.Visible && b.Visibility == Visibility.Collapsed &&
                left.Catalog.IsExpanded && Host.Find(a, "object_tree.tree") == left.Tree,
                "stored name and GUI alias each reveal the same loaded branch");
            Check(replies.Calls == calls && Field("selected") == right.Owner && list.SelectedItem == b &&
                pages.Navigation == target && pages.ObjectsScope == scope, "name search preserves active session without RPC");
            box.Clear();
            Check(replies.Calls == calls && Field("selected") == right.Owner && list.SelectedItem == b &&
                pages.Navigation == target && pages.ObjectsScope == scope && right.Tree.SelectedItem == leaf &&
                !left.Catalog.IsExpanded && !right.Tables.IsExpanded, "clearing a name restores both trees without RPC");
        }
        box.Text = "fixture.sqlite";
        Check(a.Visibility == Visibility.Collapsed && b.Visibility == Visibility.Visible,
            "file name matches only when it is a profile name");
        box.Text = "  T_FIRST ";
        list.Measure(size);
        list.Arrange(new Rect(size));
        Check(Host.Find(a, "object_tree.tree") == left.Tree && Host.Find(b, "object_tree.tree") == right.Tree &&
            a.IsAncestorOf(left.Tree) && b.IsAncestorOf(right.Tree) &&
            a.Visibility == Visibility.Visible && b.Visibility == Visibility.Visible &&
            left.Catalog.IsExpanded && right.Tables.IsExpanded && leaf.Visibility == Visibility.Visible &&
            ((MetadataObject)((TreeViewItem)left.Tables.Items[0]).Tag).SessionId == "first" &&
            ((MetadataObject)leaf.Tag).SessionId == "second", "simultaneous loaded results under their own profiles");
        box.Text = "missing";
        Check(a.Visibility == Visibility.Collapsed && b.Visibility == Visibility.Collapsed &&
            pages.Navigation == target && pages.ObjectsScope == scope && Field("selected") == right.Owner,
            "hiding selection does not redirect commands");
        Check(((Button)Field("collapseAll")).Visibility == Visibility.Collapsed,
            "active browser alone cannot make an empty projection collapsible");
        box.Text = "Fixture";
        Check(leaf.Visibility == Visibility.Visible && right.Tables.IsExpanded && left.Catalog.IsExpanded,
            "parent hit reveals cached descendants");
        box.Clear();
        explorer.Measure(size);
        explorer.Arrange(new Rect(size));
        Check(!left.Catalog.IsExpanded && !right.Tables.IsExpanded && right.Tree.SelectedItem == leaf &&
            pages.Navigation == target && pages.ObjectsScope == scope && list.SelectedItem == b &&
            Host.Find(explorer, "object_tree.tree") == right.Tree && replies.Calls == calls &&
            FocusManager.GetFocusedElement(shell) == box, "clear restores selection, focus and expansion without RPC");
        box.Text = "t_first";
        var firstLeaf = (TreeViewItem)left.Tables.Items[0];
        ((FrameworkElement)firstLeaf.Header).RaiseEvent(new MouseButtonEventArgs(
            Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left) { RoutedEvent = Mouse.PreviewMouseDownEvent });
        Check(Field("selected") == left.Owner && pages.Navigation?.BrowseSessionId == "first" &&
            left.Tree.SelectedItem == firstLeaf && box.Text == "t_first" &&
            NavigationRow.GetIsCurrent(firstLeaf) && !NavigationRow.GetIsCurrent(leaf),
            "explicit hit activates its own session with only one current result");
        right.Tables.IsExpanded = false;
        right.Tables.IsExpanded = true;
        Check(right.Tree.SelectedItem == leaf && NavigationRow.GetIsCurrent(firstLeaf) &&
            !NavigationRow.GetIsCurrent(leaf) && pages.Navigation?.BrowseSessionId == "first" &&
            replies.Calls == calls, "same-name cached hit stays inactive after collapse and re-expansion");
        var refresh = (Button)Host.Find((DependencyObject)list.Parent, "object_tree.refresh")!;
        replies.Name = "t_changed";
        refresh.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        while (!left.Tables.Items.OfType<TreeViewItem>().Any(x => x.Tag is MetadataObject { Name: "t_changed" }))
            await Dispatcher.Yield();
        Check(replies.LastSession == "first" && a.Visibility == Visibility.Collapsed && b.Visibility == Visibility.Visible &&
            Field("selected") == left.Owner, "refresh affects current connection without switching to a visible hit");
        replies.PendingRoot = new(TaskCreationOptions.RunContinuationsAsynchronously);
        replies.Release = new(TaskCreationOptions.RunContinuationsAsynchronously);
        var late = right.View.LoadAsync(default);
        await replies.PendingRoot.Task;
        replies.PendingRoot = null;
        Retire(right.Owner);
        Check(Host.Find(b, "object_tree.tree") == null && b.Visibility == Visibility.Collapsed,
            "retired hits removed");
        replies.Name = "t_fresh";
        var fresh = await Load(b, "replacement");
        replies.Release.SetResult();
        await late;
        Check(b.Visibility == Visibility.Collapsed && box.Text == "t_first", "reconnect cannot reuse stale hits");
        box.Text = "t_fresh";
        Check(a.Visibility == Visibility.Collapsed && Host.Find(b, "object_tree.tree") == fresh.Tree,
            "replacement owns new results");
        box.Clear();
        Check(fresh.Catalog.IsExpanded && Host.Find(explorer, "object_tree.tree") == fresh.Tree,
            "late refresh cannot replace a reconnected browser or its initial expansion");
        Retire(fresh.Owner);
        Retire(left.Owner);

        FocusManager.SetFocusedElement(shell, null);
        Console.WriteLine("PASS local search across loaded sessions, clear, switch and reconnect");

        replies.Name = "match_first";
        replies.FullPage = true;
        size = new Size((double)shell.FindResource("sidebar_width"), (double)shell.FindResource("workspace_target_height"));
        left = await Load(a, "first-large");
        right = await Load(b, "second-large");
        await CheckProjection(shell, list, box, offline, left, right, replies, size);
        Retire(right.Owner);
        Retire(left.Owner);
    }

    // object_tree.search.box, object_tree.tree.row.expander, object_tree.header.collapse_all,
    // object_tree.ctx_menu.commands.ddl. Keep both native session trees in one bounded sidebar.
    private static async Task CheckProjection(MainWindow shell, TreeView list, TextBox box, TreeViewItem offline,
        SessionTree left, SessionTree right, SearchReplies replies, Size bounds)
    {
        object? Field(string name) => typeof(MainWindow).GetField(name, Instance)!.GetValue(shell);
        var pages = (TabWorkspace)Field("pages")!;
        var sidebar = (DockPanel)list.Parent;
        async Task Layout()
        {
            sidebar.Measure(bounds);
            sidebar.Arrange(new Rect(bounds));
            sidebar.UpdateLayout();
            await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        }
        static int Realized(TreeViewItem group) => Enumerable.Range(0, group.Items.Count)
            .Count(index => group.ItemContainerGenerator.ContainerFromIndex(index) != null);
        await Layout();
        int ordinary = Realized(right.Tables);
        Check(right.Tables.Items.Count == 100 && left.Tables.Items.Count == 100 &&
            ordinary is > 0 and < 100, "ordinary tree virtualizes a full page");
        int calls = replies.Calls;
        var owner = pages.Navigation;
        foreach (var term in new[] { "catalog_99", "catalog_", "" })
        {
            box.Text = term;
            await Layout();
            foreach (var tree in new[] { left.Tree, right.Tree })
            {
                tree.BringIntoView();
                await Layout();
                int count = Enumerable.Range(0, tree.Items.Count)
                    .Count(i => tree.ItemContainerGenerator.ContainerFromIndex(i) != null);
                int matches = tree.Items.OfType<TreeViewItem>().Count(row => row.Visibility == Visibility.Visible);
                Check(matches == (term == "" ? 100 : term == "catalog_" ? 99 : 1) &&
                    count < 100 && (count > 0 || (term == "" && tree == left.Tree)) &&
                    pages.Navigation == owner && replies.Calls == calls,
                    $"catalog projection {term} realizes a bounded subset ({count}/100) without RPC");
            }
        }
        box.Text = "match_";
        await Layout();
        foreach (var branch in new[] { left.Tables, right.Tables })
        {
            branch.BringIntoView();
            await Layout();
            var count = Realized(branch);
            Check(count is > 0 and < 100, $"search realizes a bounded subset ({count}/100)");
        }
        var projected = (Realized(left.Tables), Realized(right.Tables));
        var compact = bounds;
        bounds = new Size(compact.Width, compact.Height * 6);
        await Layout();
        box.Text = "Archive-North";
        await Layout();
        bounds = compact;
        await Layout();
        box.Text = "match_99";
        await Layout();
        box.Text = "match_";
        await Layout();
        foreach (var branch in new[] { left.Tables, right.Tables })
        {
            branch.BringIntoView();
            await Layout();
            int count = Realized(branch);
            Check(count is > 0 and < 100 && pages.Navigation == owner && replies.Calls == calls,
                $"reappearing result uses current viewport without RPC ({count}/100)");
        }
        var original = (TreeViewItem)right.Tables.Items[0];
        original.IsSelected = true;
        await Layout();
        calls = replies.Calls;
        var target = pages.Navigation;
        box.Text = "match_99";
        await Layout();
        foreach (var branch in new[] { left.Tables, right.Tables })
        {
            branch.BringIntoView();
            await Layout();
            var hit = branch.Items.OfType<TreeViewItem>().Single(row => row.Visibility == Visibility.Visible);
            int count = Realized(branch);
            Check(hit.Tag is MetadataObject { Name: "match_99" } &&
                branch.ItemContainerGenerator.ContainerFromItem(hit) != null && count is > 0 and < 100,
                $"sparse search realizes the last match without the full page ({count}/100)");
        }
        box.Text = "match_";
        await Layout();
        Check(Realized(left.Tables) < 100 && Realized(right.Tables) < 100 && pages.Navigation == target &&
            replies.Calls == calls, "widening the search preserves virtualization and target without RPC");
        box.Clear();
        await Layout();
        Check(right.Tree.SelectedItem == original && original.IsSelected && pages.Navigation == target,
            "sparse filtering and clear preserve the exact native selection");
        Check(Realized(right.Tables) is > 0 and < 100 && Realized(left.Tables) < 100 &&
            replies.Calls == calls, "clear keeps virtualized trees without additional requests");
        Console.WriteLine($"PASS virtualized 100-row groups, ordinary {ordinary}, search {projected}, " +
            $"clear ({Realized(left.Tables)}, {Realized(right.Tables)})");

        var triggers = right.Catalog.Items.OfType<TreeViewItem>().Single(item =>
            AutomationProperties.GetAutomationId(item) == "object_tree.tree.row.group.triggers");
        triggers.BringIntoView();
        await Layout();
        // A sibling may complete while the selected table is absent from the projection.
        triggers.IsExpanded = true;
        box.Text = "match_99";
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(3));
        while (!triggers.Items.OfType<TreeViewItem>().Any(x => x.Tag is MetadataObject))
        {
            timeout.Token.ThrowIfCancellationRequested();
            await Dispatcher.Yield(DispatcherPriority.Background);
        }
        box.Clear();
        await Layout();
        Check(pages.Navigation == target && right.Tree.SelectedItem == original && original.IsSelected,
            "a sibling completing during sparse search preserves the hidden target");
        box.Text = "match_99";
        await right.View.LoadAsync(timeout.Token);
        await Layout();
        Check(Realized(right.Tables) is > 0 and < 100 && pages.Navigation == target,
            "refresh projects sparse matches without losing the command target");
        calls = replies.Calls;
        box.Clear();
        await Layout();
        Check(right.Tables.Items.Count == 100 && right.Tree.SelectedItem is TreeViewItem selected &&
            Equals(selected.Tag, original.Tag) && replies.Calls == calls, "clear restores refreshed rows and exact identity");
        var trigger = (TreeViewItem)triggers.Items[0];
        trigger.IsSelected = true;
        box.Text = "match_";
        await Layout();
        var activeLeaf = (TreeViewItem)left.Tables.Items[0];
        ((FrameworkElement)activeLeaf.Header).RaiseEvent(new MouseButtonEventArgs(
            Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left) { RoutedEvent = Mouse.PreviewMouseDownEvent });
        bool OnlyFirst() => pages.Navigation?.BrowseSessionId == "first-large" && right.Tree.SelectedItem == trigger &&
            NavigationRow.GetIsCurrent(activeLeaf) && !NavigationRow.GetIsCurrent(trigger);
        Check(OnlyFirst(), "only the active search hit owns the current marker");
        triggers.IsExpanded = false;
        triggers.IsExpanded = true;
        Check(OnlyFirst(), "collapse and re-expand must not mark the cached selection current");
        var collapse = (Button)Field("collapseAll")!;
        collapse.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        right.Catalog.IsExpanded = triggers.IsExpanded = left.Catalog.IsExpanded = left.Tables.IsExpanded = true;
        Check(OnlyFirst(), "collapse all preserves single current result");

        ((FrameworkElement)trigger.Header).RaiseEvent(new MouseButtonEventArgs(
            Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Right)
            { RoutedEvent = UIElement.PreviewMouseRightButtonDownEvent });
        var menu = trigger.ContextMenu!;
        menu.RaiseEvent(new RoutedEventArgs(ContextMenu.OpenedEvent));
        menu.Items.OfType<MenuItem>().Single(item => Equals(item.Header, shell.FindResource("object_tree.ctx_menu_view_ddl")))
            .RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
        Check(pages.Navigation?.BrowseSessionId == "second-large" && Field("selected") == right.Owner &&
            replies.Ddl?.Object is { SessionId: "second-large", Name: "match_trigger", Kind: ObjectKind.Trigger },
            "right-click on cached trigger routes View DDL to its own session");

        box.Text = "Fixture";
        offline.IsSelected = true;
        Check(left.Catalog.IsExpanded && right.Catalog.IsExpanded && collapse.Visibility == Visibility.Visible &&
            collapse.IsEnabled, "loaded matches keep collapse available on a disconnected profile");
        collapse.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        Check(!left.Catalog.IsExpanded && !right.Catalog.IsExpanded && pages.Navigation?.Target.ProfileId ==
            ((ProfileInfo)offline.Tag).Id, "collapse all affects both visible trees without selecting a session");
        box.Text = "no-such-result";
        Check(collapse.Visibility == Visibility.Collapsed, "empty projection has no branches to collapse");
        box.Text = "Fixture";
        var snapshot = list.Items.OfType<TreeViewItem>().Where(row => row != offline)
            .Select(row => (ProfileInfo)row.Tag).ToArray();
        typeof(MainWindow).GetMethod("ApplyProfileSnapshot", Instance)!.Invoke(shell, [snapshot]);
        Check(list.SelectedItem == null && pages.Navigation == null && Field("selected") == null,
            "batch removal cannot silently select a fallback profile");
        box.Clear();
        var firstProfile = (TreeViewItem)list.Items[0];
        firstProfile.IsSelected = true;
        Check(pages.Navigation?.Target.ProfileId == ((ProfileInfo)firstProfile.Tag).Id &&
            NavigationRow.GetIsCurrent(firstProfile), "explicit selection after removal restores navigation");
        Console.WriteLine("PASS cached selection, trigger DDL owner, projected collapse and profile removal");
    }

    // object_tree.tree.row.conn / object_tree.tree.row.group: the shell owns two lists.
    // Moving logical focus back to the owning profile must leave Tables current.
    private static async Task ReturnFocusToConnection(MainWindow shell, TreeView list, TreeViewItem owner)
    {
        object Field(string name) => typeof(MainWindow).GetField(name, Instance)!.GetValue(shell)!;
        object Make(Type type, params object?[] args) =>
            Activator.CreateInstance(type, Instance | BindingFlags.Public, null, args, null)!;
        var profile = (ProfileInfo)owner.Tag;
        var saved = typeof(ProfileInfo).GetProperty("Source", Instance)!.GetValue(profile);
        var session = Make(typeof(ProfileInfo).Assembly.GetType("Sqarvo.Infrastructure.Connections.ConnectionSession", true)!,
            null, saved, new ConnectResponse { ConnectionId = "fixture-connection", SessionId = "fixture" });
        var reader = Make(typeof(MetadataReader), new Host(), "fixture");
        var connection = (WorkspaceConnection)Make(typeof(WorkspaceConnection), profile, session, reader);
        var pages = (TabWorkspace)Field("pages");
        var registration = pages.RegisterBrowseSession(pages.Backend!.Value,
            new(connection.ConnectionId, connection.SessionId)) ?? throw new InvalidOperationException("browse registration");
        var active = (System.Collections.IDictionary)Field("active");
        var registrations = (System.Collections.IDictionary)Field("registrations");
        active.Add(profile.Id, connection);
        registrations.Add(connection, registration);
        await (Task)typeof(MainWindow).GetMethod("CreateBrowserAsync", Instance)!.Invoke(shell, [connection])!;
        var explorer = (ContentControl)Field("explorer");
        var size = (Size)shell.FindResource("layout_reference_window");
        explorer.Measure(size);
        explorer.Arrange(new Rect(size));
        var tree = ((DockPanel)explorer.Content).Children.OfType<TreeView>().Single();
        var main = tree.Items.OfType<TreeViewItem>().Single();
        var tables = main.Items.OfType<TreeViewItem>().Single(row =>
            AutomationProperties.GetAutomationId(row) == "object_tree.tree.row.group.tables");
        tables.IsSelected = true;
        FocusManager.SetFocusedElement(shell, tables);
        Check(FocusManager.GetFocusedElement(shell) == tables && NavigationRow.GetIsCurrent(tables) &&
            list.SelectedItem == owner && !NavigationRow.GetIsCurrent(owner), "child owns navigation under its profile");
        FocusManager.SetFocusedElement(shell, owner);
        Check(FocusManager.GetFocusedElement(shell) == owner && owner.Focusable &&
            tree.SelectedItem == tables && main.IsExpanded && NavigationRow.GetIsCurrent(tables) &&
            !NavigationRow.GetIsCurrent(owner), "return to owner without replacing child selection");
        FocusManager.SetFocusedElement(shell, null);
        active.Remove(profile.Id);
        typeof(MainWindow).GetMethod("RetireBrowser", Instance)!.Invoke(shell, [connection]);
        registrations.Remove(connection);
        Check(pages.ConfirmBrowseReleased(registration), "retire synthetic browser");
    }

    private static void Rows(DisplayService display)
    {
        var tree = new TreeView();
        FocusManager.SetIsFocusScope(tree, true);
        int presses = 0;
        tree.Resources.MergedDictionaries.Add(new ResourceDictionary
        {
            Source = new Uri("/Sqarvo;component/Browser/BrowserStyles.xaml", UriKind.Relative)
        });
        TreeViewItem Row(string name)
        {
            var header = new DockPanel { Background = Brushes.Transparent };
            header.Children.Add(new TextBlock { Text = name });
            var row = new TreeViewItem { Header = header };
            AutomationProperties.SetName(row, name);
            header.PreviewMouseDown += (_, _) => { presses++; row.IsSelected = true; };
            return row;
        }
        var parent = Row("main");
        var child = Row("Tables");
        parent.Items.Add(child);
        tree.Items.Add(parent);
        parent.IsExpanded = true;
        var size = (Size)Application.Current.FindResource("layout_reference_window");
        tree.Measure(size);
        tree.Arrange(new Rect(size));
        parent.IsSelected = true;
        var toggle = (ToggleButton)parent.Template.FindName("Expander", parent);
        Check(!toggle.Focusable && !toggle.IsTabStop &&
            AutomationProperties.GetName(toggle) == display.Text("object_tree.toggle_branch"), "arrow accessibility");
        // Use runtime control bounds only to dispatch input to the detached row.
        var header = (FrameworkElement)child.Header;
        var point = header.TranslatePoint(new Point(0, header.ActualHeight / 2), child);
        point.X /= 2;
        Press(child, point);
        Check(child.IsSelected && !parent.IsSelected && presses == 1, "leading space reaches only child header");
        var end = header.TranslatePoint(new Point(header.ActualWidth, header.ActualHeight / 2), child);
        end.X = (end.X + child.ActualWidth) / 2;
        Press(child, end);
        Check(child.IsSelected && presses == 2, "trailing space reactivates selected item once");
        FocusManager.SetFocusedElement(tree, child);
        foreach (var routed in new[] { Mouse.MouseEnterEvent, Mouse.MouseLeaveEvent })
            parent.RaiseEvent(new MouseEventArgs(Mouse.PrimaryDevice, Environment.TickCount) { RoutedEvent = routed });
        display.SetTheme(display.Preferences.Theme == "dark" ? "light" : "dark");
        Check(FocusManager.GetFocusedElement(tree) == child && tree.SelectedItem == child && parent.IsExpanded,
            "pointer events and theme switch preserve logical focus, selection and expansion");
        var arrow = toggle.TranslatePoint(new Point(toggle.ActualWidth / 2, toggle.ActualHeight / 2), parent);
        Press(parent, arrow);
        Check(presses == 2 && child.IsSelected, "arrow press bypasses header");
        toggle.SetCurrentValue(ToggleButton.IsCheckedProperty, false);
        Check(!parent.IsExpanded, "native arrow collapses parent");
    }

    private static void Press(TreeViewItem row, Point point)
    {
        UIElement? hit = null;
        VisualTreeHelper.HitTest(row,
            element => element is UIElement { IsHitTestVisible: false } ?
                HitTestFilterBehavior.ContinueSkipSelfAndChildren : HitTestFilterBehavior.Continue,
            result =>
            {
                hit = (UIElement)result.VisualHit;
                return HitTestResultBehavior.Stop;
            }, new PointHitTestParameters(point));
        if (hit == null) throw new InvalidOperationException("missing row hit");
        hit.RaiseEvent(new MouseButtonEventArgs(Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left)
            { RoutedEvent = Mouse.PreviewMouseDownEvent });
    }
}

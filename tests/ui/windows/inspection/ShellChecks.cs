using System.Reflection;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using Sqarvo.Core.Editor;
using Sqarvo.Core.Layout;
using Sqarvo.Core.Workspace;
using Sqarvo.Desktop.Browser;
using Sqarvo.Desktop.Display;
using Sqarvo.Infrastructure.Metadata;
using Sqarvo.Infrastructure.Rpc;
using Sqarvo.Services.V1;
using Sqarvo.Services.V1.Profiles;

// Exercise the real shell without Loaded, service startup, user profiles or desktop input.
internal static class ShellChecks
{
    private sealed class DetachedSource : PresentationSource
    {
        public override System.Windows.Media.Visual RootVisual { get; set; } = null!;
        public override bool IsDisposed => false;
        protected override System.Windows.Media.CompositionTarget GetCompositionTargetCore() => null!;
    }

    // Hold only the page completion posted back to the UI, after the synthetic RPC has returned.
    private sealed class HeldCompletion : SynchronizationContext
    {
        internal TaskCompletionSource<Action> Posted { get; } = new(TaskCreationOptions.RunContinuationsAsynchronously);
        public override void Post(SendOrPostCallback callback, object? state) =>
            Posted.SetResult(() => callback(state));
    }

    // shell.layout — observe saved choices, never rendered dimensions. Native pointer
    // capture and drag preview require a desktop. Supply the column change that WPF
    // normally applies just before the shell receives DragCompleted.
    private static void CheckSplitters(FrameworkElement panes, DisplayService display)
    {
        var preferences = panes.GetType().GetProperty("Preferences", BindingFlags.Instance | BindingFlags.NonPublic)!;
        PanelPreferences Saved() => (PanelPreferences)preferences.GetValue(panes)!;
        var left = (GridSplitter)panes.FindName("NavigationSplitter");
        var right = (GridSplitter)panes.FindName("InspectorSplitter");
        var initial = Saved();
        void Adjust(GridSplitter handle, Key key)
        {
            var args = new KeyEventArgs(Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, key)
                { RoutedEvent = Keyboard.PreviewKeyDownEvent };
            handle.RaiseEvent(args);
            if (!args.Handled) throw new InvalidOperationException("Splitter ignored " + key);
        }
        void Reset(GridSplitter handle)
        {
            var args = new MouseButtonEventArgs(Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left)
                { RoutedEvent = Control.MouseDoubleClickEvent };
            handle.RaiseEvent(args);
            if (!args.Handled) throw new InvalidOperationException("Splitter ignored double click");
        }
        foreach (var handle in new[] { left, right })
        {
            var label = handle == left ? "shell.layout_navigation" : "shell.layout_inspector";
            if (!handle.Focusable || !handle.IsTabStop || !handle.IsEnabled || handle.Visibility != Visibility.Visible ||
                AutomationProperties.GetName(handle) != display.Text(label))
                throw new InvalidOperationException("Inaccessible splitter " + label);
            Adjust(handle, Key.Left);
            var afterLeft = Saved();
            Adjust(handle, Key.Right);
            var afterRight = Saved();
            if (handle == left ? !(afterLeft.NavigationWidth < afterRight.NavigationWidth) :
                !(afterLeft.InspectorWidth > afterRight.InspectorWidth))
                throw new InvalidOperationException("Splitter direction " + label);
            var pane = (ColumnDefinition)panes.FindName(handle == left ? "LeftPane" : "RightPane");
            var delta = handle == left ? -handle.KeyboardIncrement : handle.KeyboardIncrement;
            var preview = new GridLength(pane.Width.Value - handle.KeyboardIncrement);
            pane.Width = preview;
            handle.RaiseEvent(new DragCompletedEventArgs(delta, 0, true));
            if (Saved() != afterRight) throw new InvalidOperationException("Cancelled drag changed preferences");
            pane.Width = preview;
            handle.RaiseEvent(new DragCompletedEventArgs(delta, 0, false));
            var dragged = Saved();
            if (handle == left ? !(dragged.NavigationWidth < afterRight.NavigationWidth) :
                !(dragged.InspectorWidth < afterRight.InspectorWidth))
                throw new InvalidOperationException("Drag did not update the selected side " + label);
        }
        var both = Saved();
        Reset(left);
        if (Saved() != (initial with { InspectorWidth = both.InspectorWidth }))
            throw new InvalidOperationException("Navigation reset affected Inspector");
        Reset(right);
        if (Saved() != initial) throw new InvalidOperationException("Inspector reset");
        Console.WriteLine("PASS splitter keys, simulated drag completion and cancellation, independent double-click resets and UIA names");
    }

    // Use production command bindings without opening a native menu or creating an HWND.
    private static void CheckChrome(Window window, DisplayService display)
    {
        var file = (MenuItem)window.FindName("FileMenu");
        var view = (MenuItem)window.FindName("ViewMenu");
        string KeyOf(MenuItem item) => new System.Windows.Automation.Peers.MenuItemAutomationPeer(item).GetAccessKey();
        Console.WriteLine($"Keyboard {KeyOf(file)} / {KeyOf(view)}");
        if (file.Parent is not Menu { IsMainMenu: true } menu || menu.Items[0] != file ||
            menu.Items[1] != view || !file.Focusable || !view.Focusable ||
            KeyOf(file) != "Alt+F" || KeyOf(view) != "Alt+V" ||
            (string)file.Header != display.Text("shell.menu.file") || (string)view.Header != display.Text("shell.menu.view"))
            throw new InvalidOperationException("Main menu order or keyboard access");
        var initial = display.Preferences.Language;
        display.SetLanguage("zh");
        if (KeyOf(file) != "Alt+F" || KeyOf(view) != "Alt+V" ||
            (string)file.Header != display.Text("shell.menu.file") || (string)view.Header != display.Text("shell.menu.view"))
            throw new InvalidOperationException("Localized menu access keys");
        display.SetLanguage(initial);
        var create = (MenuItem)file.Items[1];
        if (create.Command != Sqarvo.Desktop.Views.MainWindow.NewQuery ||
            !window.InputBindings.OfType<System.Windows.Input.KeyBinding>().Any(k => k.Command == create.Command &&
                k.Key == System.Windows.Input.Key.T && k.Modifiers == System.Windows.Input.ModifierKeys.Control))
            throw new InvalidOperationException("File and Ctrl+T must share New Query");

        var root = (FrameworkElement)window.Content;
        var size = (Size)window.FindResource("layout_reference_window");
        void Arrange(Size available)
        {
            root.Measure(available);
            root.Arrange(new Rect(available));
            root.UpdateLayout();
        }
        Arrange(size);
        var layouts = (FrameworkElement)window.FindName("LayoutButtons");
        var panes = (FrameworkElement)window.FindName("Panes");
        var navigation = (FrameworkElement)panes.FindName("Navigation");
        var inspector = (FrameworkElement)panes.FindName("Inspector");
        CheckSplitters(panes, display);
        // shell.toolbar, tabs.strip, shell.toolbar.layout — do not move actual desktop focus.
        Host.CheckInputMode(Switch("Navigation"));
        // shell.layout, shell.toolbar.layout — the panel allocation and saved choice can differ.
        ToggleButton Switch(string name) => (ToggleButton)layouts.FindName(name);
        void CheckLayout(bool focused, string? folded = null)
        {
            if (Switch("FocusMode").IsChecked != focused ||
                AutomationProperties.GetName(Switch("FocusMode")) != display.Text("shell.layout_focus"))
                throw new InvalidOperationException("Incorrect focus mode state");
            foreach (var (name, pane, label) in new[]
            {
                ("Navigation", navigation, "shell.layout_navigation"),
                ("Information", inspector, "shell.layout_inspector")
            })
            {
                var button = Switch(name);
                var splitter = (GridSplitter)panes.FindName(pane.Name + "Splitter");
                var help = display.Text(focused ? "shell.layout_exit_focus" :
                    folded == name ? "shell.layout_space" : label);
                if (splitter.Visibility != pane.Visibility || AutomationProperties.GetName(splitter) != display.Text(label) ||
                    button.IsChecked != (pane.Visibility == Visibility.Visible) ||
                    AutomationProperties.GetName(button) != display.Text(label) ||
                    !Equals(button.ToolTip, help) || AutomationProperties.GetHelpText(button) != help)
                    throw new InvalidOperationException("Layout toggle state or explanation " + name);
            }
        }
        void Toggle(string name)
        {
            var button = Switch(name);
            if (string.IsNullOrEmpty(AutomationProperties.GetName(button)) || !button.IsEnabled || !button.Focusable)
                throw new InvalidOperationException("Layout action unavailable " + name);
            button.IsChecked = !button.IsChecked;
        }
        Toggle("FocusMode");
        if (navigation.Visibility != Visibility.Collapsed || inspector.Visibility != Visibility.Collapsed)
            throw new InvalidOperationException("Enter focus mode");
        CheckLayout(true);
        display.SetLanguage("zh");
        CheckLayout(true);
        display.SetLanguage(initial);
        Toggle("FocusMode");
        CheckLayout(false);
        foreach (var name in new[] { "Navigation", "Information" })
        {
            Toggle(name);
            var pane = name == "Navigation" ? navigation : inspector;
            if (pane.Visibility != Visibility.Collapsed) throw new InvalidOperationException("Hide " + name);
            CheckLayout(false);
            Toggle(name);
            if (pane.Visibility != Visibility.Visible) throw new InvalidOperationException("Show " + name);
            CheckLayout(false);
            Toggle("FocusMode");
            CheckLayout(true);
            Toggle(name);
            if (pane.Visibility != Visibility.Visible) throw new InvalidOperationException("Leave focus via " + name);
            CheckLayout(false);
        }
        Arrange(display.MinimumWorkArea("compact"));
        CheckLayout(false, "Information");
        Toggle("Information");
        CheckLayout(false, "Navigation");
        Arrange(size);
        CheckLayout(false);
        if (navigation.Visibility != Visibility.Visible || inspector.Visibility != Visibility.Visible)
            throw new InvalidOperationException("Restore panels");
        Console.WriteLine("PASS main menu, shared query command, layout toggles, manual hide, focus exit, narrow panel priority and recovery");
    }

    public static async Task RunAsync(Window window, DisplayService display, MetadataReader reader)
    {
        const BindingFlags flags = BindingFlags.Instance | BindingFlags.NonPublic;
        var type = window.GetType();
        type.GetMethod("ShowWorkspace", flags)!.Invoke(window, null);
        var tabs = (TabControl)type.GetField("tabs", flags)!.GetValue(window)!;
        var toolbar = (ToolBar)window.FindName("Commands");
        Button Command(string id) => toolbar.Items.OfType<Button>()
            .Single(button => AutomationProperties.GetAutomationId(button) == id);
        var create = Command("shell.toolbar.new_query");
        if (Command("shell.toolbar.tables").IsEnabled || Command("shell.toolbar.views").IsEnabled)
            throw new InvalidOperationException("No target for toolbar kinds");
        void CheckEmptyInspector()
        {
            var panes = (FrameworkElement)window.FindName("Panes");
            var inspector = (ContentControl)panes.FindName("Inspector");
            if (Host.Find(inspector, "inspector.empty") is not TextBlock heading ||
                heading.Text != display.Text("inspector.title_panel") || Host.Find(inspector, "inspector.header") != null)
                throw new InvalidOperationException("No selection must leave only the Inspector heading");
        }
        CheckEmptyInspector();
        var more = (Button)type.GetField("navigationMore", flags)!.GetValue(window)!;
        if (more.ContextMenu.Items.OfType<MenuItem>().Count() != 2 ||
            more.ContextMenu.Items.OfType<MenuItem>().Any(item => string.IsNullOrEmpty(AutomationProperties.GetName(item))))
            throw new InvalidOperationException("Navigation menu");
        // Allow the initial Title binding to resolve without showing the window.
        await System.Windows.Threading.Dispatcher.Yield(System.Windows.Threading.DispatcherPriority.Loaded);
        // shell.title, shell.toolbar, shell.toolbar.tables, shell.toolbar.views, shell.toolbar.triggers
        void CheckCaptions()
        {
            if (window.Title != "Sqarvo" || window.Icon == null)
                throw new InvalidOperationException($"Native title '{window.Title}', icon present={window.Icon != null}");
            var zh = display.Language == "zh";
            if (AutomationProperties.GetName(create) != (zh ? "新建查询" : "New Query") ||
                AutomationProperties.GetName(Command("shell.toolbar.connect")) != (zh ? "连接" : "Connect"))
                throw new InvalidOperationException("Toolbar command names");
            foreach (var caption in new[] { "Tables", "Views", "Functions", "Procedures", "Triggers" })
            {
                var suffix = caption.ToLowerInvariant();
                var button = Command("shell.toolbar." + suffix);
                if (display.Text("shell.kind_" + suffix) != caption || !Equals(button.Content, caption) ||
                    AutomationProperties.GetName(button) != caption || !button.Focusable)
                    throw new InvalidOperationException("Toolbar category " + caption);
            }
        }
        CheckCaptions();
        tabs.ApplyTemplate();
        var add = (Button)tabs.Template.FindName("AddQuery", tabs);
        // shell.toolbar.target, shell.toolbar.new_query, tabs.strip.new, shell.menu.new_tab
        var file = (MenuItem)window.FindName("FileMenu");
        var newTab = file.Items.OfType<MenuItem>().Single(item => item.Command == create.Command);
        if (add.Command == null || add.Command != create.Command ||
            !window.InputBindings.OfType<KeyBinding>().Any(key => key.Key == Key.T &&
                key.Modifiers == ModifierKeys.Control && key.Command == add.Command))
            throw new InvalidOperationException("Shared new draft command");
        if (window.FindName("CommandTarget") != null)
            throw new InvalidOperationException("Unexpected global target row");
        // status_bar.row2 remains separate from shell.toolbar.target on the active page.
        var statusBar = ((DockPanel)window.Content).Children.OfType<StatusBar>().Single();
        // status_bar.row2.sql, status_bar.row2.last_refresh — synthetic slot values only.
        var sql = (TextBlock)window.FindName("SqlSummary");
        var lastRefresh = (TextBlock)window.FindName("LastRefresh");
        void CheckStatus(string summary = "", string time = "")
        {
            if (statusBar.Visibility != Visibility.Visible || statusBar.Items.Count != 2 ||
                AutomationProperties.GetAutomationId(statusBar) != "shell.status" ||
                AutomationProperties.GetName(statusBar) != display.Text("shell.layout_status"))
                throw new InvalidOperationException("Status row lost its identity");
            foreach (var (slot, expected) in new[] { (sql, summary), (lastRefresh, time) })
            {
                var item = statusBar.Items.OfType<StatusBarItem>().Single(i => i.Content == slot);
                if (slot.Text != expected || item.Visibility != (expected.Length == 0 ? Visibility.Collapsed : Visibility.Visible))
                    throw new InvalidOperationException("Unexpected status slot " + slot.Name);
            }
        }
        statusBar.Measure((Size)window.FindResource("layout_reference_window"));
        CheckStatus();
        sql.SetCurrentValue(TextBlock.TextProperty, "SELECT 1");
        CheckStatus("SELECT 1");
        lastRefresh.SetCurrentValue(TextBlock.TextProperty, "12:34");
        CheckStatus("SELECT 1", "12:34");
        sql.SetCurrentValue(TextBlock.TextProperty, "");
        CheckStatus("", "12:34");
        lastRefresh.SetCurrentValue(TextBlock.TextProperty, "");
        CheckStatus();
        var pages = (TabWorkspace)type.GetField("pages", flags)!.GetValue(window)!;
        var request = type.GetMethod("RequestDraft", flags)!;
        Task Category(MetadataKind kind, Func<string, bool> confirm) =>
            (Task)type.GetMethod("RequestCategoryAsync", flags)!.Invoke(window, [kind, confirm])!;
        // Only inspect the active page. Neither a hidden Objects page nor a tooltip is a visible reminder.
        TextBlock LocalHint()
        {
            var content = (FrameworkElement)tabs.Items.OfType<TabItem>().Single(tab => tab.Tag == pages.Active).Content;
            if (content is TextBlock empty) return empty;
            if (pages.Active == pages.Objects) return (TextBlock)content.FindName("TargetHint");
            static System.Collections.Generic.IEnumerable<TextBlock> Labels(Panel parent) =>
                parent.Children.OfType<TextBlock>().Concat(parent.Children.OfType<Panel>().SelectMany(Labels));
            return Labels((Panel)content)
                .Single(label => AutomationProperties.GetAutomationId(label) == "shell.toolbar.target");
        }
        // shell.toolbar.target: keep the real context, labels and identity checks. A detached
        // WPF tree cannot supply visibility, so vary only the disclosure inputs at the policy boundary.
        bool NeedsConfirmation(Func<TextBlock, (bool Visible, bool Complete)> read)
        {
            var captured = type.GetMethod("CaptureToolbarTargets", flags)!.Invoke(window, null);
            var copy = type.GetMethod("TargetDescription", flags)!.Invoke(window, [captured]);
            return (bool)type.GetMethod("NeedsConfirmation", flags)!.Invoke(window, [captured, copy, read])!;
        }
        void CheckDisclosure(params TextBlock[] required)
        {
            if (NeedsConfirmation(_ => (true, true)))
                throw new InvalidOperationException("Fully disclosed target prompted");
            foreach (var label in required)
            {
                if (!NeedsConfirmation(item => (item != label, true)) ||
                    !NeedsConfirmation(item => (true, item != label)))
                    throw new InvalidOperationException("Missing hidden or truncated guard for " + label.Text);
            }
        }
        void CheckHint(bool visible, params string[] parts)
        {
            CheckStatus();
            var hint = LocalHint();
            if (statusBar.Items.OfType<StatusBarItem>()
                .Any(item => item.Content is TextBlock text && AutomationProperties.GetAutomationId(text) == "shell.toolbar.target"))
                throw new InvalidOperationException("Page target displaced the workspace status bar");
            var path = tabs.SelectedIndex == 0 &&
                ((FrameworkElement)((TabItem)tabs.SelectedItem).Content).FindName("Scope") is TextBlock scope
                ? scope.Text : "";
            if (AutomationProperties.GetAutomationId(hint) != "shell.toolbar.target" ||
                visible != (hint.Visibility == Visibility.Visible && hint.Text.Length != 0) ||
                !visible && (hint.Text.Length != 0 || Help(hint).Length != 0) ||
                visible && (parts.Any(part => !(path + " " + hint.Text).Contains(part)) ||
                AutomationProperties.GetName(hint).Length == 0 || Help(hint, parts).Length == 0))
                throw new InvalidOperationException($"Target reminder: expected visible={visible}, {string.Join(", ", parts)}");
        }
        static string Help(FrameworkElement element, params string[] parts)
        {
            var help = AutomationProperties.GetHelpText(element);
            if (!Equals(element.ToolTip, help) || parts.Any(part => !help.Contains(part)))
                throw new InvalidOperationException($"Incomplete command target: {AutomationProperties.GetAutomationId(element)}");
            return help;
        }
        string QueryHelp(params string[] parts)
        {
            var help = Help(create, parts);
            if (!help.Contains(display.Text("shell.tooltip_new_query")) ||
                Help(add, parts) != help || Help(newTab, parts) != help)
                throw new InvalidOperationException("Query commands disagree");
            return help;
        }
        CheckHint(true, display.Text("shell.target_unbound"));
        QueryHelp(display.Text("shell.target_unbound"));
        await Category(MetadataKind.View, _ => throw new InvalidOperationException("Disabled category prompted"));
        request.Invoke(window, [(Func<string, bool>)(text => text.Contains(display.Text("shell.target_unbound")))]);
        var draft = (TabItem)tabs.SelectedItem;
        CheckHint(true, display.Text("shell.target_unbound"));
        var drafts = (System.Collections.IDictionary)type.GetField("drafts", flags)!.GetValue(window)!;
        var entry = drafts[draft.Tag]!;
        var editor = (ISqlEditor)entry.GetType().GetProperty("Buffer", flags)!.GetValue(entry)!;
        await editor.PasteAsync("select 1");
        editor.Select(0, 6);
        var selection = editor.Position;
        // tabs.strip.tab.query — header feedback must leave capture and the draft to WPF.
        // Materialize the TabControl first, so its ItemContainerStyle is applied to the draft.
        tabs.ApplyTemplate();
        tabs.Measure((Size)window.FindResource("layout_reference_window"));
        tabs.Arrange(new Rect(tabs.DesiredSize));
        tabs.UpdateLayout();
        Host.CheckInputMode(create);
        Host.CheckInputMode(draft);
        var header = (FrameworkElement)draft.Header;
        MouseButtonEventArgs LeftButton(RoutedEvent action) =>
            new(Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left) { RoutedEvent = action };
        var press = type.GetField("pressedTabFace", flags)!;
        void CheckCancellation(string reason, Action<FrameworkElement> cancel)
        {
            header.RaiseEvent(LeftButton(Mouse.MouseDownEvent));
            if (press.GetValue(window) is not FrameworkElement face)
                throw new InvalidOperationException("Missing tab press before " + reason);
            cancel(face);
            if (press.GetValue(window) != null || draft.IsMouseCaptureWithin || !draft.IsSelected ||
                tabs.Items.Count != 2 || !editor.IsCurrent(selection) ||
                string.IsNullOrEmpty(AutomationProperties.GetItemStatus(draft)))
                throw new InvalidOperationException("Tab gesture or draft did not recover after " + reason);
        }
        CheckCancellation("Escape", _ => window.RaiseEvent(new KeyEventArgs(
            Keyboard.PrimaryDevice, new DetachedSource(), Environment.TickCount, Key.Escape)
            { RoutedEvent = Keyboard.PreviewKeyDownEvent }));
        CheckCancellation("disable", _ =>
        {
            draft.IsEnabled = false;
            draft.ClearValue(UIElement.IsEnabledProperty);
        });
        CheckCancellation("unload", face => face.RaiseEvent(new RoutedEventArgs(FrameworkElement.UnloadedEvent)));
        CheckCancellation("release", _ => header.RaiseEvent(LeftButton(Mouse.PreviewMouseUpEvent)));
        CheckCancellation("lost capture", _ => header.RaiseEvent(new MouseEventArgs(Mouse.PrimaryDevice,
            Environment.TickCount) { RoutedEvent = Mouse.LostMouseCaptureEvent }));
        CheckCancellation("leave", face => face.RaiseEvent(new MouseEventArgs(Mouse.PrimaryDevice,
            Environment.TickCount) { RoutedEvent = Mouse.MouseLeaveEvent }));
        Console.WriteLine("PASS tab press recovery, selection and dirty draft after six cancellation paths");
        display.SetTheme("light");
        display.SetLanguage("zh");
        CheckCaptions();
        CheckStatus();
        if (tabs.Items.Count != 2 || tabs.SelectedIndex != 1 ||
            AutomationProperties.GetName((TabItem)tabs.Items[1]) != "查询 1")
            throw new InvalidOperationException("Localized independent draft");
        if (!editor.IsCurrent(selection) || string.IsNullOrEmpty(AutomationProperties.GetItemStatus(draft)))
            throw new InvalidOperationException("Theme change lost draft state");
        var list = (ContextMenu)type.GetMethod("BuildTabList", flags)!.Invoke(window, null)!;
        ((MenuItem)list.Items[0]).RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        CheckStatus();
        if (tabs.SelectedIndex != 0 || tabs.Items.Count != 2 ||
            tabs.SelectedItem is not TabItem { Header: Viewbox } pinned ||
            AutomationProperties.GetName(pinned) != "Objects" || AutomationProperties.GetAutomationId(pinned) != "objects.page")
            throw new InvalidOperationException("Return to fixed Objects tab");
        ((MenuItem)list.Items[1]).RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        display.SetTheme("dark");
        if (tabs.SelectedItem != draft || !editor.Undo() || editor.Capture().Raw.Length != 0 ||
            !string.IsNullOrEmpty(AutomationProperties.GetItemStatus(draft)))
            throw new InvalidOperationException("Draft undo after returning to the tab");
        tabs.SelectedItem = tabs.Items[0];
        display.SetLanguage("en");
        CheckCaptions();
        CheckStatus();
        Console.WriteLine("PASS shell toolbar, navigation menu, status bar, pinned Objects, tab list, selection and undo across language and theme");

        // No client, store or database. The reader only has Host's in-memory RPC replies.
        object Make(Type t, params object?[] args) => Activator.CreateInstance(t,
            flags | BindingFlags.Public, null, args, null)!;
        Type ConnectionType(string name) => typeof(ProfileInfo).Assembly.GetType(
            "Sqarvo.Infrastructure.Connections." + name, true)!;
        WorkspaceConnection Synthetic(string alias, string id, string driver = "sqlite",
            string database = "", MetadataReader? metadata = null)
        {
            var saved = Make(ConnectionType("SavedConnection"), new ConnectionProfile
            {
                ProfileId = Guid.NewGuid().ToString(), Revision = 1, DisplayName = alias,
                FilePath = driver == "sqlite" ? id + ".sqlite" : "",
                Params = new ConnectionParams { DriverId = driver, Database = database,
                    Host = driver == "sqlite" ? id + ".sqlite" : "fixture.invalid" }
            });
            var info = (ProfileInfo)Make(typeof(ProfileInfo), saved);
            type.GetMethod("AddProfile", flags)!.Invoke(window, [info]);
            return Session(info, id, metadata);
        }
        WorkspaceConnection Session(ProfileInfo info, string id, MetadataReader? metadata = null)
        {
            var saved = typeof(ProfileInfo).GetProperty("Source", flags)!.GetValue(info);
            var session = Make(ConnectionType("ConnectionSession"), null, saved,
                new ConnectResponse { ConnectionId = id + "-connection", SessionId = id });
            return (WorkspaceConnection)Make(typeof(WorkspaceConnection), info, session, metadata ?? reader);
        }
        var connection = Synthetic("Navigation A", "fixture");
        var profile = connection.Profile;
        var active = (System.Collections.IDictionary)type.GetField("active", flags)!.GetValue(window)!;
        var registrations = (System.Collections.IDictionary)type.GetField("registrations", flags)!.GetValue(window)!;
        async Task Browse(WorkspaceConnection session)
        {
            var registration = pages.RegisterBrowseSession(pages.Backend!.Value,
                new(session.ConnectionId, session.SessionId)) ?? throw new InvalidOperationException("Browse registration");
            registrations.Add(session, registration);
            active.Add(session.Profile.Id, session);
            type.GetMethod("SetOnline", flags)!.Invoke(window, [session.Profile.Id, true]);
            await (Task)type.GetMethod("CreateBrowserAsync", flags)!.Invoke(window, [session])!;
        }
        void Retire(WorkspaceConnection session)
        {
            active.Remove(session.Profile.Id);
            type.GetMethod("SetOnline", flags)!.Invoke(window, [session.Profile.Id, false]);
            type.GetMethod("RetireBrowser", flags)!.Invoke(window, [session]);
            var registration = pages.FindBrowseSession(pages.Backend!.Value, session.SessionId)!;
            registrations.Remove(session);
            if (!pages.ConfirmBrowseReleased(registration))
                throw new InvalidOperationException("Synthetic browse session was not released");
        }
        await Browse(connection);
        CheckHint(true, profile.Name, display.Text("shell.target_connection_only"));
        QueryHelp(profile.Name, display.Text("shell.target_connection_only"));
        if (!Equals(Command("shell.toolbar.connect").ToolTip, display.Text("shell.tooltip_connect")))
            throw new InvalidOperationException("Connection dialog cannot inherit a query target");
        var navigation = (ContentControl)type.GetField("explorer", flags)!.GetValue(window)!;
        var size = (Size)window.FindResource("layout_reference_window");
        TreeView NavigationTree()
        {
            navigation.Measure(size);
            navigation.Arrange(new Rect(size));
            return ((DockPanel)navigation.Content).Children.OfType<TreeView>().Single();
        }
        var tree = NavigationTree();
        var catalog = tree.Items.OfType<TreeViewItem>().Single();
        // object_tree.tree and shell.toolbar use the same fixed category names in both languages.
        void CheckGroups()
        {
            foreach (var kind in new[] { "tables", "views", "triggers" })
            {
                var group = catalog.Items.OfType<TreeViewItem>().Single(item =>
                    AutomationProperties.GetAutomationId(item) == "object_tree.tree.row.group." + kind);
                if (AutomationProperties.GetName(group) != AutomationProperties.GetName(Command("shell.toolbar." + kind)))
                    throw new InvalidOperationException("Tree and toolbar disagree on " + kind);
            }
        }
        CheckGroups();
        var tables = catalog.Items.OfType<TreeViewItem>().First();
        tables.IsSelected = true;
        if (tree.SelectedItem != tables) throw new InvalidOperationException("Select Tables");
        CheckHint(false);
        QueryHelp(profile.Name, "main");
        Help(Command("shell.toolbar.views"), profile.Name, "main");
        var panel = (FrameworkElement)((TabItem)tabs.Items[0]).Content;
        // objects_page.toolbar.refresh uses the same local keyboard and pointer handling.
        Host.CheckInputMode((Button)panel.FindName("Refresh"));
        var filter = (TextBox)panel.FindName("Filter");
        var grid = (DataGrid)panel.FindName("Rows");
        filter.Text = "t_f";
        grid.SelectedIndex = 0;
        var initialTier = display.Preferences.Tier;
        foreach (var tier in new[] { "compact", "comfortable", "large", initialTier })
        {
            if (!display.TrySetTier(tier))
            {
                Console.WriteLine($"BLOCKED {tier} due to available work area");
                continue;
            }
            CheckHint(false);
            if (filter.Text != "t_f" || grid.SelectedItem?.ToString()?.Contains("t_first") != true ||
                tree.SelectedItem != tables)
                throw new InvalidOperationException("Lost filtered selection across density change");
        }
        filter.Clear();
        Console.WriteLine("PASS filtered Objects and same-target selection across available densities");
        if (pages.CaptureTarget().Target?.Database != null)
            throw new InvalidOperationException("Presentation changed query binding");
        if (!Command("shell.toolbar.views").IsEnabled || Command("shell.toolbar.functions").IsEnabled)
            throw new InvalidOperationException("SQLite category capabilities");
        Command("shell.toolbar.views").RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        var rows = (DataGrid)((FrameworkElement)((TabItem)tabs.Items[0]).Content).FindName("Rows");
        for (int n = 0; n < 100 && rows.Items.Count == 0; n++) await Task.Delay(10);
        if (!tables.IsSelected || rows.Items.Count != 1 || !rows.Items[0].ToString()!.Contains("v_first"))
            throw new InvalidOperationException("Toolbar category did not preserve navigation");
        // The native panel decides where categories fit. Only test the exposed command state.
        void ConstrainToolbar(double width)
        {
            toolbar.MaxWidth = width;
            toolbar.Measure(size);
            toolbar.Arrange(new Rect(toolbar.DesiredSize));
            toolbar.UpdateLayout();
        }
        async Task CheckOverflow(Button activeCategory)
        {
            ConstrainToolbar(Command("shell.toolbar.connect").DesiredSize.Width + create.DesiredSize.Width);
            await System.Windows.Threading.Dispatcher.Yield(System.Windows.Threading.DispatcherPriority.ApplicationIdle);
            var toggle = (ToggleButton)toolbar.Template.FindName("MoreCategories", toolbar);
            if (ToolBar.GetIsOverflowItem(create) || ToolBar.GetIsOverflowItem(Command("shell.toolbar.connect")) ||
                ToolBar.GetIsOverflowItem(toolbar.Items.OfType<Separator>().Single()))
                throw new InvalidOperationException("Primary toolbar group entered category overflow");
            if (toggle.Visibility != Visibility.Visible ||
                !ToolBar.GetIsOverflowItem(activeCategory) ||
                AutomationProperties.GetItemStatus(toggle) != AutomationProperties.GetName(activeCategory))
                throw new InvalidOperationException("Missing active overflow category");
            ConstrainToolbar(double.PositiveInfinity);
            await System.Windows.Threading.Dispatcher.Yield(System.Windows.Threading.DispatcherPriority.ApplicationIdle);
            if (ToolBar.GetIsOverflowItem(activeCategory) || !string.IsNullOrEmpty(AutomationProperties.GetItemStatus(toggle)))
                throw new InvalidOperationException("Stale overflow category");
        }
        await CheckOverflow(Command("shell.toolbar.views"));
        await Category(MetadataKind.Trigger, _ => throw new InvalidOperationException("Unexpected scope change"));
        await CheckOverflow(Command("shell.toolbar.triggers"));
        await Category(MetadataKind.View, _ => throw new InvalidOperationException("Unexpected scope change"));
        if (!tables.IsSelected || rows.Items.Count != 1 || !rows.Items[0].ToString()!.Contains("v_first"))
            throw new InvalidOperationException("Returning from Triggers lost Views or navigation");
        Console.WriteLine("PASS native toolbar overflow and active category recovery for Views and Triggers");
        ((Button)type.GetField("collapseAll", flags)!.GetValue(window)!).RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        if (catalog.IsExpanded || !tables.IsSelected) throw new InvalidOperationException("Collapse navigation");
        CheckHint(false);
        // object_tree.search.box, object_tree.search.status, objects_page.filter
        var sidebar = (ContentControl)((FrameworkElement)window.FindName("Panes")).FindName("Navigation");
        var search = (TextBox)Host.Find(sidebar, "object_tree.search.box")!;
        var status = (TextBlock)Host.Find(sidebar, "object_tree.search.status")!;
        if (Host.Find(navigation, "object_tree.search.box") != null)
            throw new InvalidOperationException("Browser duplicated the workspace search");
        filter.Text = "v_f";
        search.Text = "no-match";
        display.SetLanguage("zh");
        CheckGroups();
        if (status.Text != display.Text("object_tree.search_local_empty") || filter.Text != "v_f" ||
            Host.Find(sidebar, "object_tree.search.box") != search || !tables.IsSelected)
            throw new InvalidOperationException("Local search changed Objects, selection or search ownership");
        CheckHint(false);
        QueryHelp(profile.Name, "main");
        display.SetLanguage("en");
        search.Clear();
        filter.Clear();
        if (catalog.IsExpanded || tree != NavigationTree() || !tables.IsSelected || status.Visibility != Visibility.Collapsed)
            throw new InvalidOperationException("Clearing search lost the collapsed tree or selection");
        catalog.IsExpanded = tables.IsExpanded = true;
        for (int n = 0; n < 100 && !tables.Items.OfType<TreeViewItem>().Any(i => i.Tag is MetadataObject); n++)
            await Task.Delay(10);
        NavigationTree();
        var first = tables.Items.OfType<TreeViewItem>().Single(i => i.Tag is MetadataObject { Name: "t_first" });
        first.IsSelected = true;
        if (tree.SelectedItem != first) throw new InvalidOperationException("Select t_first");
        CheckHint(false);
        QueryHelp(profile.Name, "main");
        tabs.SelectedItem = draft;
        CheckHint(true, profile.Name);
        tabs.SelectedIndex = 0;
        ((MenuItem)more.ContextMenu.Items[0]).RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        if (tree.SelectedItem != null || rows.Items.Count != 1 || tabs.SelectedIndex != 0)
            throw new InvalidOperationException("Clear selection changed Objects");
        CheckHint(false);
        var bound = Synthetic("Draft B", "second");
        var model = (WorkspaceTab)draft.Tag;
        void Bind(WorkspaceTab page, WorkspaceConnection session)
        {
            var target = new ConnectionTarget(session.Profile.Id, session.Profile.Revision, session.Profile.Fields.Driver);
            if (pages.Bind(page, target) != CommandStatus.Allowed ||
                !pages.Connected(page.Lease!, new(session.ConnectionId, session.SessionId), target))
                throw new InvalidOperationException("Synthetic binding");
            var owner = drafts[page]!;
            owner.GetType().GetField("Session", flags)!.SetValue(owner, session);
        }
        Bind(model, bound);
        type.GetMethod("Activate", flags)!.Invoke(window, [connection]);
        tabs.SelectedItem = draft;
        void CheckTarget(ProfileInfo expected, bool visible)
        {
            if (pages.CaptureTarget().Target?.ProfileId != expected.Id)
                throw new InvalidOperationException("Toolbar target differs from new query target");
            CheckHint(visible, expected.Name);
            QueryHelp(expected.Name, "main");
        }
        CheckTarget(profile, true);
        ((MenuItem)more.ContextMenu.Items[0]).RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        CheckTarget(bound.Profile, false);
        catalog.IsExpanded = true;
        tables.IsSelected = true;
        tabs.SelectedItem = draft;
        CheckTarget(profile, true);
        Console.WriteLine("PASS toolbar follows navigation A, bound draft B after clear and A after reselection");
        void Refresh() => type.GetMethod("UpdateToolbar", flags)!.Invoke(window, null);
        object BrowserPart(WorkspaceConnection owner, string part)
        {
            var hosts = (System.Collections.IDictionary)type.GetField("browsers", flags)!.GetValue(window)!;
            var host = hosts[owner]!;
            return host.GetType().GetProperty(part, flags)!.GetValue(host)!;
        }
        bool Allowed()
        {
            var snapshot = type.GetMethod("CaptureToolbarTargets", flags)!.Invoke(window, null);
            return (bool)type.GetMethod("CheckTarget", flags)!.Invoke(window, [snapshot, (Func<string, bool>)(_ => true)])!;
        }
        void CheckBlocked(string source, string label)
        {
            CheckHint(true, "Target unavailable", label);
            QueryHelp("Target unavailable", label);
            var enabled = Command("shell.toolbar.tables").IsEnabled;
            var allowed = Allowed();
            if (enabled || allowed)
                throw new InvalidOperationException($"{source}: Tables enabled={enabled}, CheckTarget={allowed}");
            RejectDraft();
            if (!LocalHint().Text.StartsWith("Target unavailable", StringComparison.Ordinal))
                throw new InvalidOperationException(source + ": lost rejection reason");
        }
        void RejectDraft()
        {
            int count = pages.Pages.Count;
            type.GetMethod("AddDraft", flags)!.Invoke(window, null);
            if (pages.Pages.Count != count || tabs.Items.Count != count)
                throw new InvalidOperationException("Invalid selection fell back to draft");
        }
        var original = pages.Navigation!;
        pages.Navigation = original with { BrowseSessionId = "different-session" };
        Refresh();
        CheckHint(true, "Target unavailable");
        RejectDraft();
        pages.Navigation = original with { Target = original.Target with { Revision = 2 } };
        Refresh();
        CheckHint(true, "Target unavailable");
        RejectDraft();
        pages.Navigation = original with { BrowseSessionId = null };
        Refresh();
        CheckHint(true, "Target unavailable", profile.Name);
        QueryHelp("Target unavailable", profile.Name);
        RejectDraft();
        Retire(connection);
        CheckHint(true, "Target unavailable");
        RejectDraft();
        Console.WriteLine("PASS same scope, connection only, unbound, stale revision and lost navigation without fallback");
        Console.WriteLine("PASS shell SQLite categories, tree selection, collapse and clear without losing Objects");

        var twin = Synthetic(bound.Profile.Name, "fixture");
        await Browse(twin);
        NavigationTree().Items.OfType<TreeViewItem>().Single().IsSelected = true;
        CheckHint(false);
        tabs.SelectedItem = draft;
        CheckHint(true, twin.Profile.Name, twin.Profile.Id, "main");
        QueryHelp(twin.Profile.Id, "main");
        var binding = (TextBlock)entry.GetType().GetProperty("Status", flags)!.GetValue(entry)!;
        if (!binding.Text.Contains(bound.Profile.Id) || binding.Text.Contains(twin.Profile.Id))
            throw new InvalidOperationException("Active binding lost its identity alongside a duplicate name");
        bool distinguished = false;
        request.Invoke(window, [(Func<string, bool>)(prompt =>
        {
            distinguished = prompt.Contains(twin.Profile.Id) && prompt.Contains(bound.Profile.Id);
            return false;
        })]);
        if (!distinguished || pages.Active != model)
            throw new InvalidOperationException("Same-name draft and query targets must be distinguishable");
        Retire(twin);

        // object_tree, objects_page.scope, inspector.header, inspector.empty, shell.toolbar.target.
        var sqliteRpc = new Host { EmptyTemp = true, TableComment = "Local fixture comment" };
        var sqlite = Synthetic("SQLite selection", "fixture", metadata:
            (MetadataReader)Make(typeof(MetadataReader), sqliteRpc, "fixture"));
        await Browse(sqlite);
        var sqliteTree = NavigationTree();
        var sqlitePanel = (FrameworkElement)((TabItem)tabs.Items[0]).Content;
        var sqliteInspector = (FrameworkElement)BrowserPart(sqlite, "Inspector");
        var sqliteRows = (DataGrid)sqlitePanel.FindName("Rows");
        var main = sqliteTree.Items.OfType<TreeViewItem>().Single(i => i.Tag is MetadataObject { Name: "main" });
        var temp = sqliteTree.Items.OfType<TreeViewItem>().Single(i => i.Tag is MetadataObject { Name: "temp" });
        void CheckScope(TreeViewItem node, string database, string? identity)
        {
            string? Header(string part) => Host.Find(sqliteInspector, "inspector.header." + part) is { } line
                ? AutomationProperties.GetName(line) : null;
            var path = ((TextBlock)sqlitePanel.FindName("Scope")).Text;
            if (sqliteTree.SelectedItem != node || !path.StartsWith(database + " ") ||
                pages.CaptureTarget().Target is not { Database: null } binding || binding.ProfileId != sqlite.Profile.Id)
                throw new InvalidOperationException($"SQLite selection, path or profile binding: {database} / {path}");
            if (QueryHelp(sqlite.Profile.Name, "main").Contains("temp"))
                throw new InvalidOperationException("New query borrowed SQLite temp");
            Help(Command("shell.toolbar.tables"), sqlite.Profile.Name, database);
            if (database == "temp")
            {
                CheckHint(true, "temp", "main");
                if (LocalHint().Text != display.Text("shell.target_new_query_uses").Replace("{database}", "main"))
                    throw new InvalidOperationException("SQLite reminder repeated the profile or lost the actual target");
            }
            else CheckHint(false);
            if (Header("name") != identity || (identity == null ? Host.Find(sqliteInspector, "inspector.header") != null :
                Header("connection") != sqlite.Profile.Name ||
                Header("type") != display.Text(identity == "t_first" ? "object_tree.kind_table" : "object_tree.kind_catalog")))
                throw new InvalidOperationException($"SQLite Inspector: {identity ?? "empty"} / actual {Header("name") ?? "empty"}");
            if (database == "temp" && (sqliteRows.Items.Count != 0 ||
                ((ListBox)sqliteInspector.FindName("Rows")).Items.Count != 0 ||
                ((ContentControl)sqliteInspector.FindName("Definition")).Content != null))
                throw new InvalidOperationException("Stale main rows, fields or DDL in temp");
        }
        void CheckCount(int? expected)
        {
            var overview = (Expander)sqliteInspector.FindName("CatalogOverview");
            if (expected == null && overview.Visibility == Visibility.Collapsed) return;
            var fact = (overview.Content as Grid)?.Children.OfType<TextBox>().SingleOrDefault(box =>
                AutomationProperties.GetLabeledBy(box) is TextBlock label && label.Text == display.Text("inspector.label_tables_count"));
            if (expected == null || overview.Visibility != Visibility.Visible ||
                fact?.Text != display.Text("inspector.value_count").Replace("{n}", expected.ToString()))
                throw new InvalidOperationException($"SQLite catalog table count: expected {expected}, got {fact?.Text}");
        }
        main.IsExpanded = true;
        var mainTables = main.Items.OfType<TreeViewItem>().First();
        mainTables.IsExpanded = true;
        for (int n = 0; n < 100 && !mainTables.Items.OfType<TreeViewItem>().Any(i => i.Tag is MetadataObject); n++)
            await Task.Delay(10);
        var firstTable = mainTables.Items.OfType<TreeViewItem>().Single(i => i.Tag is MetadataObject { Name: "t_first" });
        firstTable.IsSelected = true;
        CheckScope(firstTable, "main", "t_first");
        var sqliteSession = sqliteInspector.GetType().GetField("session", flags)!.GetValue(sqliteInspector)!;
        await (Task)sqliteSession.GetType().GetMethod("SetVisibleAsync", flags)!.Invoke(sqliteSession, [true])!;
        var basic = (Expander)sqliteInspector.FindName("Basic");
        if (basic.Visibility != Visibility.Visible || basic.Content is not Grid facts ||
            !facts.Children.OfType<TextBox>().Any(box => box.Text == sqliteRpc.TableComment &&
                AutomationProperties.GetLabeledBy(box) is TextBlock label && label.Text == display.Text("inspector.fact_comment")))
            throw new InvalidOperationException("Current object comment not available in Inspector");
        sqliteRpc.TableComment = "   ";
        var sqliteView = (BrowserView)BrowserPart(sqlite, "View");
        await sqliteView.LoadAsync(default);
        if (basic.Visibility != Visibility.Collapsed)
            throw new InvalidOperationException("Blank comment retained after reloading the same object");
        sqliteRpc.TableComment = "Updated fixture";
        await sqliteView.LoadAsync(default);
        if (basic.Content is not Grid refreshedFacts || !refreshedFacts.Children.OfType<TextBox>().Any(t => t.Text == sqliteRpc.TableComment))
            throw new InvalidOperationException("Inspector did not follow the current object metadata");
        firstTable = mainTables.Items.OfType<TreeViewItem>().Single(i => i.Tag is MetadataObject { Name: "t_first" });
        temp.IsExpanded = true;
        CheckScope(firstTable, "main", "t_first");
        temp.IsSelected = true;
        CheckScope(temp, "temp", "temp");
        if (basic.Visibility != Visibility.Collapsed)
            throw new InvalidOperationException("Previous object comment leaked into catalog");
        Console.WriteLine("PASS loaded table comment limited to the selected object");
        string? sqlitePrompt = null;
        int originalCount = pages.Pages.Count;
        request.Invoke(window, [(Func<string, bool>)(text => { sqlitePrompt = text; return false; })]);
        if (sqlitePrompt == null || !sqlitePrompt.Contains(sqlite.Profile.Name) || !sqlitePrompt.Contains("main") ||
            !sqlitePrompt.Contains("temp") || originalCount != pages.Pages.Count)
            throw new InvalidOperationException("Cancelling a detached SQLite target must leave the workspace intact");
        CheckCount(null); // No expanded temp group yet. Do not borrow the main count.
        var emptyTables = temp.Items.OfType<TreeViewItem>().First();
        emptyTables.IsExpanded = true;
        for (int n = 0; n < 100 && ((Expander)sqliteInspector.FindName("CatalogOverview")).Visibility != Visibility.Visible; n++)
            await Task.Delay(10);
        CheckScope(temp, "temp", "temp");
        CheckCount(0);
        emptyTables.IsSelected = true;
        CheckScope(emptyTables, "temp", null);
        main.IsSelected = true;
        CheckScope(main, "main", "main");
        CheckCount(1);
        temp.IsSelected = true;
        var sqliteFilter = (TextBox)sqlitePanel.FindName("Filter");
        sqliteFilter.Text = "absent";
        sqliteFilter.Clear();
        CheckScope(temp, "temp", "temp");
        CheckCount(0);
        tabs.SelectedItem = draft;
        tabs.SelectedItem = tabs.Items[0];
        CheckScope(temp, "temp", "temp");
        CheckCount(0);
        sqliteRpc.Materialized = true;
        var viewsGroup = main.Items.OfType<TreeViewItem>().Skip(1).First();
        viewsGroup.IsExpanded = true;
        for (int n = 0; n < 100 && !viewsGroup.Items.OfType<TreeViewItem>().Any(i => i.Tag is MetadataObject); n++)
            await Task.Delay(10);
        var materialized = viewsGroup.Items.OfType<TreeViewItem>().Single(
            i => i.Tag is MetadataObject { Kind: MetadataKind.MaterializedView });
        materialized.IsSelected = true;
        await (Task)sqliteSession.GetType().GetMethod("SetVisibleAsync", flags)!.Invoke(sqliteSession, [true])!;
        if (basic.Visibility != Visibility.Visible) throw new InvalidOperationException("Missing materialized view comment");
        sqliteRpc.TableComment = "";
        await sqliteView.LoadAsync(default);
        if (basic.Visibility != Visibility.Collapsed || sqliteTree.SelectedItem is not TreeViewItem
            { Tag: MetadataObject { Kind: MetadataKind.MaterializedView } })
            throw new InvalidOperationException("Stale comment after materialized view refresh");
        Console.WriteLine("PASS materialized view comment follows the Views group refresh");
        Retire(sqlite);
        CheckEmptyInspector();
        Console.WriteLine("PASS SQLite t_first -> temp -> empty Tables -> main -> temp, expand, filter and independent query scope");

        // inspector.pane_switch.ddl, inspector.object.info.children.view_ddl and shell.toolbar.target.
        static Grpc.Core.RpcException LostSession() => new(
            new Grpc.Core.Status(Grpc.Core.StatusCode.NotFound, "fixture"),
            new Grpc.Core.Metadata { { "sqarvo-error-code", "session.not_found" } });
        foreach (var source in new[] { "Objects", "GetColumns", "GetDdl", "Independent DDL" })
        {
            var rpc = new Host();
            var metadata = (MetadataReader)Make(typeof(MetadataReader), rpc, "fixture");
            var owner = Synthetic(source, "fixture", metadata: metadata);
            await Browse(owner);
            NavigationTree().Items.OfType<TreeViewItem>().Single().IsSelected = true;
            var view = (BrowserView)BrowserPart(owner, "View");
            if (!Allowed() || !Command("shell.toolbar.tables").IsEnabled)
                throw new InvalidOperationException("Retired session poisoned a new connection");
            var item = new MetadataObject("fixture", "main", "", "t_first", MetadataKind.Table);
            var inspector = BrowserPart(owner, "Inspector");
            var session = inspector.GetType().GetField("session", flags)!.GetValue(inspector)!;
            Task Inspect(string operation, params object[] args) =>
                (Task)session.GetType().GetMethod(operation, flags)!.Invoke(session, args)!;
            if (source == "Objects")
            {
                await Inspect("SelectAsync", item with { Name = "parcel_rules" }, false);
                await Inspect("SetVisibleAsync", true);
                object? Read(string name) => session.GetType().GetProperty(name, flags)!.GetValue(session);
                if (Read("KeyNames") == null || Read("Columns") == null || !Equals(Read("ChildrenRead"), true))
                    throw new InvalidOperationException("Missing initial structure after reconnect");

                // Let Objects receive session.not_found first. Hold its UI callback until a
                // new inspector read is in flight on the same serialized reader.
                var browserPage = typeof(BrowserView).GetField("objects", flags)!.GetValue(view)!;
                var browserReply = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
                rpc.ChildGate = browserReply.Task;
                var queued = new HeldCompletion();
                var context = SynchronizationContext.Current;
                Task<bool> readPage;
                try
                {
                    SynchronizationContext.SetSynchronizationContext(queued);
                    readPage = (Task<bool>)browserPage.GetType().GetMethod("RefreshAsync")!
                        .Invoke(browserPage, [CancellationToken.None])!;
                }
                finally { SynchronizationContext.SetSynchronizationContext(context); }
                browserReply.SetException(LostSession());
                var notify = await queued.Posted.Task.WaitAsync(TimeSpan.FromSeconds(3));
                rpc.ChildGate = null;
                var lateColumns = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
                rpc.InspectionGate = lateColumns.Task;
                rpc.ColumnsStarted = new(TaskCreationOptions.RunContinuationsAsynchronously);
                var pendingInfo = Inspect("RefreshAsync");
                try
                {
                    await rpc.ColumnsStarted.Task.WaitAsync(TimeSpan.FromSeconds(3));
                    notify();
                    await readPage;
                }
                finally { lateColumns.SetResult(); }
                await pendingInfo;
                if (!Equals(Read("ErrorCode"), "session.not_found") || Read("Columns") != null ||
                    Read("KeyNames") != null || !Equals(Read("ChildrenRead"), false))
                    throw new InvalidOperationException("Inspector retained structure after Objects lost its session");
                int stopped = rpc.Requests;
                await Inspect("RefreshAsync");
                await Inspect("SetPageAsync", true);
                await Inspect("SetVisibleAsync", false);
                await Inspect("SetVisibleAsync", true);
                if (rpc.Requests != stopped) throw new InvalidOperationException("Inspector read a lost session");
                Console.WriteLine("PASS Objects loss drops pending inspector reads and blocks further requests");
            }
            else if (source == "Independent DDL")
            {
                var message = (TextBlock)type.GetField("connectionMessage", flags)!.GetValue(window)!;
                message.Text = "";
                rpc.InspectionGate = Task.FromException(LostSession());
                typeof(BrowserView).GetMethod("Open", flags)!.Invoke(view, [item with { Kind = MetadataKind.Trigger }, false]);
                for (int n = 0; n < 100 && message.Text == ""; n++) await Task.Delay(10);
                if (message.Text == "" || !Equals(message.ToolTip, message.Text) ||
                    AutomationProperties.GetLiveSetting(message) != AutomationLiveSetting.Polite)
                    throw new InvalidOperationException("Missing full connection feedback after independent DDL failure");
            }
            else
            {
                await Inspect("SelectAsync", item, false);
                if (source == "GetDdl") await Inspect("SetPageAsync", true);
                rpc.InspectionGate = Task.FromException(LostSession());
                await Inspect("SetVisibleAsync", true);
                if ((string?)session.GetType().GetProperty("Status", flags)!.GetValue(session) != "data_page.err_session_lost_head")
                    throw new InvalidOperationException(source + " did not receive session.not_found");
            }
            CheckBlocked(source, owner.Profile.Name);
            await view.LoadAsync(default);
            CheckBlocked(source + " followed by successful metadata", owner.Profile.Name);
            Retire(owner);
        }
        // Deliver an independent DDL error after retirement, reusing both physical IDs.
        var delayed = new TaskCompletionSource();
        var oldReader = (MetadataReader)Make(typeof(MetadataReader), new Host { InspectionGate = delayed.Task }, "fixture");
        var old = Synthetic("Retired", "fixture", metadata: oldReader);
        await Browse(old);
        var oldView = (BrowserView)BrowserPart(old, "View");
        typeof(BrowserView).GetMethod("Open", flags)!.Invoke(oldView,
            [new MetadataObject("fixture", "main", "", "old_trigger", MetadataKind.Trigger), false]);
        Retire(old);
        var replacement = Synthetic("Replacement", "fixture");
        await Browse(replacement);
        delayed.SetException(LostSession());
        // The reader serializes dispatch. Drain the old call and the UI continuation before checking.
        await oldReader.ListNodesAsync(new(oldReader.CatalogRoot), default);
        await window.Dispatcher.InvokeAsync(() => { }, System.Windows.Threading.DispatcherPriority.ContextIdle);
        if (!Allowed() || !Command("shell.toolbar.tables").IsEnabled)
            throw new InvalidOperationException("Late independent DDL failure poisoned replacement");
        Retire(replacement);
        Console.WriteLine("PASS inspector columns, DDL and independent DDL loss, persistent block and reconnect");

        // shell.toolbar.tables, shell.toolbar.views: use real namespaces, never the profile alias.
        var fixture = new Host { SchemaFixture = true };
        var nested = (MetadataReader)Make(typeof(MetadataReader), fixture, "fixture");
        // The old request has already failed when the UI replaces its page. Never publish its rows,
        // but do propagate a terminal session error to its owning browser and only to that browser.
        foreach (bool reconnect in new[] { false, true })
        {
            var owner = Synthetic("Interleaved", "fixture", "mysql", "catalog0", nested);
            await Browse(owner);
            NavigationTree().Items.OfType<TreeViewItem>().First().IsSelected = true;
            var firstView = (BrowserView)BrowserPart(owner, "View");
            var page = typeof(BrowserView).GetField("objects", flags)!.GetValue(firstView)!;
            var response = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            fixture.ChildGate = response.Task;
            var held = new HeldCompletion();
            var previous = SynchronizationContext.Current;
            Task<bool> refresh;
            try
            {
                SynchronizationContext.SetSynchronizationContext(held);
                refresh = (Task<bool>)page.GetType().GetMethod("RefreshAsync")!.Invoke(page, [CancellationToken.None])!;
            }
            finally { SynchronizationContext.SetSynchronizationContext(previous); }
            response.SetException(LostSession());
            var complete = await held.Posted.Task.WaitAsync(TimeSpan.FromSeconds(3));
            if (reconnect)
            {
                Retire(owner);
                fixture.ChildGate = null;
                owner = Synthetic("Replacement", "fixture", "mysql", "catalog0", nested);
                await Browse(owner);
                NavigationTree().Items.OfType<TreeViewItem>().First().IsSelected = true;
            }
            else
            {
                fixture.ChildGate = Task.FromException(new Grpc.Core.RpcException(
                    new Grpc.Core.Status(Grpc.Core.StatusCode.Unavailable, "temporary")));
                await firstView.ActivateKindAsync(MetadataKind.View);
                fixture.ChildGate = null;
            }
            complete();
            if (await refresh) throw new InvalidOperationException("Superseded page committed");
            if (reconnect)
            {
                if (!Allowed()) throw new InvalidOperationException("Old page invalidated the replacement browser");
            }
            else CheckBlocked("Superseded page session loss", "Interleaved");
            Retire(owner);
        }
        Console.WriteLine("PASS superseded page loss, temporary failure on replacement page and reconnect isolation");
        // shell.toolbar.target, shell.toolbar.new_query, shell.toolbar.views, object_tree.tree
        // TreeSelection suppresses the profile marker
        // even when IsSelected remains true. A group supplies no Inspector identity.
        var nodes = (System.Collections.IDictionary)type.GetField("nodes", flags)!.GetValue(window)!;
        var peerReader = (MetadataReader)Make(typeof(MetadataReader),
            new Host { SchemaFixture = true, CatalogCount = 0 }, "peer");
        var peer = Synthetic("East", "peer", "mysql", "catalog0", peerReader);
        var west = Synthetic("West", "fixture", "mysql", "catalog0", nested);
        await Browse(peer);
        await Browse(west);
        var westTree = NavigationTree();
        var westCatalogs = westTree.Items.OfType<TreeViewItem>().ToArray();
        westCatalogs[0].IsSelected = true;
        if (NeedsConfirmation(_ => (false, false)))
            throw new InvalidOperationException("Two online profiles prompted for the same scope");
        westCatalogs[1].IsExpanded = true;
        NavigationTree();
        var group = westCatalogs[1].Items.OfType<TreeViewItem>().Single(item =>
            AutomationProperties.GetAutomationId(item) == "object_tree.tree.row.group.tables");
        group.IsSelected = true;
        if (active.Count != 2 || !((TreeViewItem)nodes[west.Profile.Id]!).IsSelected ||
            westTree.SelectedItem != group || !(bool)BrowserPart(west, "TreeSelection") ||
            BrowserPart(west, "Selection") != null || pages.Navigation?.Target.ProfileId != west.Profile.Id)
            throw new InvalidOperationException("Expected two online profiles and a selected group without an object");
        CheckHint(true, "catalog0", "catalog1");
        if (!NeedsConfirmation(_ => (true, true)))
            throw new InvalidOperationException("Unmarked profile among two online profiles authorized a catalog-only hint");
        QueryHelp(west.Profile.Name, "catalog0");
        Help(Command("shell.toolbar.views"), west.Profile.Name, "catalog1");
        int westPrompts = 0;
        Func<string, bool> cancelWest = text =>
        {
            if (!text.Contains(west.Profile.Name) || text.Contains(peer.Profile.Name) ||
                !text.Contains("catalog0") || !text.Contains("catalog1"))
                throw new InvalidOperationException("Cross-catalog confirmation lost the active profile or scope");
            westPrompts++;
            return false;
        };
        var westPageCount = pages.Pages.Count;
        request.Invoke(window, [cancelWest]);
        await Category(MetadataKind.View, cancelWest);
        if (westPrompts != 2 || pages.Pages.Count != westPageCount || westTree.SelectedItem != group ||
            ((BrowserView)BrowserPart(west, "View")).ActiveKind != MetadataKind.Table)
            throw new InvalidOperationException("Expected both prompts and no changes after cancellation");
        Retire(peer);
        Refresh();
        if (westTree.SelectedItem != group || NeedsConfirmation(_ => (true, true)))
            throw new InvalidOperationException("Single online profile still prompted for the fully disclosed group");
        Retire(west);
        Console.WriteLine("PASS two online profiles, non-default Tables group, cancellation and single-profile recovery");

        // objects_page.toolbar, shell.toolbar.target. A single-profile catalog change only needs
        // the query catalog alongside the real path. Detached controls cannot prove disclosure.
        var single = Synthetic("Unique connection " + new string('A', 80), "fixture", "mysql", "catalog0", nested);
        ((MenuItem)more.ContextMenu.Items[0]).RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        request.Invoke(window, [(Func<string, bool>)(text => text.Contains(display.Text("shell.target_unbound")))]);
        var sameProfileDraft = (TabItem)tabs.SelectedItem;
        Bind((WorkspaceTab)sameProfileDraft.Tag, Session(single.Profile, "independent-query"));
        await Browse(single);
        var choices = NavigationTree().Items.OfType<TreeViewItem>().ToArray();
        choices[0].IsSelected = true;
        if (NeedsConfirmation(_ => (false, false)))
            throw new InvalidOperationException("Equivalent target depends on disclosure");
        await Category(MetadataKind.View, _ => throw new InvalidOperationException("Equivalent target prompted"));
        var singleView = (BrowserView)BrowserPart(single, "View");
        if (singleView.ActiveKind != MetadataKind.View) throw new InvalidOperationException("Equivalent dispatch");
        choices[1].IsSelected = true;
        var local = LocalHint();
        var pathLabel = (TextBlock)singleView.Objects.FindName("Scope");
        CheckHint(true, "catalog1", "catalog0");
        display.SetLanguage("zh");
        CheckHint(true, "catalog1", "catalog0");
        if (local.Text != display.Text("shell.target_new_query_uses").Replace("{database}", "catalog0"))
            throw new InvalidOperationException("Localized catalog reminder");
        QueryHelp(single.Profile.Name, "catalog0");
        display.SetLanguage("en");
        if (!pathLabel.Text.Contains("catalog1") || pathLabel.Text.Contains("catalog0") ||
            !local.Text.Contains("catalog0") || local.Text.Contains("catalog1") || local.Text.Contains(single.Profile.Name))
            throw new InvalidOperationException("Repeated or misattributed catalog");
        var profileRow = (TreeViewItem)nodes[single.Profile.Id]!;
        var profileName = ((DockPanel)profileRow.Header).Children.OfType<TextBlock>()
            .Single(name => name.Text == single.Profile.Name);
        CheckDisclosure(local, pathLabel, profileName);
        profileRow.IsSelected = false;
        if (!NeedsConfirmation(_ => (true, true)))
            throw new InvalidOperationException("Readable but unmarked profile authorized a catalog-only hint");
        ((MenuItem)more.ContextMenu.Items[0]).RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        if (pages.Navigation != null || profileRow.IsSelected || pages.ObjectsScope?.Target.ProfileId != single.Profile.Id ||
            !local.Text.Contains(single.Profile.Name) || !pathLabel.Text.Contains("catalog1"))
            throw new InvalidOperationException("Cleared navigation used an unmarked profile row as identity");
        CheckDisclosure(local, pathLabel);
        type.GetMethod("Activate", flags)!.Invoke(window, [single]);
        choices[1].IsSelected = true;
        tabs.SelectedItem = sameProfileDraft;
        var sameEntry = drafts[sameProfileDraft.Tag]!;
        var sameStatus = (TextBlock)sameEntry.GetType().GetProperty("Status", flags)!.GetValue(sameEntry)!;
        var draftHint = LocalHint();
        CheckHint(true, "catalog0", "catalog1");
        if (!sameStatus.Text.Contains(single.Profile.Name) || draftHint.Text.Contains(single.Profile.Name))
            throw new InvalidOperationException("Long profile repeated or missing on draft");
        Help(draftHint, single.Profile.Name, "catalog0", "catalog1");
        QueryHelp(single.Profile.Name, "catalog0");
        CheckDisclosure(draftHint, sameStatus);
        tabs.SelectedIndex = 0;
        Console.WriteLine("PASS complete, hidden and truncated target parts, clear selection and shared draft identity");
        var prompts = 0;
        bool VerifyPrompt(string prompt, bool accept)
        {
            if (!prompt.Contains("catalog0") || !prompt.Contains("catalog1") || !prompt.Contains(single.Profile.Name) ||
                prompt.Contains("stale caption"))
                throw new InvalidOperationException("Incomplete target disclosure");
            prompts++;
            return accept;
        }
        var countBefore = pages.Pages.Count;
        request.Invoke(window, [(Func<string, bool>)(text => VerifyPrompt(text, false))]);
        tabs.SelectedItem = sameProfileDraft;
        request.Invoke(window, [(Func<string, bool>)(text => VerifyPrompt(text, false))]);
        tabs.SelectedIndex = 0;
        local.Text = "stale caption";
        if (!NeedsConfirmation(_ => (true, true)))
            throw new InvalidOperationException("Stale disclosure treated as current");
        await Category(MetadataKind.View, text => VerifyPrompt(text, false));
        if (prompts != 3 || pages.Pages.Count != countBefore)
            throw new InvalidOperationException("Missing confirmation for detached or stale target");
        Refresh();
        await Category(MetadataKind.View, text => VerifyPrompt(text, true));
        if (prompts != 4 || !choices[1].IsSelected || singleView.ActiveKind != MetadataKind.View ||
            !pathLabel.Text.Contains("catalog1") || !QueryHelp("catalog0").Contains(single.Profile.Name))
            throw new InvalidOperationException("Confirmed category used the query scope");
        request.Invoke(window, [(Func<string, bool>)(text =>
        {
            VerifyPrompt(text, true);
            typeof(BrowserView).GetMethod("ReportSessionLost", flags)!.Invoke(singleView, null);
            return true;
        })]);
        if (prompts != 5 || pages.Pages.Count != countBefore)
            throw new InvalidOperationException("Lost session accepted during confirmation");
        CheckBlocked("Lost during confirmation", single.Profile.Name);
        Help(LocalHint(), single.Profile.Name, "catalog0", "catalog1");
        tabs.SelectedItem = sameProfileDraft;
        CheckBlocked("Lost navigation alongside long draft binding", single.Profile.Name);
        Help(LocalHint(), single.Profile.Name, "catalog0", "catalog1");
        if (!sameStatus.Text.Contains(single.Profile.Name))
            throw new InvalidOperationException("Navigation loss rewrote draft binding");
        Retire(single);
        Console.WriteLine("PASS local catalog hint, shared confirmation, equivalent dispatch and session loss during confirmation");
        var server = Synthetic(bound.Profile.Name, "fixture", "mysql", "catalog0", nested);
        await Browse(server);
        var catalogs = NavigationTree().Items.OfType<TreeViewItem>().ToArray();
        catalogs[0].IsSelected = true;
        CheckHint(false);
        QueryHelp(server.Profile.Name, "catalog0");
        catalogs[1].IsSelected = true;
        CheckHint(true, "catalog1", "catalog0");
        Help(Command("shell.toolbar.tables"), "catalog1");
        if (QueryHelp(server.Profile.Name, "catalog0").Contains("catalog1") ||
            pages.CaptureTarget().Target?.Database != null)
            throw new InvalidOperationException("Objects catalog leaked into query target");
        int before = pages.Pages.Count;
        bool prompted = false;
        Func<string, bool> cancel = prompt =>
        {
            prompted = prompt.Contains("catalog0") && prompt.Contains("catalog1");
            return false;
        };
        request.Invoke(window, [cancel]);
        if (!prompted || pages.Pages.Count != before)
            throw new InvalidOperationException("Cancelled confirmation opened a draft");
        var browser = (BrowserView)BrowserPart(server, "View");
        prompted = false;
        await Category(MetadataKind.View, cancel);
        if (!prompted || browser.ActiveKind != MetadataKind.Table || !catalogs[1].IsSelected)
            throw new InvalidOperationException("Cancelled category confirmation changed Objects");
        Func<string, bool> changed = prompt =>
        {
            if (!prompt.Contains("catalog0")) throw new InvalidOperationException("Incomplete confirmation");
            catalogs[0].IsSelected = true;
            return true;
        };
        request.Invoke(window, [changed]);
        if (pages.Pages.Count != before || !catalogs[0].IsSelected)
            throw new InvalidOperationException("Scope changed during confirmation");
        CheckHint(true, display.Text("object_tree.target_unavailable"));
        // A changed scope cannot be authorized by restoring its original name before returning.
        catalogs[1].IsSelected = true;
        await Category(MetadataKind.View, prompt =>
        {
            catalogs[0].IsSelected = true;
            catalogs[1].IsSelected = true;
            return true;
        });
        if (browser.ActiveKind != MetadataKind.Table)
            throw new InvalidOperationException("Reused confirmation after switching away and back");
        CheckHint(true, display.Text("object_tree.target_unavailable"));
        // object_tree.tree: losing a selected catalog during projection never selects the profile default.
        catalogs[1].IsSelected = true;
        fixture.CatalogCount = 3;
        await browser.LoadAsync(default);
        CheckHint(true, "catalog1", "catalog0");
        if (!Allowed()) throw new InvalidOperationException("Retained catalog was invalidated");

        // shell.toolbar.target, shell.toolbar.tables: transport failure alone does not revoke a session.
        var captured = pages.CaptureTarget();
        fixture.ChildGate = Task.FromException(new Grpc.Core.RpcException(
            new Grpc.Core.Status(Grpc.Core.StatusCode.Unavailable, "fixture")));
        await browser.ActivateKindAsync(MetadataKind.View);
        var retry = (Button)browser.Objects.FindName("Retry");
        var results = (DataGrid)browser.Objects.FindName("Rows");
        if (retry.Visibility != Visibility.Visible || results.Items.Count != 0)
            throw new InvalidOperationException("Transient failure did not offer a retry");
        fixture.ChildGate = null;
        retry.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        for (int n = 0; n < 100 && results.Items.Count == 0; n++) await Task.Delay(10);
        if (results.Items.Count != 1 || retry.Visibility != Visibility.Collapsed || pages.CaptureTarget() != captured)
            throw new InvalidOperationException("Retry did not recover on the same session");
        bool tablesEnabled = Command("shell.toolbar.tables").IsEnabled;
        bool canQuery = Allowed();
        if (!tablesEnabled || !canQuery)
            throw new InvalidOperationException($"Recovered UNAVAILABLE: Tables={tablesEnabled}, CheckTarget={canQuery}");
        CheckHint(true, "catalog1", "catalog0");
        Console.WriteLine("PASS transient UNAVAILABLE retry on the same session, Tables and CheckTarget enabled");

        fixture.CatalogCount = 1;
        await browser.LoadAsync(default);
        CheckBlocked("Removed catalog", "catalog1");
        fixture.CatalogCount = 2;
        await browser.LoadAsync(default);
        CheckBlocked("Returned catalog without reselection", "catalog1");
        NavigationTree().Items.OfType<TreeViewItem>().First().IsSelected = true;
        CheckHint(false);
        if (!Allowed()) throw new InvalidOperationException("Explicit selection stayed blocked");
        NavigationTree().Items.OfType<TreeViewItem>().Last().IsSelected = true;
        fixture.CatalogCount = 1;
        await browser.LoadAsync(default);
        CheckBlocked("Removed again", "catalog1");
        ((MenuItem)more.ContextMenu.Items[0]).RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        if (!Allowed() || pages.Navigation != null) throw new InvalidOperationException("Explicit clear stayed blocked");
        NavigationTree().Items.OfType<TreeViewItem>().First().IsSelected = true;
        Console.WriteLine("PASS retained, removed and returned catalog, explicit reselection and clear");
        tabs.SelectedItem = draft;
        CheckHint(true, server.Profile.Name, "catalog0");
        Retire(server);
        var noDefault = Synthetic("No database", "fixture", "mysql", "", nested);
        await Browse(noDefault);
        NavigationTree().Items.OfType<TreeViewItem>().First().IsSelected = true;
        CheckHint(true, "catalog0", display.Text("shell.target_connection_only"));
        if (QueryHelp(noDefault.Profile.Name).Contains("catalog0"))
            throw new InvalidOperationException("A connection without a database borrowed the Objects scope");
        var selected = pages.Navigation!;
        var objectsScope = pages.ObjectsScope!;
        if (!pages.ConfirmBrowseReleased((BrowseRegistration)registrations[noDefault]!) ||
            pages.RegisterBrowseSession(pages.Backend!.Value, new(noDefault.ConnectionId, noDefault.SessionId)) == null)
            throw new InvalidOperationException("Replace registration with identical session IDs");
        pages.Navigation = selected;
        pages.ObjectsScope = objectsScope;
        Refresh();
        CheckHint(true, "Target unavailable");
        RejectDraft();
        Retire(noDefault);

        var postgres = Synthetic("Schemas", "fixture", "postgresql", "catalog0", nested);
        await Browse(postgres);
        var database = NavigationTree().Items.OfType<TreeViewItem>().First();
        database.IsExpanded = true;
        for (int n = 0; n < 100 && !database.Items.OfType<TreeViewItem>().Any(i => i.Tag is MetadataObject); n++)
            await Task.Delay(10);
        NavigationTree();
        database.Items.OfType<TreeViewItem>().Single(i => i.Tag is MetadataObject).IsSelected = true;
        CheckHint(true, "catalog0", "public", display.Text("shell.target_schema_unspecified"));
        Help(Command("shell.toolbar.tables"), "catalog0", "public");
        if (QueryHelp("Schemas", "catalog0").Contains("public"))
            throw new InvalidOperationException("Unknown query schema was inferred from Objects");
        fixture.ChildGate = Task.FromException(LostSession());
        await Category(MetadataKind.View, text => text.Contains("public") &&
            text.Contains(display.Text("shell.target_schema_unspecified")));
        for (int n = 0; n < 100 && Command("shell.toolbar.views").IsEnabled; n++) await Task.Delay(10);
        CheckHint(true, "Target unavailable", "Schemas");
        if (Command("shell.toolbar.tables").IsEnabled)
            throw new InvalidOperationException("Lost browsing session is still actionable");
        RejectDraft();
        Retire(postgres);
        Console.WriteLine("PASS catalog, schema, duplicate aliases, confirmation cancel/revalidation and reported session loss");
        // Arrange the entire shell last. Detached Inspector tests above own their visibility lifecycle.
        CheckChrome(window, display);
    }
}

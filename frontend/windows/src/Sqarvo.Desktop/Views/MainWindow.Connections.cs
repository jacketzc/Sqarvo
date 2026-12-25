using System.Collections.Specialized;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using Sqarvo.Desktop.Browser;
using Sqarvo.Infrastructure.Rpc;

namespace Sqarvo.Desktop.Views;

public partial class MainWindow
{
    private readonly ConnectionTree connections = new();
    private readonly Button navigationMore = ActionButton("object_tree.header.more", "object_tree.more", "tree.more");
    private readonly Button collapseAll = ActionButton("object_tree.header.collapse_all", "object_tree.collapse_all", "tree.collapse_all");
    private readonly ContentControl explorer = new() { HorizontalContentAlignment = HorizontalAlignment.Stretch,
        VerticalContentAlignment = VerticalAlignment.Stretch };
    private readonly TabControl tabs = new();
    private readonly TabItem objects = new();
    private readonly TextBlock connectionMessage = new();
    private readonly RoutedUICommand newConnection = new();
    private readonly Dictionary<string, WorkspaceConnection> active = [];
    private readonly Dictionary<WorkspaceConnection, Sqarvo.Core.Workspace.BrowseRegistration> registrations = [];
    private readonly Dictionary<string, ProfileInfo> profiles = [];
    private readonly Dictionary<string, TreeViewItem> nodes = [];
    private readonly Dictionary<string, HashSet<ProfileItem>> profileNames = new(StringComparer.Ordinal);
    private Task pending = Task.CompletedTask;
    private bool editing;
    private WorkspaceConnection? selected;
    private CancellationToken Token => lifetime.Token;
    private string Text(string key) => display.Text(key);

    private static TextBlock LabelFor(string key)
    {
        var label = new TextBlock { TextWrapping = TextWrapping.Wrap };
        label.SetResourceReference(TextBlock.TextProperty, key);
        label.SetResourceReference(MarginProperty, "gap_md_all");
        return label;
    }

    private static Button ActionButton(string id, string label, string? icon = null)
    {
        var button = new Button();
        button.SetResourceReference(StyleProperty, icon == null ? "WorkspaceAction" : "WorkspaceIcon");
        AutomationProperties.SetAutomationId(button, id);
        button.SetResourceReference(AutomationProperties.NameProperty, label);
        button.SetResourceReference(ToolTipProperty, label);
        button.SetResourceReference(HeightProperty, "toolbar_button_height");
        if (icon == null) button.SetResourceReference(ContentProperty, label);
        else button.SetResourceReference(ContentProperty, icon);
        return button;
    }

    private void ShowNavigation()
    {
        var navigation = new DockPanel();
        navigation.Resources.MergedDictionaries.Add(new ResourceDictionary
        {
            Source = new Uri("/Sqarvo;component/Browser/BrowserStyles.xaml", UriKind.Relative)
        });
        var heading = new DockPanel();
        heading.SetResourceReference(MinHeightProperty, "navigation_header_height");
        heading.SetResourceReference(MarginProperty, "gap_sm_horizontal");
        AutomationProperties.SetAutomationId(heading, "object_tree.header");
        var refresh = new MenuItem();
        AutomationProperties.SetAutomationId(refresh, "connections.refresh");
        refresh.SetResourceReference(HeaderedItemsControl.HeaderProperty, "object_tree.ctx_menu_refresh_objects");
        refresh.SetResourceReference(AutomationProperties.NameProperty, "object_tree.ctx_menu_refresh_objects");
        refresh.Click += (_, _) => RunConnectionAction(ReloadAsync);
        navigationMore.ContextMenu = new ContextMenu
        {
            PlacementTarget = navigationMore,
            Placement = System.Windows.Controls.Primitives.PlacementMode.Bottom,
            Items = { ClearSelectionItem(), refresh }
        };
        navigationMore.Click += (_, _) => navigationMore.ContextMenu.IsOpen = true;
        collapseAll.Click += (_, _) =>
        {
            if (searching)
            {
                foreach (var host in browsers.Values)
                    if (host.View.HasProjectedBranches) host.View.CollapseAll();
            }
            else NavigationBrowser()?.CollapseAll();
        };
        foreach (var button in new[] { navigationMore, collapseAll })
        {
            DockPanel.SetDock(button, Dock.Right);
            button.VerticalAlignment = VerticalAlignment.Center;
            button.SetResourceReference(HeightProperty, "navigation_header_button");
            button.SetResourceReference(WidthProperty, "navigation_header_button");
            heading.Children.Add(button);
        }
        var title = LabelFor("object_tree.connections");
        DockPanel.SetDock(title, Dock.Left);
        title.TextWrapping = TextWrapping.NoWrap;
        title.TextTrimming = TextTrimming.CharacterEllipsis;
        title.VerticalAlignment = VerticalAlignment.Center;
        title.Margin = default;
        title.SetResourceReference(ForegroundProperty, "workspace.title");
        title.SetResourceReference(FontSizeProperty, "font_ui");
        title.SetResourceReference(FontWeightProperty, "font_weight_ui_weight");
        heading.Children.Add(title);
        DockPanel.SetDock(heading, Dock.Top);
        navigation.Children.Add(heading);
        connectionMessage.SetResourceReference(StyleProperty, "ConnectionMessage");
        connectionMessage.SetResourceReference(ForegroundProperty, "workspace.secondary");
        AutomationProperties.SetLiveSetting(connectionMessage, AutomationLiveSetting.Polite);
        // Keep transient feedback inside the existing header, above the saved profiles.
        heading.Children.Add(connectionMessage);
        MountSearch(navigation);
        VirtualizingPanel.SetIsVirtualizing(connections, true);
        ((INotifyCollectionChanged)connections.Items).CollectionChanged += ProfileRowsChanged;
        connections.SetResourceReference(AutomationProperties.NameProperty, "object_tree.connections");
        AutomationProperties.SetAutomationId(connections, "object_tree.connections");
        DockPanel.SetDock(connections, Dock.Top);
        connections.SetResourceReference(MaxHeightProperty, "workspace_target_height");
        connections.BorderThickness = connections.Padding = new Thickness(0);
        connections.Background = Brushes.Transparent;
        ScrollViewer.SetHorizontalScrollBarVisibility(connections, ScrollBarVisibility.Disabled);
        navigation.Children.Add(connections);
        navigation.Children.Add(explorer);
        Panes.Navigation.Content = navigation;
    }

    private void ShowWorkspace()
    {
        AutomationProperties.SetAutomationId(objects, "objects.page");
        objects.SetResourceReference(HeaderedContentControl.HeaderProperty, "tab.objects");
        objects.ToolTip = "Objects";
        AutomationProperties.SetName(objects, "Objects");
        objects.Content = LabelFor("shell.title_not_connected");
        tabs.SetResourceReference(TemplateProperty, "WorkspaceTabs");
        tabs.Items.Add(objects);
        Panes.Workspace.Content = tabs;

        CommandBindings.Add(new CommandBinding(newConnection,
            (_, _) => RunConnectionAction(() => EditAsync(null)),
            (_, e) => e.CanExecute = !editing && !closing && !offline));
        InputBindings.Add(new KeyBinding(newConnection, Key.N, ModifierKeys.Control));
        var menu = new MenuItem { Command = newConnection, InputGestureText = "Ctrl+N" };
        menu.SetResourceReference(HeaderedItemsControl.HeaderProperty, "shell.menu.new_connection");
        FileMenu.Items.Insert(0, menu);
        var connectButton = ToolbarAction("connect", "tree.connection");
        connectButton.SetResourceReference(BackgroundProperty, "brand.primary");
        connectButton.SetResourceReference(ForegroundProperty, "brand.onAccent");
        connectButton.SetResourceReference(MarginProperty, "gap_sm_end");
        connectButton.Command = newConnection;
        Commands.Items.Add(connectButton);
        restart = ActionButton("shell.service.restart", "shell.error_disconnected_reconnect");
        restart.Visibility = Visibility.Collapsed;
        restart.Click += (_, _) =>
        {
            if (offline && !closing && starting.IsCompleted && monitoring.IsCompleted)
                starting = RestartAsync();
        };
        Commands.Items.Add(restart);
        Commands.Visibility = Visibility.Visible;
        SetupDrafts();
        SetupCategories();
    }

    private void RunConnectionAction(Func<Task> action)
    {
        if (closing || editing || offline) return;
        editing = true;
        UpdateToolbar();
        pending = RunAsync();
        async Task RunAsync()
        {
            connectionMessage.Text = "";
            connections.IsEnabled = false;
            CommandManager.InvalidateRequerySuggested();
            try { await action(); }
            catch (OperationCanceledException) when (closing) { }
            catch (Exception ex)
            {
                if (!closing) connectionMessage.Text = Text("shell.title_connect_failed") +
                    " · " + WorkspaceService.FailureCode(ex);
            }
            finally
            {
                editing = false;
                UpdateToolbar();
                connections.IsEnabled = true;
                CommandManager.InvalidateRequerySuggested();
            }
        }
    }

    private async Task ReloadAsync()
    {
        var snapshot = await service!.ProfilesAsync(Token);
        if (!closing) ApplyProfileSnapshot(snapshot);
    }

    private void ApplyProfileSnapshot(ProfileInfo[] snapshot)
    {
        var ids = snapshot.Select(p => p.Id).ToHashSet(StringComparer.Ordinal);
        // The snapshot is applied synchronously. Reproject once after the batch, so
        // intermediate removals do not disable the editor and take away focus.
        updatingSearch = true;
        try
        {
            foreach (var old in profiles.Values.ToArray())
                if (!active.ContainsKey(old.Id) && !ids.Contains(old.Id)) RemoveProfile(old);
            foreach (var profile in snapshot)
                if (!active.ContainsKey(profile.Id) && profiles.GetValueOrDefault(profile.Id)?.Revision != profile.Revision)
                    AddProfile(profile);
        }
        finally
        {
            // Never turn a replacement chosen by TreeView into a new navigation target.
            if (pages.Navigation == null && connections.SelectedItem is ProfileItem automatic)
                automatic.IsSelected = false;
            updatingSearch = false;
            ProjectSearch();
        }
    }

    private void RemoveProfile(ProfileInfo profile)
    {
        if (pages.Navigation?.Target.ProfileId == profile.Id) pages.Navigation = null;
        profiles.Remove(profile.Id);
        UpdateChoices();
        if (nodes.Remove(profile.Id, out var item))
        {
            // Deselect before removing the container. Otherwise TreeView promotes
            // its first remaining item even while snapshot notifications are muted.
            SetProfileFilter(null);
            item.IsSelected = false;
            connections.Items.Remove(item);
        }
    }

    // Track the actual list, including the reset on service loss. Only the 1 ↔ 2
    // transition changes the description of an existing row.
    private void ProfileRowsChanged(object? sender, NotifyCollectionChangedEventArgs change)
    {
        if (changingProfileFilter || change.Action == NotifyCollectionChangedAction.Move) return;
        if (change.Action == NotifyCollectionChangedAction.Reset)
        {
            profileNames.Clear();
            foreach (ProfileItem row in connections.Items) Index(row);
            ProjectSearch();
            return;
        }
        if (change.OldItems != null)
            foreach (ProfileItem row in change.OldItems)
            {
                var group = profileNames[row.Profile.Name];
                group.Remove(row);
                if (group.Count == 0) profileNames.Remove(row.Profile.Name);
                else if (group.Count == 1) group.Single().Describe(false);
            }
        if (change.NewItems != null)
            foreach (ProfileItem row in change.NewItems) Index(row);
        ProjectSearch();

        void Index(ProfileItem row)
        {
            var name = row.Profile.Name;
            if (!profileNames.TryGetValue(name, out var group)) profileNames.Add(name, group = []);
            if (group.Count == 1) group.Single().Describe(true);
            group.Add(row);
            row.Describe(group.Count > 1);
        }
    }

    // The outer scrolling items host measures rows with infinite height. Pass the
    // actual pane constraint down before the inner TreeViews generate containers.
    private sealed class ConnectionTree : TreeView
    {
        internal double ResultHeight { get; private set; } = double.PositiveInfinity;

        protected override Size MeasureOverride(Size constraint)
        {
            if (ResultHeight != constraint.Height)
            {
                ResultHeight = constraint.Height;
                foreach (ProfileItem row in Items)
                    if (row.HasItems && row.Items[0] is FrameworkElement results)
                        results.MaxHeight = ResultHeight;
            }
            return base.MeasureOverride(constraint);
        }
    }

    private sealed class ProfileItem(UIElement indicator, TextBlock label) : TreeViewItem
    {
        private string? identity;

        public ProfileInfo Profile => (ProfileInfo)Tag;

        // The result is the session's native tree, with its own selection and input routing.
        protected override bool IsItemItsOwnContainerOverride(object item) =>
            item is DockPanel || base.IsItemItsOwnContainerOverride(item);

        internal void ShowResults(FrameworkElement? navigation, double viewportHeight)
        {
            // A filtered-out profile does not participate in ConnectionTree.MeasureOverride.
            // Refresh its constraint even when reusing the same session tree.
            if (navigation != null) navigation.MaxHeight = viewportHeight;
            if (Items.Count != 0 && Items[0] == navigation) return;
            if (Items.Count != 0)
            {
                var previous = (FrameworkElement)Items[0];
                Items.Clear();
                previous.ClearValue(MaxHeightProperty);
            }
            if (navigation != null) Items.Add(navigation);
            IsExpanded = navigation != null;
        }

        public void Describe(bool duplicate)
        {
            var description = duplicate ? $"{label.Text} ({Profile.Id})" : label.Text;
            if (identity == description) return;
            identity = description;
            DismissHint();
            AutomationProperties.SetHelpText(this, description == label.Text ? "" : description);
            UpdateHint();
        }

        public void DismissHint()
        {
            if (ToolTip is ToolTip { IsOpen: true } hint) hint.IsOpen = false;
        }

        protected override Size ArrangeOverride(Size arrangeBounds)
        {
            var result = base.ArrangeOverride(arrangeBounds);
            UpdateHint();
            return result;
        }

        private void UpdateHint()
        {
            if (identity == null) return;
            bool needed = identity != label.Text;
            if (!needed && label.IsArrangeValid)
            {
                var text = new FormattedText(label.Text, label.Language.GetSpecificCulture(), label.FlowDirection,
                    new Typeface(label.FontFamily, label.FontStyle, label.FontWeight, label.FontStretch),
                    label.FontSize, label.Foreground, null, TextOptions.GetTextFormattingMode(label),
                    VisualTreeHelper.GetDpi(label).PixelsPerDip);
                needed = text.WidthIncludingTrailingWhitespace > label.ActualWidth;
            }
            if (!needed)
            {
                DismissHint();
                if (ToolTip != null) ToolTip = null;
            }
            else if (ToolTip is ToolTip hint) hint.Content = identity;
            else ToolTip = new ToolTip { Content = identity, Placement = PlacementMode.Right };
        }

        public void SetOnline(bool connected)
        {
            if (!connected && IsSelected) SetProfileHighlight(this, true);
            indicator.Visibility = connected ? Visibility.Visible : Visibility.Hidden;
            SetResourceReference(AutomationProperties.ItemStatusProperty,
                connected ? "object_tree.badge_connected" : "object_tree.badge_disconnected");
        }
    }

    private void SetOnline(string id, bool connected)
    {
        if (nodes.TryGetValue(id, out var node) && node is ProfileItem profile)
            profile.SetOnline(connected);
    }

    private static void SetProfileHighlight(TreeViewItem node, bool highlighted)
    {
        NavigationRow.SetIsCurrent(node, highlighted);
        if (node is ProfileItem profile) profile.DismissHint();
    }

    private void AddProfile(ProfileInfo profile)
    {
        if (profiles.TryGetValue(profile.Id, out var previous)) RemoveProfile(previous);
        profiles[profile.Id] = profile;
        var header = new DockPanel();
        // ProfileRow owns the trailing inset. Reserve the same slot while disconnected.
        var online = new System.Windows.Shapes.Ellipse
        {
            Visibility = Visibility.Hidden,
            VerticalAlignment = VerticalAlignment.Center,
            HorizontalAlignment = HorizontalAlignment.Right
        };
        online.SetResourceReference(WidthProperty, "status_dot_diameter");
        online.SetResourceReference(HeightProperty, "status_dot_diameter");
        online.SetResourceReference(System.Windows.Shapes.Shape.FillProperty, "display.online");
        online.SetResourceReference(ToolTipProperty, "object_tree.badge_connected");
        DockPanel.SetDock(online, Dock.Right);
        header.Children.Add(online);
        var image = new ContentControl { Focusable = false, VerticalAlignment = VerticalAlignment.Center };
        image.SetResourceReference(ContentProperty, profile.Fields.Driver switch
        {
            "sqlite" => "tree.connection.local",
            "mariadb" or "mysql" => "tree.connection",
            _ => "tree.connection.generic"
        });
        image.SetResourceReference(WidthProperty, "icon_box");
        image.SetResourceReference(HeightProperty, "icon_box");
        image.SetResourceReference(MarginProperty, "gap_sm_end");
        header.Children.Add(image);
        var name = new TextBlock { Text = profile.Name, TextTrimming = TextTrimming.CharacterEllipsis,
            VerticalAlignment = VerticalAlignment.Center };
        name.SetResourceReference(MarginProperty, "gap_sm_end");
        header.Children.Add(name);
        var item = new ProfileItem(online, name) { Header = header, Tag = profile };
        item.SetResourceReference(StyleProperty, "NavigationItem");
        item.SetResourceReference(TemplateProperty, "ProfileRow");
        item.MouseLeave += (_, _) => item.DismissHint();
        item.Unloaded += (_, _) => item.DismissHint();
        item.Unselected += (_, e) =>
        {
            if (e.OriginalSource == item) SetProfileHighlight(item, false);
        };
        item.SetResourceReference(AutomationProperties.ItemStatusProperty, "object_tree.badge_disconnected");
        AutomationProperties.SetName(item, profile.Name);
        AutomationProperties.SetAutomationId(item, "profile." + profile.Id);
        item.ContextMenu = new ContextMenu();
        item.ContextMenuOpening += (_, e) =>
        {
            if (e.Source is DependencyObject origin && FindTreeItem(origin) != item) return;
            var context = item.ContextMenu!;
            context.Items.Clear();
            void Add(string key, Func<Task> action)
            {
                var entry = new MenuItem();
                entry.SetResourceReference(HeaderedItemsControl.HeaderProperty, key);
                entry.Click += (_, _) => RunConnectionAction(action);
                context.Items.Add(entry);
            }
            if (active.TryGetValue(profile.Id, out var connection))
            {
                Add("object_tree.ctx_menu_disconnect", () => DisconnectAsync(connection));
                Add("shell.error_disconnected_reconnect", async () =>
                {
                    await DisconnectAsync(connection);
                    if (!closing) await ConnectAsync(profile);
                });
            }
            else
            {
                Add("object_tree.ctx_menu_connect_saved", () => ConnectAsync(profile));
                Add("object_tree.ctx_menu_edit_saved", () => EditAsync(profile));
                context.Items.Add(new Separator());
                Add("object_tree.ctx_menu_delete_saved", () => DeleteAsync(profile));
            }
        };
        item.MouseDoubleClick += (_, e) =>
        {
            if (e.ChangedButton != MouseButton.Left || FindTreeItem(e.OriginalSource as DependencyObject) != item) return;
            e.Handled = true;
            RunConnectionAction(() => ConnectAsync(profile));
        };
        item.KeyDown += (_, e) =>
        {
            if (e.Key != Key.Enter || !item.IsKeyboardFocused) return;
            e.Handled = true;
            RunConnectionAction(() => ConnectAsync(profile));
        };
        item.Selected += (_, e) =>
        {
            if (e.OriginalSource != item || changingProfileFilter || updatingSearch || closing || offline) return;
            SetProfileHighlight(item, true);
            if (active.TryGetValue(profile.Id, out var connection))
            {
                if (selected != connection || pages.Navigation == null) Activate(connection);
                else SetProfileHighlight(item, !browsers[connection].TreeSelection);
            }
            else SelectDisconnected(profile);
        };
        nodes.Add(profile.Id, item);
        connections.Items.Add(item);
        UpdateChoices();
    }

    private static TreeViewItem? FindTreeItem(DependencyObject? element)
    {
        while (element is System.Windows.Media.Visual visual)
        {
            if (element is TreeViewItem item) return item;
            element = System.Windows.Media.VisualTreeHelper.GetParent(visual);
        }
        return null;
    }

    private async Task EditAsync(ProfileInfo? original)
    {
        var drivers = await service!.DriversAsync(Token);
        if (closing) return;
        if (drivers.Length == 0 || original != null && !drivers.Any(d => d.Id == original.Fields.Driver))
        {
            connectionMessage.Text = Text(original == null ? "dialogs.no_drivers_status" : "dialogs.saved_driver_unavailable_title");
            return;
        }
        await using var editor = service.Edit(original);
        var dialog = new ConnectionDialog(this, drivers, original, editor, Token);
        if (dialog.ShowDialog() != true || dialog.Saved is not { } saved || closing) return;
        AddProfile(saved);
        if (dialog.Connect) await ConnectAsync(saved);
    }

    private async Task DeleteAsync(ProfileInfo profile)
    {
        var fields = profile.Fields;
        string target = fields.Driver == "sqlite" ? fields.Path : $"{fields.Host}:{fields.Port}";
        string prompt = Text("object_tree.dlg_delete_body").Replace("{name}", profile.Name).Replace("{target}", target);
        if (MessageBox.Show(this, prompt, Text("object_tree.dlg_delete_heading"), MessageBoxButton.YesNo,
            MessageBoxImage.Warning, MessageBoxResult.No) != MessageBoxResult.Yes) return;
        await service!.DeleteAsync(profile, Token);
        if (!closing) RemoveProfile(profile);
    }

    private async Task ConnectAsync(ProfileInfo profile)
    {
        if (!profiles.TryGetValue(profile.Id, out var current) || current != profile) return;
        if (active.TryGetValue(profile.Id, out var existing)) { Activate(existing); return; }
        connectionMessage.Text = Text("shell.title_connecting");
        var connected = await service!.ConnectAsync(profile, Token);
        connectionMessage.Text = "";
        if (closing) { await connected.DisposeAsync(); return; }
        var registration = pages.RegisterBrowseSession(pages.Backend!.Value,
            new(connected.ConnectionId, connected.SessionId));
        if (registration == null) throw new InvalidOperationException("Conflicting session ownership");
        registrations.Add(connected, registration);
        active.Add(profile.Id, connected);
        SetOnline(profile.Id, true);
        await CreateBrowserAsync(connected);
    }

    private async Task DisconnectAsync(WorkspaceConnection connection)
    {
        active.Remove(connection.Profile.Id);
        SetOnline(connection.Profile.Id, false);
        RetireBrowser(connection);
        await connection.DisposeAsync();
        if (registrations.Remove(connection, out var registration)) pages.ConfirmBrowseReleased(registration);
    }

    private async Task DrainWorkspaceAsync()
    {
        await pending;
        await DrainDraftsAsync();
        foreach (var connection in active.Values.ToArray())
        {
            try { await DisconnectAsync(connection); }
            catch (Exception) { System.Diagnostics.Trace.TraceWarning("Session close unconfirmed."); }
        }
    }
}

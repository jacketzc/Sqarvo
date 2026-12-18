using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using Sqarvo.Infrastructure.Rpc;

namespace Sqarvo.Desktop.Views;

public partial class MainWindow
{
    private readonly TreeView connections = new();
    private readonly ContentControl explorer = new() { HorizontalContentAlignment = HorizontalAlignment.Stretch,
        VerticalContentAlignment = VerticalAlignment.Stretch };
    private readonly TabControl tabs = new();
    private readonly TabItem objects = new() { Header = "Objects" };
    private readonly TextBlock connectionMessage = new() { TextWrapping = TextWrapping.Wrap };
    private readonly RoutedUICommand newConnection = new();
    private readonly Dictionary<string, WorkspaceConnection> active = [];
    private readonly Dictionary<WorkspaceConnection, Sqarvo.Core.Workspace.BrowseRegistration> registrations = [];
    private readonly Dictionary<string, ProfileInfo> profiles = [];
    private readonly Dictionary<string, TreeViewItem> nodes = [];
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
        AutomationProperties.SetAutomationId(button, id);
        button.SetResourceReference(AutomationProperties.NameProperty, label);
        button.SetResourceReference(ToolTipProperty, label);
        button.SetResourceReference(HeightProperty, "toolbar_button_height");
        if (icon == null) button.SetResourceReference(ContentProperty, label);
        else button.SetResourceReference(ContentProperty, icon);
        return button;
    }

    private void ShowWorkspace()
    {
        var navigation = new DockPanel();
        var heading = new DockPanel();
        var refresh = ActionButton("connections.refresh", "object_tree.ctx_menu_refresh_objects", "action.refresh");
        refresh.Click += (_, _) => RunConnectionAction(ReloadAsync);
        DockPanel.SetDock(refresh, Dock.Right);
        heading.Children.Add(refresh);
        heading.Children.Add(LabelFor("object_tree.connections"));
        DockPanel.SetDock(heading, Dock.Top);
        navigation.Children.Add(heading);
        connectionMessage.SetResourceReference(MarginProperty, "gap_md_all");
        AutomationProperties.SetLiveSetting(connectionMessage, AutomationLiveSetting.Polite);
        DockPanel.SetDock(connectionMessage, Dock.Top);
        navigation.Children.Add(connectionMessage);
        connections.SetResourceReference(AutomationProperties.NameProperty, "object_tree.connections");
        AutomationProperties.SetAutomationId(connections, "object_tree.connections");
        DockPanel.SetDock(connections, Dock.Top);
        connections.SetResourceReference(MaxHeightProperty, "workspace_target_height");
        navigation.Children.Add(connections);
        navigation.Children.Add(explorer);
        Panes.Navigation.Content = navigation;
        AutomationProperties.SetAutomationId(objects, "objects.page");
        objects.Content = LabelFor("shell.title_not_connected");
        tabs.Items.Add(objects);
        Panes.Workspace.Content = tabs;
        Panes.Inspector.Content = LabelFor("objects_page.empty_title");

        CommandBindings.Add(new CommandBinding(newConnection,
            (_, _) => RunConnectionAction(() => EditAsync(null)),
            (_, e) => e.CanExecute = !editing && !closing && !offline));
        InputBindings.Add(new KeyBinding(newConnection, Key.N, ModifierKeys.Control));
        var menu = new MenuItem { Command = newConnection, InputGestureText = "Ctrl+N" };
        menu.SetResourceReference(HeaderedItemsControl.HeaderProperty, "shell.menu.new_connection");
        FileMenu.Items.Insert(0, menu);
        var connectButton = ActionButton("shell.toolbar.connect", "shell.menu.new_connection");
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
        RunConnectionAction(ReloadAsync);
    }

    private void RunConnectionAction(Func<Task> action)
    {
        if (closing || editing || offline) return;
        editing = true;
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
                connections.IsEnabled = true;
                CommandManager.InvalidateRequerySuggested();
            }
        }
    }

    private async Task ReloadAsync()
    {
        var snapshot = await service!.ProfilesAsync(Token);
        if (closing) return;
        foreach (var old in profiles.Values.ToArray())
        {
            if (active.ContainsKey(old.Id)) continue;
            if (snapshot.All(p => p.Id != old.Id)) RemoveProfile(old);
        }
        foreach (var profile in snapshot)
            if (!active.ContainsKey(profile.Id)) AddProfile(profile);
    }

    private void RemoveProfile(ProfileInfo profile)
    {
        if (pages.Navigation?.Target.ProfileId == profile.Id) pages.Navigation = null;
        profiles.Remove(profile.Id);
        UpdateChoices();
        if (nodes.Remove(profile.Id, out var item)) connections.Items.Remove(item);
    }

    private void AddProfile(ProfileInfo profile)
    {
        if (nodes.ContainsKey(profile.Id)) RemoveProfile(profile);
        profiles[profile.Id] = profile;
        var header = new StackPanel { Orientation = Orientation.Horizontal };
        var image = new ContentControl();
        image.SetResourceReference(ContentProperty, profile.Fields.Driver == "sqlite" ?
            "tree.connection.local" : "tree.connection");
        image.SetResourceReference(MarginProperty, "gap_sm_end");
        header.Children.Add(image);
        header.Children.Add(new TextBlock { Text = profile.Name });
        var item = new TreeViewItem { Header = header, Tag = profile };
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
            if (e.OriginalSource != item) return;
            if (active.TryGetValue(profile.Id, out var connection)) Activate(connection);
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
        await CreateBrowserAsync(connected);
    }

    private async Task DisconnectAsync(WorkspaceConnection connection)
    {
        active.Remove(connection.Profile.Id);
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

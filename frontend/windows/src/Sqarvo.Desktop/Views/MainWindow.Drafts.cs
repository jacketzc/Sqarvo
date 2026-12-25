using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using Sqarvo.Core.Editor;
using Sqarvo.Core.Workspace;
using Sqarvo.Desktop.Controls.Editor;
using Sqarvo.Infrastructure.Rpc;

namespace Sqarvo.Desktop.Views;

public partial class MainWindow
{
    private readonly TabWorkspace pages = new();
    private readonly HashSet<Task> retiring = [];
    private readonly Dictionary<WorkspaceTab, Draft> drafts = [];

    private sealed class Draft(WorkspaceTab model, ISqlEditor buffer, TabItem tab, TextBlock status,
        TextBlock targetHint, Button choose, TextBlock title)
    {
        internal WorkspaceTab Model => model;
        internal ISqlEditor Buffer => buffer;
        internal TextBlock Title => title;
        internal TabItem Tab => tab;
        internal TextBlock Status => status;
        internal TextBlock TargetHint => targetHint;
        internal Button Choose => choose;
        internal WorkspaceConnection? Session;
        internal Task Transition = Task.CompletedTask;
        internal bool Dirty => buffer.Position.Version != 0 && buffer.Capture().Raw.Length != 0;
    }

    public static RoutedUICommand NewQuery { get; } = new();

    // TabItem has no IsPressed property. Leave capture, selection and focus to WPF.
    private Border? pressedTabFace;

    private void PressTab(object sender, MouseButtonEventArgs e)
    {
        CancelTabPress();
        pressedTabFace = (Border)sender;
        pressedTabFace.IsEnabledChanged += TabEnabledChanged;
        pressedTabFace.Tag = "Pressed";
    }

    private void ReleaseTab(object sender, RoutedEventArgs e)
    {
        if (sender == pressedTabFace) CancelTabPress();
    }

    private void TabEnabledChanged(object sender, DependencyPropertyChangedEventArgs e) => CancelTabPress();

    private void CancelTabPress()
    {
        if (pressedTabFace is not { } face) return;
        pressedTabFace = null;
        face.IsEnabledChanged -= TabEnabledChanged;
        face.ClearValue(TagProperty);
    }

    private ContextMenu BuildTabList()
    {
        var menu = new ContextMenu();
        foreach (TabItem tab in tabs.Items)
        {
            var entry = new MenuItem { Header = AutomationProperties.GetName(tab), IsChecked = tab.IsSelected };
            entry.Click += (_, _) =>
            {
                if (!tabs.Items.Contains(tab)) return;
                tabs.SelectedItem = tab;
                tab.Focus();
            };
            menu.Items.Add(entry);
        }
        return menu;
    }

    private void ShowTabList(object sender, RoutedEventArgs e)
    {
        var menu = BuildTabList();
        menu.PlacementTarget = (Button)sender;
        menu.Placement = System.Windows.Controls.Primitives.PlacementMode.Bottom;
        menu.IsOpen = true;
    }

    private void SetupDrafts()
    {
        pages.Online(Guid.NewGuid());
        Deactivated += (_, _) => CancelTabPress();
        PreviewKeyDown += (_, e) => { if (e.Key == Key.Escape) CancelTabPress(); };
        tabs.SetResourceReference(ItemsControl.ItemContainerStyleProperty, "WorkspaceTab");
        objects.Tag = pages.Objects;
        // Disconnect can replace the empty page after the selection notification.
        var content = System.ComponentModel.DependencyPropertyDescriptor.FromProperty(
            ContentControl.ContentProperty, typeof(TabItem));
        void PageChanged(object? sender, EventArgs e)
        {
            if (closing || objects.Content is not TextBlock) return;
            emptyPageKey = offline ? "shell.error_disconnected_title" :
                pages.Navigation == null ? "shell.title_not_connected" : "objects_page.empty_body_startup";
            UpdateToolbar();
        }
        content.AddValueChanged(objects, PageChanged);
        Closed += (_, _) => content.RemoveValueChanged(objects, PageChanged);
        tabs.SelectionChanged += (_, e) =>
        {
            if (e.OriginalSource != tabs || tabs.SelectedItem is not TabItem { Tag: WorkspaceTab page }) return;
            pages.Activate(page);
            if (drafts.TryGetValue(page, out var activeDraft)) RefreshDraft(activeDraft);
            ((TabItem)tabs.SelectedItem).BringIntoView();
            UpdateToolbar();
            if (selected != null && browsers.TryGetValue(selected, out var host))
            {
                if (page == pages.Objects) host.ShowSelection();
                else host.Inspector.Select(null);
            }
        };
        Panes.Arranged += (_, _) =>
        {
            if (selected != null && browsers.TryGetValue(selected, out var host))
                host.Inspector.SetVisible(Panes.InspectorVisible);
        };
        var create = NewQuery;
        CommandBindings.Add(new CommandBinding(create, (_, _) => AddDraft(), (_, e) => e.CanExecute = !closing && !editing && !offline));
        InputBindings.Add(new KeyBinding(create, Key.T, ModifierKeys.Control));
        var button = ToolbarAction("new_query", "action.new_query");
        button.SetResourceReference(MarginProperty, "gap_xl_end");
        queryAction = button;
        button.Command = create;
        Commands.Items.Add(button);
        var menu = new MenuItem { Command = create, InputGestureText = "Ctrl+T" };
        queryMenu = menu;
        tabs.ApplyTemplate();
        tabs.Loaded += (_, _) => UpdateToolbar();
        menu.SetResourceReference(HeaderedItemsControl.HeaderProperty, "shell.menu.new_tab");
        FileMenu.Items.Insert(1, menu);
        ViewMenu.Items.Insert(0, ClearSelectionItem());
        var close = new RoutedUICommand();
        CommandBindings.Add(new CommandBinding(close, async (_, _) =>
        {
            if (drafts.TryGetValue(pages.Active, out var draft)) await RetireDraftAsync(draft);
        }, (_, e) => e.CanExecute = !closing && drafts.ContainsKey(pages.Active)));
        InputBindings.Add(new KeyBinding(close, Key.W, ModifierKeys.Control));
    }

    private MenuItem ClearSelectionItem()
    {
        var clear = new MenuItem();
        clear.SetResourceReference(HeaderedItemsControl.HeaderProperty, "shell.menu.clear_selection");
        clear.SetResourceReference(AutomationProperties.NameProperty, "shell.menu.clear_selection");
        clear.Click += (_, _) =>
        {
            foreach (var node in nodes.Values) node.IsSelected = false;
            NavigationBrowser()?.ClearTreeSelection();
            pages.Navigation = null;
            UpdateToolbar();
        };
        return clear;
    }

    private string Caption(WorkspaceTab model) => Text("tabs.title_query").Replace("{n}", model.QueryNumber.ToString());

    private void RefreshDraft(Draft draft)
    {
        draft.Title.Text = Caption(draft.Model);
        AutomationProperties.SetName(draft.Tab, draft.Title.Text);
        if (draft.Session is { } activeSession && draft.Model.Lease?.Phase == LeasePhase.Connected)
            draft.Status.Text = TargetText(ProfileScope(activeSession.Profile),
                profile: activeSession.Profile).ReplaceLineEndings(" ");
    }

    private void AddDraft() => RequestDraft(TargetConfirmation("shell.toolbar_new_query"));

    private void RequestDraft(Func<string, bool> confirm)
    {
        var captured = CaptureToolbarTargets();
        if (!CheckTarget(captured, confirm)) return;
        if (pages.NewQuery(captured.Command) != CommandStatus.Allowed)
        {
            connectionMessage.Text = Text("shell.target_unavailable").Replace("{target}", Text("object_tree.connections"));
            return;
        }
        var page = pages.Active;
        var tab = new TabItem { Tag = page };
        AutomationProperties.SetAutomationId(tab, $"query.{page.QueryNumber}");
        var header = new StackPanel { Orientation = Orientation.Horizontal };
        var title = new TextBlock { VerticalAlignment = VerticalAlignment.Center };
        var icon = new ContentControl { Focusable = false };
        icon.SetResourceReference(ContentProperty, "tab.query");
        icon.SetResourceReference(MarginProperty, "gap_sm_end");
        header.Children.Add(icon);
        header.Children.Add(title);
        var close = ActionButton("tabs.tab_close", "tabs.tab_close", "action.close_tab");
        // Use WorkspaceIcon's hit target inside the tab, without the toolbar height override.
        close.ClearValue(HeightProperty);
        close.SetResourceReference(MinHeightProperty, "min_target");
        close.SetBinding(ForegroundProperty, new System.Windows.Data.Binding(nameof(Foreground)) { Source = tab });
        close.SetResourceReference(MarginProperty, "gap_xs_horizontal");
        header.Children.Add(close);
        tab.Header = header;
        var content = new DockPanel();
        var bar = new DockPanel();
        var choose = ActionButton("query.choose", "tabs.query_choose_connection");
        DockPanel.SetDock(choose, Dock.Left);
        bar.Children.Add(choose);
        var status = LabelFor("tabs.query_unbound");
        status.SetResourceReference(ForegroundProperty, "workspace.body");
        status.TextWrapping = TextWrapping.NoWrap;
        status.TextTrimming = TextTrimming.CharacterEllipsis;
        status.SetBinding(ToolTipProperty, new System.Windows.Data.Binding(nameof(TextBlock.Text)) { Source = status });
        AutomationProperties.SetAutomationId(status, "query.unbound");
        var targetHint = new TextBlock { VerticalAlignment = VerticalAlignment.Center,
            TextTrimming = TextTrimming.CharacterEllipsis, Visibility = Visibility.Collapsed };
        targetHint.SetResourceReference(ForegroundProperty, "workspace.secondary");
        bar.Children.Add(new System.Windows.Controls.Primitives.UniformGrid
        {
            Rows = 1, Children = { status, targetHint }
        });
        DockPanel.SetDock(bar, Dock.Top);
        content.Children.Add(bar);
        var editor = new SqlEditor(SqlEditorMode.Query, Text("tabs.query_editor_a11y"));
        editor.TextChanged += (_, _) =>
        {
            bool dirty = editor.HasText;
            icon.SetResourceReference(ContentProperty, dirty ? "tab.unsaved" : "tab.query");
            if (dirty) icon.SetResourceReference(StyleProperty, "DirtyTabIcon");
            else icon.ClearValue(StyleProperty);
            if (dirty) tab.SetResourceReference(AutomationProperties.ItemStatusProperty, "tabs.tab_unsaved");
            else tab.ClearValue(AutomationProperties.ItemStatusProperty);
        };
        content.Children.Add(editor.View);
        tab.Content = content;
        var draft = new Draft(page, editor, tab, status, targetHint, choose, title);
        RefreshDraft(draft);
        drafts.Add(page, draft);
        close.Click += async (_, _) => await RetireDraftAsync(draft);
        choose.Click += (_, _) => ChooseTarget(draft);
        tabs.Items.Add(tab);
        tabs.SelectedItem = tab;
        UpdateChoices();
        if (page.Lease is { } lease) draft.Transition = EstablishAsync(draft, lease);
        Dispatcher.InvokeAsync(() => { if (!closing && pages.Active == page) editor.View.Focus(); });
    }

    private void UpdateChoices()
    {
        foreach (var draft in drafts.Values)
        {
            draft.Choose.IsEnabled = !offline && profiles.Count > 0 && draft.Transition.IsCompleted;
            draft.Choose.SetResourceReference(ToolTipProperty,
                profiles.Count == 0 ? "shell.menu.new_connection" : "tabs.query_choose_connection");
            ToolTipService.SetShowOnDisabled(draft.Choose, true);
        }
    }

    private void ChooseTarget(Draft draft)
    {
        var menu = new ContextMenu { PlacementTarget = draft.Choose };
        foreach (var profile in profiles.Values)
        {
            var choice = new MenuItem { Header = profile.Name, IsChecked = draft.Session?.Profile.Id == profile.Id };
            choice.Click += (_, _) =>
            {
                if (!draft.Transition.IsCompleted || closing || editing || offline || !profiles.TryGetValue(profile.Id, out var current) || current != profile) return;
                var tab = draft.Model;
                var result = tab.Target?.ProfileId == profile.Id && tab.Session == null
                    ? pages.Reconnect(tab) : pages.Bind(tab, Target(profile));
                if (result == CommandStatus.SameConnection) return;
                if (result != CommandStatus.Allowed || tab.Lease == null)
                {
                    draft.Status.Text = Text("shell.target_unavailable").Replace("{target}", profile.Name);
                    return;
                }
                draft.Transition = EstablishAsync(draft, tab.Lease);
            };
            menu.Items.Add(choice);
        }
        menu.IsOpen = true;
    }

    private async Task EstablishAsync(Draft draft, SessionLease lease)
    {
        UpdateToolbar();
        draft.Choose.IsEnabled = false;
        draft.Status.SetResourceReference(TextBlock.TextProperty, "shell.title_connecting");
        AutomationProperties.SetAutomationId(draft.Status, "query.binding");
        try
        {
            if (lease.Phase == LeasePhase.Releasing)
            {
                await ReleaseAsync(draft, lease);
                if (draft.Model.Lease is not { Phase: LeasePhase.Connecting } next) return;
                lease = next;
            }
            if (!profiles.TryGetValue(lease.Requested.ProfileId, out var profile) ||
                profile.Revision != lease.Requested.Revision)
            {
                pages.ConnectionFailed(lease);
                draft.Status.Text = Text("dialogs.profile_revision_conflict");
                return;
            }
            using var stop = CancellationTokenSource.CreateLinkedTokenSource(Token, lease.Cancellation);
            var session = await service!.ConnectAsync(profile, stop.Token);
            var id = new SessionIdentity(session.ConnectionId, session.SessionId);
            if (!pages.Connected(lease, id, Target(profile)))
            {
                if (lease.Identity == id)
                {
                    await session.DisposeAsync();
                    pages.ConfirmReleased(lease);
                }
                draft.Status.SetResourceReference(TextBlock.TextProperty, "shell.title_connect_failed");
                return;
            }
            draft.Session = session;
            AutomationProperties.SetAutomationId(draft.Status, "query.bound");
            RefreshDraft(draft);
        }
        catch (Exception error)
        {
            var code = WorkspaceService.FailureCode(error);
            if (code == "connection.outcome_unknown") pages.ConnectionUncertain(lease);
            else pages.ConnectionFailed(lease);
            draft.Status.Text = Text("shell.title_connect_failed") + " · " + code;
        }
        finally
        {
            draft.Choose.IsEnabled = !closing && !offline && profiles.Count > 0;
            UpdateToolbar();
        }
    }

    private async Task ReleaseAsync(Draft draft, SessionLease lease)
    {
        if (draft.Session is not { } session) return;
        draft.Session = null;
        UpdateToolbar();
        await session.DisposeAsync();
        pages.ConfirmReleased(lease);
    }

    private async Task RetireDraftAsync(Draft draft)
    {
        var task = CloseDraftAsync(draft);
        retiring.Add(task);
        try { await task; }
        finally { retiring.Remove(task); }
    }

    private async Task CloseDraftAsync(Draft draft)
    {
        if (closing || !drafts.ContainsKey(draft.Model)) return;
        var page = draft.Model;
        page.Guards = draft.Dirty ? page.Guards | TabGuard.Sql : page.Guards & ~TabGuard.Sql;
        var result = pages.RequestClose(page);
        if (result == CommandStatus.Protected && page.Prompt != null)
        {
            var confirm = MessageBox.Show(this, Text("tabs.close_sql_draft"), Text("tabs.close_title"),
                MessageBoxButton.YesNo, MessageBoxImage.Warning, MessageBoxResult.No);
            if (!pages.ResolveClose(page.Prompt, confirm == MessageBoxResult.Yes)) return;
        }
        else if (result != CommandStatus.Allowed) return;
        var restore = drafts.TryGetValue(pages.Active, out var next) ? next.Tab : objects;
        drafts.Remove(page);
        tabs.Items.Remove(draft.Tab);
        tabs.SelectedItem = restore;
        draft.Buffer.Dispose();
        await draft.Transition;
        if (page.Lease != null)
        {
            try { await ReleaseAsync(draft, page.Lease); }
            catch (Exception) { connectionMessage.Text = Text("object_tree.disconnect_timeout"); }
        }
    }

    private bool AllowExit()
    {
        var dirty = drafts.Values.Where(d => d.Dirty).Select(d => Caption(d.Model)).ToArray();
        return dirty.Length == 0 || MessageBox.Show(this,
            Text("dialogs.close_guard_sql").Replace("{titles}", string.Join(", ", dirty)),
            Text("dialogs.close_guard_heading"), MessageBoxButton.YesNo, MessageBoxImage.Warning,
            MessageBoxResult.No) == MessageBoxResult.Yes;
    }

    private async Task DrainDraftsAsync()
    {
        await Task.WhenAll(retiring.ToArray());
        foreach (var draft in drafts.Values)
        {
            await draft.Transition;
            if (draft.Model.Lease is { } lease)
            {
                pages.Disconnect(lease);
                try { await ReleaseAsync(draft, lease); }
                catch (Exception) { System.Diagnostics.Trace.TraceWarning("Draft release unconfirmed."); }
            }
            draft.Buffer.Dispose();
        }
    }
}

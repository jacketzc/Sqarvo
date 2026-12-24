using System.Collections.ObjectModel;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using Sqarvo.Infrastructure.Metadata;

namespace Sqarvo.Desktop.Browser;

/// <summary>Dispatcher-bound browser for one physical session. The caller owns the reader and both hosts.</summary>
public sealed partial class BrowserView : IDisposable
{
    private readonly MetadataReader reader;
    private readonly string driver;
    private readonly ObjectsPanel panel = new();
    private readonly TreeView tree = new();
    private readonly TextBox search = new();
    private readonly Button reload = new();
    private ObservableCollection<ObjectRow> visible = [];
    private BrowserPage? objects;
    private Scope? current;
    private MetadataObject? selection;
    private bool projecting;
    private bool disposed;

    public FrameworkElement Navigation { get; }
    public FrameworkElement Objects => panel;
    public event Action<MetadataObject?>? SelectionChanged;
    public event Action? ScopeActivated;
    public event Action<MetadataObject>? OpenRequested;

    /// <summary>Toolbar categories follow the current Objects namespace, independent of previews.</summary>
    public IEnumerable<MetadataKind> AvailableKinds => current == null ? [] : Groups();
    public MetadataKind? ActiveKind => current?.Kind;
    internal MetadataObject? ObjectsNamespace => current?.Parent;
    internal bool SessionUnavailable { get; private set; }
    internal event Action? SessionAvailabilityChanged;
    internal MetadataObject? NavigationReference => (tree.SelectedItem as TreeViewItem)?.Tag switch
    {
        Scope group => group.Parent,
        MetadataObject item => item,
        _ => null
    };
    public event Action? KindChanged;

    public Task ActivateKindAsync(MetadataKind kind)
    {
        tree.Dispatcher.VerifyAccess();
        if (current == null || !AvailableKinds.Contains(kind)) return Task.CompletedTask;
        // The toolbar changes Objects only. Keep tree selection, expansion and keyboard focus.
        return ActivateScopeAsync(current with { Kind = kind });
    }

    private Task ActivateScopeAsync(Scope? scope)
    {
        if (disposed || scope == null) return Task.CompletedTask;
        ScopeActivated?.Invoke();
        return BrowseAsync(scope);
    }

    public BrowserView(MetadataReader reader, string driverId)
    {
        ArgumentNullException.ThrowIfNull(reader);
        ArgumentException.ThrowIfNullOrWhiteSpace(driverId);
        this.reader = reader;
        driver = driverId.ToLowerInvariant();
        Navigation = BuildNavigation();
        panel.Rows.ItemsSource = visible;
        panel.Refresh.Click += async (_, _) => await ReadObjectsAsync();
        panel.More.Click += async (_, _) => await ReadObjectsAsync(more: true);
        panel.Retry.Click += async (_, _) => await ReadObjectsAsync(more: true);
        panel.Filter.TextChanged += (_, _) => { if (!projecting) Project(); };
        panel.Rows.SelectionChanged += (_, _) => { if (!projecting) Select(SelectedRow?.Target); };
        panel.Rows.PreviewMouseRightButtonDown += (_, e) =>
        {
            if (HitRow(e) is { IsSelected: false } row)
            {
                panel.Rows.SelectedItem = row.Item;
                row.Focus();
            }
        };
        panel.Rows.PreviewMouseDoubleClick += (_, e) =>
        {
            if (e.ChangedButton == MouseButton.Left && HitRow(e)?.Item is ObjectRow row && row == SelectedRow)
            {
                e.Handled = true;
                Open(row.Target);
            }
        };
        panel.Rows.ContextMenu = Menu(() => SelectedRow?.Target, () => ReadObjectsAsync());
        panel.Rows.ContextMenuOpening += (_, e) =>
        {
            if (e.CursorLeft >= 0 && ItemsControl.ContainerFromElement(panel.Rows,
                e.OriginalSource as DependencyObject) is not DataGridRow) e.Handled = true;
        };
        panel.PreviewKeyDown += Keys;
        Navigation.PreviewKeyDown += Keys;
        panel.LanguageChanged += () =>
        {
            if (disposed) return;
            Project();
            UpdateTreeLanguage(tree);
        };
        ShowStatus();
    }

    private sealed record Scope(MetadataObject Parent, MetadataKind Kind)
    {
        public NodeQuery Query(bool properties) => new(Parent, Kinds: Kind == MetadataKind.View
            ? [MetadataKind.View, MetadataKind.MaterializedView] : [Kind], IncludeListMetadata: properties);
    }

    private BrowserPage Page(NodeQuery query) =>
        new(query, (request, ct) => Task.Run(() => reader.ListNodesAsync(request, ct), ct),
            query.IncludeListMetadata ? null : () => 10_000 - levels.Values.Sum(level => level.Nodes.Count));

    private ObjectRow? SelectedRow => panel.Rows.SelectedItems.Count == 1
        ? panel.Rows.SelectedItem as ObjectRow : null;

    private DataGridRow? HitRow(MouseEventArgs e) =>
        ItemsControl.ContainerFromElement(panel.Rows, e.OriginalSource as DependencyObject) as DataGridRow;

    private void Select(MetadataObject? item)
    {
        if (disposed || selection == item) return;
        selection = item;
        SelectionChanged?.Invoke(item);
    }

    private static string? Command(MetadataKind kind) => kind switch
    {
        // Selection drives Inspector. The default data-page command is gated on W3.5.
        MetadataKind.Table or MetadataKind.View => null,
        MetadataKind.Function or MetadataKind.Procedure or MetadataKind.Trigger or MetadataKind.MaterializedView
            => "object_tree.ctx_menu_view_ddl",
        _ => null
    };

    private void Open(MetadataObject? item)
    {
        if (disposed || item == null || Command(item.Kind) == null) return;
        Select(item);
        if (!disposed && selection == item) OpenRequested?.Invoke(item);
    }

    private ContextMenu Menu(Func<MetadataObject?> target, Func<Task> refresh)
    {
        var menu = new ContextMenu();
        menu.SetResourceReference(AutomationProperties.NameProperty, "objects_page.row_menu");
        menu.Opened += (_, _) =>
        {
            menu.Items.Clear();
            if (disposed) return;
            var item = target();
            if (item != null && Command(item.Kind) is { } command)
            {
                var open = new MenuItem();
                open.SetResourceReference(HeaderedItemsControl.HeaderProperty, command);
                open.Click += (_, _) => { if (item == target()) Open(item); };
                menu.Items.Add(open);
            }
            var update = new MenuItem();
            update.SetResourceReference(HeaderedItemsControl.HeaderProperty, "object_tree.ctx_menu_refresh_objects");
            update.SetResourceReference(MenuItem.IconProperty, "action.refresh");
            update.Click += async (_, _) => { if (!disposed) await refresh(); };
            menu.Items.Add(update);
        };
        return menu;
    }

    private async void Keys(object sender, KeyEventArgs e)
    {
        if (disposed) return;
        if (e.Key == Key.F && Keyboard.Modifiers is ModifierKeys.Control or (ModifierKeys.Control | ModifierKeys.Shift))
        {
            var box = Keyboard.Modifiers.HasFlag(ModifierKeys.Shift) ? panel.Filter : search;
            box.Focus();
            box.SelectAll();
            e.Handled = true;
        }
        if (Keyboard.Modifiers != ModifierKeys.None) return;
        if (e.Key == Key.F5)
        {
            e.Handled = true;
            if (sender == panel) await ReadObjectsAsync();
            else await RefreshTreeAsync();
        }
        else if (e.Key == Key.Down && panel.Filter.IsKeyboardFocusWithin && panel.Rows.Items.Count != 0)
        {
            panel.Rows.SelectedIndex = 0;
            panel.Rows.CurrentCell = new(panel.Rows.Items[0], panel.Rows.Columns[1]);
            panel.Rows.Focus();
            e.Handled = true;
        }
        else if (e.Key == Key.Enter && panel.Rows.IsKeyboardFocusWithin &&
            (e.OriginalSource == panel.Rows || ItemsControl.ContainerFromElement(panel.Rows,
                e.OriginalSource as DependencyObject) is DataGridRow))
        {
            e.Handled = true;
            if (!e.IsRepeat) Open(SelectedRow?.Target);
        }
        else if (e.Key == Key.Enter && tree.IsKeyboardFocusWithin && tree.SelectedItem is TreeViewItem item
            && item.IsVisible && item.IsKeyboardFocused && item.Tag != null)
        {
            e.Handled = true;
            if (e.IsRepeat) return;
            if (item.Tag is MetadataObject target && Command(target.Kind) != null) Open(target);
            else await ActivateScopeAsync(item);
        }
    }

    private Task BrowseAsync(Scope? scope, CancellationToken ct = default)
    {
        if (disposed || current == scope) return Task.CompletedTask;
        objects?.Dispose();
        current = scope;
        objects = scope == null ? null : Page(scope.Query(true));
        projecting = true;
        try
        {
            panel.Filter.Clear();
            visible = [];
            panel.Rows.ItemsSource = visible;
        }
        finally { projecting = false; }
        Select(null);
        KindChanged?.Invoke();
        if (objects == null) ShowStatus();
        return ReadObjectsAsync(ct: ct);
    }

    private async Task ReadObjectsAsync(bool more = false, CancellationToken ct = default)
    {
        if (disposed || objects is not { } page) return;
        var before = page.Nodes.Count;
        var request = more ? page.ContinueAsync() : page.RefreshAsync(ct);
        ShowStatus();
        if (!await request || disposed || objects != page) return;
        ReportSessionAvailability(page);
        if (page.Error != null) ShowStatus();
        else if (page.Appended)
        {
            // Append in service order without resetting the scroll position or the current cell.
            foreach (var node in page.Nodes.Skip(before))
                if (node.Reference.Name.Contains(panel.Filter.Text, StringComparison.OrdinalIgnoreCase))
                    visible.Add(ToRow(node.Reference, visible.Count + 1));
            ShowStatus();
        }
        else Project();
    }

    private void ReportSessionAvailability(BrowserPage page)
    {
        if (page.Error is not (null or "session.not_found")) return;
        bool unavailable = page.Error != null;
        if (SessionUnavailable == unavailable) return;
        SessionUnavailable = unavailable;
        SessionAvailabilityChanged?.Invoke();
    }

    private ObjectRow ToRow(MetadataObject target, int number) =>
        new(number, target, KindLabel(target.Kind), Hint(target));

    private void Project()
    {
        if (disposed) return;
        var grid = panel.Rows;
        var selected = grid.SelectedItems.Cast<ObjectRow>().Select(row => row.Target).ToHashSet();
        projecting = true;
        try
        {
            visible = new((objects?.Match(panel.Filter.Text) ?? [])
                .Select((node, index) => ToRow(node.Reference, index + 1)));
            grid.ItemsSource = visible;
            foreach (var row in visible)
                if (selected.Contains(row.Target)) grid.SelectedItems.Add(row);
        }
        finally { projecting = false; }
        ShowStatus();
        if (selected.Count != 0 && (selection == null || selected.Contains(selection))) Select(SelectedRow?.Target);
    }

    private void ShowStatus()
    {
        var page = objects;
        panel.Operations.Visibility = page == null ? Visibility.Collapsed : Visibility.Visible;
        panel.Refresh.IsEnabled = panel.Filter.IsEnabled = page != null;
        ContextMenuService.SetIsEnabled(panel.Rows, page != null);
        panel.Scope.Text = current is { } scope ? $"{Path(scope.Parent)}  /  {Text(GroupKey(scope.Kind))}" : "";
        var count = panel.Rows.Items.Count;
        var total = page?.Nodes.Count ?? 0;
        var summary = page == null ? "" : Text("objects_page.status_total")
            .Replace("{matched}", count.ToString()).Replace("{total}", total.ToString())
            .Replace("{more_note}", page.HasMore ? Text("objects_page.status_more_note") : "");
        panel.Status.Text = page == null ? "" : $"{summary}  {Notice(page)}".TrimEnd();
        panel.Retry.Visibility = page?.Error != null ? Visibility.Visible : Visibility.Collapsed;
        panel.More.Visibility = page is { HasMore: true, Error: null } ? Visibility.Visible : Visibility.Collapsed;
        panel.More.IsEnabled = page?.Loading == false;
        panel.Empty.Visibility = count == 0 && page is not { Loading: true } && page?.Error == null
            ? Visibility.Visible : Visibility.Collapsed;
        panel.Empty.SetResourceReference(TextBlock.TextProperty, page == null ? "objects_page.empty_body" :
            total == 0 ? "objects_page.status_empty" : "objects_page.no_matches");
    }

    private string Notice(BrowserPage page) => page.Error switch
    {
        "cancelled" => Text("tabs.results_ph_cancelled_title"),
        "session.not_found" => Text("shell.title_disconnected"),
        "metadata.permission_denied" => Text("object_tree.state_no_permission_title"),
        "capability.unsupported" => Text("object_tree.note_group_unavailable"),
        { } code => $"{Text("tabs.results_read_failed")} ({code})",
        null when page.Loading => Text("objects_page.status_loading"),
        null when page.Limited => Text("tabs.results_read_limited"),
        _ => ""
    };

    private string Text(string key) => panel.TryFindResource(key) as string ?? key;

    private static string Path(MetadataObject item) => string.Join(" / ",
        new[] { item.Kind == MetadataKind.Catalog ? "" : item.Catalog, item.Schema, item.Name }
            .Where(s => s.Length != 0));

    private string Hint(MetadataObject item)
    {
        var action = Command(item.Kind);
        var text = Text(action == null ? "objects_page.tooltip_row" : "objects_page.tooltip_open_row")
            .Replace("{kind}", KindLabel(item.Kind)).Replace("{name}", Path(item));
        return action == null ? text : $"{text} · Enter · {Text(action)}";
    }

    private string KindLabel(MetadataKind kind) => Text("object_tree.kind_" +
        (kind == MetadataKind.MaterializedView ? "materialized_view" : kind.ToString().ToLowerInvariant()));

    internal static string Icon(MetadataKind kind) => kind switch
    {
        MetadataKind.MaterializedView => "object.view",
        MetadataKind.Procedure => "object.function",
        _ => "object." + kind.ToString().ToLowerInvariant()
    };

    public void Dispose()
    {
        if (disposed) return;
        tree.Dispatcher.VerifyAccess();
        disposed = true;
        objects?.Dispose();
        ReleaseTree(tree);
        Navigation.IsEnabled = panel.IsEnabled = false;
        if (current != null)
        {
            current = null;
            KindChanged?.Invoke();
        }
        KindChanged = null;
        SessionAvailabilityChanged = null;
        SelectionChanged = null;
        ScopeActivated = null;
        OpenRequested = null;
    }
}

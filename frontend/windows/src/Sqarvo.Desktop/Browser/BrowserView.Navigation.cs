using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Data;
using System.Windows.Input;
using Sqarvo.Infrastructure.Metadata;

namespace Sqarvo.Desktop.Browser;

/// <summary>Reserve one density-specific indent per ancestor without narrowing the row background.</summary>
internal sealed class TreeIndent : FrameworkElement
{
    public static readonly DependencyProperty StepProperty = DependencyProperty.Register(
        nameof(Step), typeof(double), typeof(TreeIndent),
        new FrameworkPropertyMetadata(0d, FrameworkPropertyMetadataOptions.AffectsMeasure));

    public double Step
    {
        get => (double)GetValue(StepProperty);
        set => SetValue(StepProperty, value);
    }

    protected override Size MeasureOverride(Size availableSize)
    {
        var width = 0d;
        var item = TemplatedParent;
        while (item != null && ItemsControl.ItemsControlFromItemContainer(item) is TreeViewItem parent)
        {
            width += Step;
            item = parent;
        }
        return new Size(width, 0);
    }
}

public sealed partial class BrowserView
{
    private readonly Dictionary<ItemsControl, BrowserPage> levels = [];
    private readonly Dictionary<ItemsControl, TreeViewItem[]> filteredLevels = [];
    private long connectionRefresh;
    private bool replacing;
    private bool pressingHeader;
    private bool collapsing;
    // A metadata reference or a group scope, never a container or its display name.
    private object? navigationTag;
    internal bool NavigationUnavailable { get; private set; }
    private bool WithSchemas => driver is "postgresql" or "sqlserver";

    internal event Action? GroupCountsChanged;

    // Cached selection remains per session. Only the active session owns the
    // current-row marker when multiple trees are mounted in the search results.
    private bool navigationCurrent = true;

    internal void SetNavigationCurrent(bool current)
    {
        navigationCurrent = current;
        ApplyCurrentMarker();
    }

    private void ApplyCurrentMarker()
    {
        if (tree.SelectedItem is not NavigationItem row) return;
        if (navigationCurrent) row.ClearValue(NavigationRow.IsCurrentProperty);
        else NavigationRow.SetIsCurrent(row, false);
    }

    // Mirror TreePanel::group_counts. Only loaded tree groups are evidence, never
    // filtered Objects rows, unopened groups or a same-named catalog in another session.
    internal (int? Tables, int? Views, bool Complete) GroupCounts(MetadataObject parent)
    {
        int? tables = null, views = null;
        bool complete = true;
        foreach (var (owner, page) in levels)
        {
            if (owner is not TreeViewItem { Tag: Scope scope } || scope.Parent != parent ||
                scope.Kind is not (MetadataKind.Table or MetadataKind.View)) continue;
            bool done = page.Loaded && !page.Loading && page.Error == null && !page.HasMore && !page.Limited;
            int count = page.Nodes.Count;
            if (count == 0 && !done) continue;
            if (scope.Kind == MetadataKind.Table) tables = count;
            else views = count;
            complete &= done;
        }
        return (tables, views, complete && (tables.HasValue || views.HasValue));
    }

    private sealed class NavigationItem(BrowserView browser, TextBlock caption) : TreeViewItem
    {
        internal TextBlock Caption => caption;
        internal bool? ExpandedBeforeSearch { get; set; }
        internal bool CollapsedDuringSearch { get; set; }

        protected override void OnPropertyChanged(DependencyPropertyChangedEventArgs e)
        {
            if (e.Property == IsExpandedProperty)
                CollapsedDuringSearch = ExpandedBeforeSearch.HasValue && !(bool)e.NewValue;
            // WPF promotes the selected descendant to its parent during the IsExpanded
            // callback, before Collapsed is raised. Guard both that change and its reversal.
            if (e.Property != IsExpandedProperty || (bool)e.NewValue || browser.collapsing ||
                browser.tree.SelectedItem is not TreeViewItem selected || selected == this)
            {
                base.OnPropertyChanged(e);
                return;
            }
            browser.collapsing = true;
            try
            {
                base.OnPropertyChanged(e);
                // Off-screen descendants can be deselected before WPF promotes
                // the parent, leaving SelectedItem null in a virtualized branch.
                if (browser.tree.SelectedItem == this || browser.tree.SelectedItem == null)
                {
                    IsSelected = false;
                    selected.IsSelected = true;
                    browser.ApplyCurrentMarker();
                }
            }
            finally { browser.collapsing = false; }
        }
    }

    /// <summary>Collapse loaded branches without navigating or loading children.</summary>
    public void CollapseAll()
    {
        tree.Dispatcher.VerifyAccess();
        if (!disposed) Collapse(tree);

        static void Collapse(ItemsControl owner)
        {
            foreach (var branch in owner.Items.OfType<NavigationItem>())
            {
                if (!branch.HasItems || branch.Visibility != Visibility.Visible) continue;
                Collapse(branch);
                branch.IsExpanded = false;
            }
        }
    }

    private FrameworkElement BuildNavigation()
    {
        var root = new DockPanel();
        root.Resources.MergedDictionaries.Add(panel.Resources);
        root.SetResourceReference(TextBlock.FontFamilyProperty, "display.fontFamily");
        root.SetResourceReference(FrameworkElement.LanguageProperty, "display.language");
        root.SetResourceReference(TextBlock.ForegroundProperty, "workspace.body");
        AutomationProperties.SetAutomationId(root, "object_tree");
        if (localSearch != null)
        {
            // The standalone browser has no WorkspacePanels host to paint its sidebar.
            root.SetResourceReference(Panel.BackgroundProperty, "display.surface");
            localSearch.Mount(root);
            localSearch.Refresh.Click += async (_, _) => { if (!disposed) await LoadAsync(default); };
            localSearch.Box.TextChanged += (_, _) => FilterLoaded(localSearch.Box.Text.Trim(), false);
        }
        VirtualizingPanel.SetIsVirtualizing(tree, true);
        AutomationProperties.SetAutomationId(tree, "object_tree.tree");
        tree.SetResourceReference(AutomationProperties.NameProperty, "object_tree.tree_name");
        tree.SetResourceReference(Control.FontSizeProperty, "font_ui");
        tree.Background = System.Windows.Media.Brushes.Transparent;
        tree.BorderThickness = tree.Padding = default;
        ScrollViewer.SetHorizontalScrollBarVisibility(tree, ScrollBarVisibility.Disabled);
        tree.SelectedItemChanged += async (_, e) =>
        {
            if (collapsing) { e.Handled = true; return; }
            if (e.OldValue is NavigationItem previous) previous.ClearValue(NavigationRow.IsCurrentProperty);
            if (replacing) { e.Handled = true; return; }
            if (disposed) return;
            if (e.NewValue is not NavigationItem item)
            {
                if (e.NewValue != null) return;
                navigationTag = null;
                NavigationUnavailable = false;
                if (!previewFromGrid) Select(null);
                return;
            }
            navigationTag = item.Tag;
            NavigationUnavailable = false;
            if (pressingHeader) return;
            NavigationRequested?.Invoke();
            Select(item.Tag as MetadataObject);
            if (!Keyboard.IsKeyDown(Key.Up) && !Keyboard.IsKeyDown(Key.Down) &&
                !Keyboard.IsKeyDown(Key.Left) && !Keyboard.IsKeyDown(Key.Right) &&
                Mouse.LeftButton != MouseButtonState.Pressed && Mouse.RightButton != MouseButtonState.Pressed)
                await ActivateScopeAsync(item);
        };
        root.Children.Add(tree);
        return root;
    }

    private Task ActivateRowAsync(NavigationItem item)
    {
        if (disposed || replacing || tree.SelectedItem != item) return Task.CompletedTask;
        // Re-activating the current row does not raise SelectedItemChanged.
        NavigationRequested?.Invoke();
        Select(item.Tag as MetadataObject);
        return ActivateScopeAsync(item);
    }

    private Task ActivateScopeAsync(TreeViewItem item) => item.Tag switch
    {
        Scope group => ActivateScopeAsync(group),
        MetadataObject id when IsNamespace(id) => ActivateScopeAsync(new Scope(id, MetadataKind.Table)),
        // A database above the schema level has identity but no listable Objects namespace.
        MetadataObject { Kind: MetadataKind.Catalog } => ActivateScopeAsync(scope: null),
        _ => Task.CompletedTask
    };

    private bool IsNamespace(MetadataObject item) => item.Kind == MetadataKind.Schema ||
        (item.Kind == MetadataKind.Catalog && !WithSchemas);

    /// <summary>Read real catalogs. SQLite initially browses the returned main catalog, if present.</summary>
    public async Task LoadAsync(CancellationToken ct)
    {
        tree.Dispatcher.VerifyAccess();
        ObjectDisposedException.ThrowIf(disposed, this);
        if (!levels.ContainsKey(tree))
            levels.Add(tree, Page(new(driver == "sqlserver" ? null : reader.CatalogRoot)));
        // Reload only established levels, parents first. A newer root refresh
        // supersedes this queue. A newer per-level request wins over queued work.
        var children = levels.Where(pair => pair.Key != tree)
            .OrderBy(pair => pair.Key is TreeViewItem { Tag: Scope } ? 1 : 0)
            .Select(pair => (Owner: pair.Key, Page: pair.Value, pair.Value.Revision)).ToArray();
        var root = levels[tree];
        // Root pagination changes the page revision but does not supersede this
        // connection refresh, even if a later page fails while Objects is loading.
        var refresh = ++connectionRefresh;
        var firstPage = root.Revision + 1;
        await ReadLevelAsync(tree, false, ct);
        if (root.Revision == firstPage && root.Error != null) return;
        foreach (var child in children)
        {
            if (disposed || ct.IsCancellationRequested || refresh != connectionRefresh) return;
            if (levels.TryGetValue(child.Owner, out var active) && active == child.Page &&
                active.Revision == child.Revision)
                await ReadLevelAsync(child.Owner, false, ct);
        }
    }

    internal Task RefreshTreeAsync()
    {
        var item = tree.SelectedItem as TreeViewItem;
        if (item?.Tag is MetadataObject leaf && Command(leaf.Kind) != null)
            item = ItemsControl.ItemsControlFromItemContainer(item) as TreeViewItem;
        if (item?.Tag is Scope || item?.Tag is MetadataObject { Kind: MetadataKind.Catalog } && WithSchemas)
            return ExpandOrReload(item);
        return LoadAsync(default);
    }

    private async Task ReadLevelAsync(ItemsControl owner, bool more, CancellationToken ct = default)
    {
        if (disposed || !levels.TryGetValue(owner, out var page)) return;
        var previousObjects = objects;
        var previousRevision = objects?.Revision;
        var oldCount = page.Nodes.Count;
        var task = more ? page.ContinueAsync() : page.RefreshAsync(ct);
        ClearItemFilters();
        RenderNote(owner, page);
        if (term.Length != 0) ApplySearch();
        if (!await task || disposed || !levels.TryGetValue(owner, out var active) || active != page) return;
        // The user may have changed the projection while this request was pending.
        ClearItemFilters();
        if (page.Error != null)
        {
            RenderNote(owner, page);
            if (term.Length != 0) ApplySearch();
            return;
        }

        // A retry may replace the first page even if rows were retained after failure.
        var append = page.Appended;
        // Match existing namespaces by service identity, including the session.
        // Keeping their containers avoids triggering a wave of Expanded requests.
        Dictionary<MetadataObject, NavigationItem> retained = [];
        if (!append)
            foreach (var row in owner.Items.OfType<NavigationItem>())
                if (row.Tag is MetadataObject { Kind: MetadataKind.Catalog or MetadataKind.Schema } id)
                    retained.TryAdd(id, row);
        replacing = true;
        try
        {
            RemoveNote(owner);
            bool unchanged = !append && retained.Count == owner.Items.Count &&
                owner.Items.Cast<TreeViewItem>().Select(row => row.Tag).SequenceEqual(page.Nodes.Select(n => n.Reference));
            if (!append && !unchanged)
            {
                foreach (TreeViewItem child in owner.Items)
                {
                    if (child.Tag is MetadataObject id &&
                        retained.TryGetValue(id, out var kept) && kept == child) continue;
                    ReleaseTree(child);
                }
                owner.Items.Clear();
            }
            foreach (var node in page.Nodes.Skip(append ? oldCount : 0))
            {
                if (retained.Remove(node.Reference, out var kept))
                {
                    string name = string.IsNullOrEmpty(node.DisplayName) ? node.Reference.Name : node.DisplayName;
                    kept.Caption.Text = name;
                    AutomationProperties.SetName(kept, name);
                    if (!unchanged) owner.Items.Add(kept);
                }
                else owner.Items.Add(Node(node, owner));
            }
            foreach (var removed in retained.Values) ReleaseTree(removed);
            if (!append && !unchanged) RestoreNavigation();
            RenderNote(owner, page);
            ApplySearch();
        }
        finally { replacing = false; }

        if (append) return;
        // A Views page may contain materialized views as well as ordinary ones.
        if (!previewFromGrid && selection != null && page.Nodes.Any(node => node.Reference == selection))
            CommentChanged?.Invoke();
        if (owner != tree)
        {
            if (owner is TreeViewItem { Tag: MetadataObject { Kind: MetadataKind.Catalog } catalog } &&
                current?.Parent is { Kind: MetadataKind.Schema } schema && schema.Catalog == catalog.Name &&
                !LoadedRows(owner).Any(item => Equals(item.Tag, schema)))
                await BrowseAsync(null);
            return;
        }
        var previous = current;
        var catalogs = LoadedRows(tree).Where(x => x.Tag is MetadataObject).ToArray();
        var chosen = catalogs.FirstOrDefault(x => x.Tag is MetadataObject id && id == previous?.Parent)
            ?? (driver == "sqlite" && previous == null && !NavigationUnavailable
                ? catalogs.FirstOrDefault(x => x.Tag is MetadataObject { Name: "main" }) : null);
        if (previous?.Parent.Kind == MetadataKind.Schema)
            chosen = catalogs.SelectMany(c => LoadedRows(c))
                .FirstOrDefault(item => item.Tag is MetadataObject schema && schema == previous.Parent);
        if (chosen?.Tag is MetadataObject parent)
        {
            if (previous == null)
            {
                if (chosen is NavigationItem { ExpandedBeforeSearch: not null } initial)
                    initial.ExpandedBeforeSearch = true;
                chosen.IsExpanded = true;
                await BrowseAsync(new(parent, MetadataKind.Table), ct);
            }
            // A browse or refresh started after this root request already owns the grid.
            else if (objects == previousObjects && objects?.Revision == previousRevision)
                await ReadObjectsAsync(ct: ct);
        }
        else await BrowseAsync(null);
    }

    private TreeViewItem Node(MetadataNode node, ItemsControl owner)
    {
        var id = node.Reference;
        var label = (id.Kind is MetadataKind.Catalog or MetadataKind.Schema) && !string.IsNullOrEmpty(node.DisplayName)
            ? node.DisplayName : id.Name;
        var item = Row(id, Icon(id.Kind), label, id.Kind switch
        {
            MetadataKind.Catalog => "catalog." + id.Name,
            MetadataKind.Schema => "schema." + id.Name,
            _ => "object." + id.Name
        });
        // Keep the service alias searchable even when the row shows the original object name.
        if (!string.IsNullOrEmpty(node.DisplayName) && node.DisplayName != label)
            TextSearch.SetText(item, node.DisplayName);
        item.ToolTip = Hint(id);
        AutomationProperties.SetHelpText(item, Hint(id));
        if (IsNamespace(id))
        {
            foreach (var kind in Groups())
            {
                var scope = new Scope(id, kind);
                var group = Row(scope, GroupIcon(kind), Text(GroupKey(kind)), "group." + GroupSuffix(kind));
                group.ToolTip = $"{Path(id)} / {Text(GroupKey(kind))}";
                Lazy(group, scope.Query(false));
                item.Items.Add(group);
            }
            item.ContextMenu = Menu(() => null, () => RefreshNamespaceAsync(item, id));
        }
        else if (id.Kind == MetadataKind.Catalog)
        {
            Lazy(item, new(id, Kinds: [MetadataKind.Schema]));
        }
        else
        {
            item.PreviewMouseDoubleClick += (_, e) =>
            {
                if (e.ChangedButton != MouseButton.Left || !item.IsSelected) return;
                e.Handled = true;
                Open(id);
            };
            item.ContextMenu = Menu(() => item.IsSelected ? id : null, () => ReadLevelAsync(owner, false));
        }
        return item;
    }

    private async Task RefreshNamespaceAsync(TreeViewItem item, MetadataObject parent)
    {
        foreach (TreeViewItem group in item.Items)
            if (levels.ContainsKey(group)) await ReadLevelAsync(group, false);
        if (current?.Parent == parent) await ReadObjectsAsync();
    }

    private void Lazy(TreeViewItem item, NodeQuery query)
    {
        item.Items.Add(new TreeViewItem { Visibility = Visibility.Collapsed, IsEnabled = false });
        item.Expanded += async (_, e) =>
        {
            if (disposed || e.OriginalSource != item || levels.ContainsKey(item)) return;
            levels.Add(item, Page(query));
            await ReadLevelAsync(item, false);
        };
        item.ContextMenu = Menu(() => null, () => ExpandOrReload(item));
    }

    private Task ExpandOrReload(TreeViewItem item)
    {
        if (!levels.ContainsKey(item))
        {
            item.IsExpanded = true;
            return Task.CompletedTask;
        }
        return ReadLevelAsync(item, false);
    }

    private TreeViewItem Row(object tag, string icon, string name, string suffix)
    {
        var image = new ContentControl { Focusable = false, VerticalAlignment = VerticalAlignment.Center };
        image.SetResourceReference(ContentControl.ContentProperty, icon);
        image.SetResourceReference(FrameworkElement.MarginProperty, "gap_sm_end");
        var header = new DockPanel { Background = System.Windows.Media.Brushes.Transparent };
        header.Children.Add(image);
        var label = new TextBlock { Text = name, VerticalAlignment = VerticalAlignment.Center,
            TextTrimming = TextTrimming.CharacterEllipsis };
        header.Children.Add(label);
        var row = new NavigationItem(this, label) { Header = header, Tag = tag };
        var foreground = new Binding(nameof(Control.Foreground)) { Source = row };
        label.SetBinding(TextBlock.ForegroundProperty, foreground);
        image.SetBinding(Control.ForegroundProperty, foreground);
        row.SetResourceReference(FrameworkElement.StyleProperty, typeof(TreeViewItem));
        AutomationProperties.SetAutomationId(row, "object_tree.tree.row." + suffix);
        AutomationProperties.SetName(row, name);
        bool SelectHeader()
        {
            if (disposed || replacing) return false;
            pressingHeader = true;
            try { row.IsSelected = true; }
            finally { pressingHeader = false; }
            return tree.SelectedItem == row;
        }
        // Activate the entire header on press, even when already selected. A release may
        // land outside it after the tree reflows. The separate disclosure toggle never browses.
        header.PreviewMouseDown += async (_, args) =>
        {
            if (args.ChangedButton == MouseButton.Left && SelectHeader()) await ActivateRowAsync(row);
        };
        header.PreviewMouseRightButtonDown += (_, _) =>
        {
            // A cached selection in another session won't raise SelectedItemChanged.
            // Bind the preview and menu without activating the Objects scope.
            if (!SelectHeader()) return;
            NavigationRequested?.Invoke();
            Select(row.Tag as MetadataObject);
        };
        return row;
    }

    private IEnumerable<MetadataKind> Groups()
    {
        yield return MetadataKind.Table;
        yield return MetadataKind.View;
        if (driver is "mariadb" or "mysql" or "sqlserver")
        {
            yield return MetadataKind.Function;
            yield return MetadataKind.Procedure;
        }
        if (driver is "sqlite" or "mariadb" or "mysql") yield return MetadataKind.Trigger;
    }

    private static string GroupSuffix(MetadataKind kind) => kind.ToString().ToLowerInvariant() + "s";
    private static string GroupKey(MetadataKind kind) => "shell.kind_" + GroupSuffix(kind);
    private static string GroupIcon(MetadataKind kind) => kind switch
    {
        MetadataKind.Procedure => "tree.group.functions",
        MetadataKind.Trigger => "object.trigger",
        _ => "tree.group." + GroupSuffix(kind)
    };

    private static void RemoveNote(ItemsControl owner)
    {
        if (owner.Items.Count > 0 && owner.Items[^1] is TreeViewItem { Tag: null })
            owner.Items.RemoveAt(owner.Items.Count - 1);
    }

    private void RenderNote(ItemsControl owner, BrowserPage page)
    {
        if (owner is TreeViewItem { Tag: Scope { Kind: MetadataKind.Table or MetadataKind.View } scope } &&
            scope.Parent == selection) GroupCountsChanged?.Invoke();
        RemoveNote(owner);
        var info = Notice(page);
        var retry = page.Error != null;
        var next = !page.Loading && (retry || page.HasMore);
        if (!next && info.Length == 0 && page.Nodes.Count != 0) return;
        var header = new StackPanel();
        if (!next && info.Length == 0) info = owner is TreeViewItem { Tag: Scope group }
            ? Text($"object_tree.kind_{GroupSuffix(group.Kind)}_empty")
            : Text("object_tree.state_level_empty_title");
        if (info.Length != 0)
        {
            var message = new TextBlock { Text = info, ToolTip = info, TextTrimming = TextTrimming.CharacterEllipsis };
            message.SetResourceReference(TextBlock.ForegroundProperty,
                page.Error is not (null or "cancelled") ? "display.foreground" : "workspace.secondary");
            header.Children.Add(message);
        }
        if (next)
        {
            var label = retry ? Text("objects_page.btn_retry") :
                Text("object_tree.row_load_more").Replace("{loaded}", page.Nodes.Count.ToString());
            var button = new Button { Content = label };
            AutomationProperties.SetAutomationId(button, retry ? "object_tree.retry" : "object_tree.more");
            button.Click += async (_, _) => await ReadLevelAsync(owner, true);
            header.Children.Add(button);
        }
        var note = new TreeViewItem { Header = header, Focusable = false };
        AutomationProperties.SetAutomationId(note, "object_tree.tree.row.placeholder");
        AutomationProperties.SetName(note, info);
        owner.Items.Add(note);
    }

    private string term = "";
    private bool profileMatch;
    internal event Action? ProjectionChanged;
    internal event Action? NavigationRequested;
    internal (bool Visible, bool Matched) Projection { get; private set; }
    internal bool HasProjectedBranches { get; private set; }

    internal void FilterLoaded(string query, bool inherited)
    {
        if (disposed || term == query && profileMatch == inherited) return;
        term = query;
        profileMatch = inherited;
        ApplySearch();
    }

    // Text filters affect the native view only. Reconcile reads, language and logical
    // selection with all loaded rows, including a selected sibling hidden by a filter.
    private IEnumerable<TreeViewItem> LoadedRows(ItemsControl owner) =>
        filteredLevels.TryGetValue(owner, out var rows) ? rows : owner.Items.Cast<TreeViewItem>();

    private void ClearItemFilters()
    {
        bool wasReplacing = replacing;
        replacing = true;
        try
        {
            foreach (var owner in filteredLevels.Keys) owner.Items.Filter = null;
            filteredLevels.Clear();
        }
        finally { replacing = wasReplacing; }
    }

    private void ApplySearch()
    {
        if (disposed) return;
        HasProjectedBranches = false;
        bool wasReplacing = replacing;
        replacing = true;
        try
        {
            ClearItemFilters();
            Projection = FilterTree(tree, term, profileMatch);
            ApplyCurrentMarker();
        }
        finally { replacing = wasReplacing; }
        localSearch?.Report(term.Length != 0, Projection.Matched);
        ProjectionChanged?.Invoke();
    }

    private (bool Visible, bool Matched) FilterTree(ItemsControl owner, string term, bool ancestor)
    {
        var visible = false;
        var matched = false;
        foreach (TreeViewItem item in owner.Items)
        {
            if (item is NavigationItem branch && branch.HasItems)
            {
                if (term.Length != 0) branch.ExpandedBeforeSearch ??= branch.IsExpanded;
                else if (branch.ExpandedBeforeSearch is bool expanded)
                {
                    branch.ExpandedBeforeSearch = null;
                    branch.CollapsedDuringSearch = false;
                    branch.IsExpanded = expanded;
                }
            }
            if (item.Tag == null)
            {
                // Keep paging/retry reachable, but never count notes as resource matches.
                if (levels.TryGetValue(owner, out var level))
                {
                    var show = term.Length == 0 || ancestor || level.Error != null || level.HasMore;
                    item.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
                    visible |= show;
                }
                continue;
            }
            var hit = ancestor || AutomationProperties.GetName(item).Contains(term, StringComparison.OrdinalIgnoreCase)
                || TextSearch.GetText(item).Contains(term, StringComparison.OrdinalIgnoreCase)
                || item.Tag is MetadataObject id && id.Name.Contains(term, StringComparison.OrdinalIgnoreCase);
            var child = FilterTree(item, term, hit);
            item.Visibility = hit || child.Visible ? Visibility.Visible : Visibility.Collapsed;
            // Only cached children can be visible. The lazy sentinel must never
            // cause expansion or an RPC just because the search text changed.
            if (term.Length != 0 && child.Visible)
            {
                HasProjectedBranches = true;
                if (item is NavigationItem { CollapsedDuringSearch: false }) item.IsExpanded = true;
            }
            visible |= hit || child.Visible;
            matched |= hit || child.Matched;
        }
        // Collapsed containers have zero extent. Without a filtered item view WPF
        // realizes every preceding sibling to reach a single match at the end.
        if (visible && term.Length != 0 && levels.ContainsKey(owner) &&
            owner.Items.Cast<TreeViewItem>().Any(row => row.Visibility != Visibility.Visible))
        {
            filteredLevels.Add(owner, owner.Items.Cast<TreeViewItem>().ToArray());
            owner.Items.Filter = item => ((TreeViewItem)item).Visibility == Visibility.Visible;
        }
        return (visible, matched);
    }

    private void UpdateTreeLanguage(ItemsControl owner)
    {
        if (owner == tree) ClearItemFilters();
        foreach (TreeViewItem item in owner.Items)
        {
            if (item.Tag is MetadataObject target)
            {
                item.ToolTip = Hint(target);
                AutomationProperties.SetHelpText(item, Hint(target));
            }
            UpdateTreeLanguage(item);
        }
        if (levels.TryGetValue(owner, out var page)) RenderNote(owner, page);
        if (owner == tree) ApplySearch();
    }

    private void RestoreNavigation()
    {
        // WPF may clear or promote selection while replacing items. Reattach an exact
        // match only while it is valid. Reappearance alone never authorizes a lost target.
        if (navigationTag == null || NavigationUnavailable) return;
        TreeViewItem? Find(ItemsControl owner)
        {
            foreach (var row in owner.Items.OfType<NavigationItem>())
            {
                if (Equals(row.Tag, navigationTag)) return row;
                if (row.HasItems && Find(row) is { } match) return match;
            }
            return null;
        }
        if (Find(tree) is { } retained) retained.IsSelected = true;
        else
        {
            if (tree.SelectedItem is TreeViewItem row) row.IsSelected = false;
            NavigationUnavailable = true;
            if (!previewFromGrid) Select(null);
            TargetAvailabilityChanged?.Invoke();
        }
    }

    internal void ClearTreeSelection()
    {
        navigationTag = null;
        NavigationUnavailable = false;
        if (tree.SelectedItem is TreeViewItem row) row.IsSelected = false;
    }

    private void ReleaseTree(ItemsControl owner)
    {
        if (levels.Remove(owner, out var page)) page.Dispose();
        foreach (var item in LoadedRows(owner)) ReleaseTree(item);
        filteredLevels.Remove(owner);
    }
}

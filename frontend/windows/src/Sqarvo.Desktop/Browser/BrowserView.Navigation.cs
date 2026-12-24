using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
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
    private long connectionRefresh;
    private readonly TextBlock searchStatus = new() { Visibility = Visibility.Collapsed, TextWrapping = TextWrapping.Wrap };
    private bool replacing;
    private bool pressingHeader;
    private bool collapsing;
    // A metadata reference or a group scope, never a container or its display name.
    private object? navigationTag;
    internal bool NavigationUnavailable { get; private set; }
    private bool WithSchemas => driver is "postgresql" or "sqlserver";

    private sealed class NavigationItem(BrowserView browser, TextBlock caption) : TreeViewItem
    {
        internal TextBlock Caption => caption;
        internal bool? ExpandedBeforeSearch { get; set; }

        protected override void OnPropertyChanged(DependencyPropertyChangedEventArgs e)
        {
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
                if (browser.tree.SelectedItem == this) selected.IsSelected = true;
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
                if (!branch.HasItems) continue;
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
        root.SetResourceReference(TextBlock.ForegroundProperty, "display.foreground");
        AutomationProperties.SetAutomationId(root, "object_tree");
        var bar = new DockPanel();
        bar.SetResourceReference(FrameworkElement.MarginProperty, "gap_xs_all");
        DockPanel.SetDock(bar, Dock.Top);
        root.Children.Add(bar);
        AutomationProperties.SetAutomationId(reload, "object_tree.refresh");
        reload.SetResourceReference(ContentControl.ContentProperty, "action.refresh");
        reload.SetResourceReference(FrameworkElement.WidthProperty, "icon_button_width");
        reload.SetResourceReference(FrameworkElement.HeightProperty, "icon_button_height");
        reload.MinWidth = reload.MinHeight = 0;
        reload.Padding = default;
        reload.VerticalAlignment = VerticalAlignment.Center;
        reload.SetResourceReference(AutomationProperties.NameProperty, "object_tree.ctx_menu_refresh_connection");
        reload.SetResourceReference(FrameworkElement.ToolTipProperty, "object_tree.ctx_menu_refresh_connection");
        reload.Click += async (_, _) => await LoadAsync(default);
        DockPanel.SetDock(reload, Dock.Right);
        bar.Children.Add(reload);
        AutomationProperties.SetAutomationId(search, "object_tree.search.box");
        search.SetResourceReference(AutomationProperties.NameProperty, "object_tree.search_placeholder");
        search.SetResourceReference(FrameworkElement.ToolTipProperty, "object_tree.search_placeholder");
        search.SetResourceReference(FrameworkElement.StyleProperty, "BrowserSearch");
        search.SetResourceReference(FrameworkElement.MarginProperty, "gap_xs_end");
        RegisterClear(search);
        RegisterClear(panel.Filter);
        search.TextChanged += (_, _) => ApplySearch();
        bar.Children.Add(search);
        AutomationProperties.SetAutomationId(searchStatus, "object_tree.search.status");
        searchStatus.SetResourceReference(TextBlock.TextProperty, "objects_page.no_matches");
        DockPanel.SetDock(searchStatus, Dock.Bottom);
        root.Children.Add(searchStatus);
        AutomationProperties.SetAutomationId(tree, "object_tree.tree");
        tree.SetResourceReference(AutomationProperties.NameProperty, "object_tree.tree_name");
        tree.SetResourceReference(Control.FontSizeProperty, "font_ui");
        tree.SetResourceReference(Control.BackgroundProperty, "display.surface");
        tree.BorderThickness = tree.Padding = default;
        ScrollViewer.SetHorizontalScrollBarVisibility(tree, ScrollBarVisibility.Disabled);
        tree.SelectedItemChanged += async (_, e) =>
        {
            if (collapsing || replacing) { e.Handled = true; return; }
            if (disposed) return;
            if (e.NewValue is not TreeViewItem item) { Select(SelectedRow?.Target); return; }
            if (item.Tag is Scope or MetadataObject)
            {
                navigationTag = item.Tag;
                NavigationUnavailable = false;
            }
            if (pressingHeader) return;
            Select(item.Tag as MetadataObject);
            if (!Keyboard.IsKeyDown(Key.Up) && !Keyboard.IsKeyDown(Key.Down) &&
                !Keyboard.IsKeyDown(Key.Left) && !Keyboard.IsKeyDown(Key.Right) &&
                Mouse.LeftButton != MouseButtonState.Pressed && Mouse.RightButton != MouseButtonState.Pressed)
                await ActivateScopeAsync(item);
        };
        root.Children.Add(tree);
        return root;
    }

    private void RegisterClear(TextBox box)
    {
        box.AddHandler(Button.ClickEvent, new RoutedEventHandler((_, e) =>
        {
            if (e.OriginalSource is Button { Name: "Clear" }) Clear(e);
        }));
        box.PreviewKeyDown += (_, e) =>
        {
            if (e.Key == Key.Escape && Keyboard.Modifiers == ModifierKeys.None) Clear(e);
        };

        void Clear(RoutedEventArgs e)
        {
            if (disposed) return;
            e.Handled = true;
            // Move focus before clearing the text hides the button.
            if (!box.Focus()) FocusManager.SetFocusedElement(FocusManager.GetFocusScope(box), box);
            box.Clear();
        }
    }

    private Task ActivateScopeAsync(TreeViewItem item)
    {
        var scope = item.Tag switch
        {
            Scope group => group,
            MetadataObject id when IsNamespace(id) => new Scope(id, MetadataKind.Table),
            _ => null
        };
        return ActivateScopeAsync(scope);
    }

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

    private Task RefreshTreeAsync()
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
        var oldCount = page.Nodes.Count;
        var task = more ? page.ContinueAsync() : page.RefreshAsync(ct);
        RenderNote(owner, page);
        if (!await task || disposed || !levels.TryGetValue(owner, out var active) || active != page) return;
        if (page.Error == "session.not_found") ReportSessionLost();
        if (page.Error != null)
        {
            RenderNote(owner, page);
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
        if (owner != tree)
        {
            if (owner is TreeViewItem { Tag: MetadataObject { Kind: MetadataKind.Catalog } catalog } &&
                current?.Parent is { Kind: MetadataKind.Schema } schema && schema.Catalog == catalog.Name &&
                !owner.Items.OfType<TreeViewItem>().Any(item => Equals(item.Tag, schema)))
                await BrowseAsync(null);
            if (tree.SelectedItem == null && SelectedRow == null) Select(null);
            return;
        }
        Select(SelectedRow?.Target);
        var previous = current;
        var catalogs = tree.Items.OfType<TreeViewItem>().Where(x => x.Tag is MetadataObject).ToArray();
        var chosen = catalogs.FirstOrDefault(x => x.Tag is MetadataObject id && id == previous?.Parent)
            ?? (driver == "sqlite" && previous == null
                ? catalogs.FirstOrDefault(x => x.Tag is MetadataObject { Name: "main" }) : null);
        if (previous?.Parent.Kind == MetadataKind.Schema)
            chosen = catalogs.SelectMany(c => c.Items.OfType<TreeViewItem>())
                .FirstOrDefault(item => item.Tag is MetadataObject schema && schema == previous.Parent);
        if (chosen?.Tag is MetadataObject parent)
        {
            if (previous == null)
            {
                chosen.IsExpanded = true;
                await BrowseAsync(new(parent, MetadataKind.Table), ct);
            }
            else await ReadObjectsAsync(ct: ct);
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
        image.SetResourceReference(FrameworkElement.MarginProperty, "gap_xs_end");
        var header = new DockPanel { Background = System.Windows.Media.Brushes.Transparent };
        header.Children.Add(image);
        var label = new TextBlock { Text = name, VerticalAlignment = VerticalAlignment.Center,
            TextTrimming = TextTrimming.CharacterEllipsis };
        if (tag is Scope or MetadataObject { Kind: MetadataKind.Catalog or MetadataKind.Schema })
            label.SetResourceReference(TextBlock.FontWeightProperty, "font_weight_cell_weight");
        header.Children.Add(label);
        var row = new NavigationItem(this, label) { Header = header, Tag = tag };
        row.SetResourceReference(FrameworkElement.StyleProperty, typeof(TreeViewItem));
        AutomationProperties.SetAutomationId(row, "object_tree.tree.row." + suffix);
        AutomationProperties.SetName(row, name);
        // Activate the entire header on press, even when already selected. A release may
        // land outside it after the tree reflows. The separate disclosure toggle never browses.
        header.PreviewMouseDown += async (_, args) =>
        {
            if (disposed || replacing || args.ChangedButton != MouseButton.Left ||
                !(tag is Scope || tag is MetadataObject id && IsNamespace(id))) return;
            pressingHeader = true;
            try { row.IsSelected = true; }
            finally { pressingHeader = false; }
            Select(tag as MetadataObject);
            await ActivateScopeAsync(row);
        };
        header.PreviewMouseRightButtonDown += (_, _) => row.IsSelected = true;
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
        RemoveNote(owner);
        var info = Notice(page);
        var retry = page.Error != null;
        var next = !page.Loading && (retry || page.HasMore);
        if (!next && info.Length == 0 && page.Nodes.Count != 0) return;
        var header = new StackPanel();
        if (!next && info.Length == 0) info = Text("object_tree.state_level_empty_title");
        if (info.Length != 0) header.Children.Add(new TextBlock { Text = info, TextWrapping = TextWrapping.Wrap });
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

    private void ApplySearch()
    {
        var any = FilterTree(tree, false);
        searchStatus.Visibility = search.Text.Length > 0 && !any ? Visibility.Visible : Visibility.Collapsed;
    }

    private bool FilterTree(ItemsControl owner, bool ancestor)
    {
        var matched = false;
        foreach (TreeViewItem item in owner.Items)
        {
            if (item is NavigationItem branch && branch.HasItems)
            {
                if (search.Text.Length != 0) branch.ExpandedBeforeSearch ??= branch.IsExpanded;
                else if (branch.ExpandedBeforeSearch is bool expanded)
                {
                    branch.ExpandedBeforeSearch = null;
                    branch.IsExpanded = expanded;
                }
            }
            if (item.Tag == null)
            {
                matched |= item.Visibility == Visibility.Visible;
                continue;
            }
            var hit = ancestor || AutomationProperties.GetName(item).Contains(search.Text, StringComparison.OrdinalIgnoreCase)
                || TextSearch.GetText(item).Contains(search.Text, StringComparison.OrdinalIgnoreCase)
                || item.Tag is MetadataObject id && id.Name.Contains(search.Text, StringComparison.OrdinalIgnoreCase);
            var child = FilterTree(item, hit);
            item.Visibility = hit || child ? Visibility.Visible : Visibility.Collapsed;
            matched |= hit || child;
        }
        return matched;
    }

    private void UpdateTreeLanguage(ItemsControl owner)
    {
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
        foreach (TreeViewItem item in owner.Items) ReleaseTree(item);
    }
}

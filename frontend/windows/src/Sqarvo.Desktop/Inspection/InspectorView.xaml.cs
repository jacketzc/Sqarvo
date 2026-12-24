using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Data;
using System.Windows.Threading;
using Sqarvo.Infrastructure.Metadata;

namespace Sqarvo.Desktop.Inspection;

/// <summary>One reader per physical browsing session. Invoke on the owning dispatcher.</summary>
public sealed partial class InspectorView : UserControl, IDisposable
{
    private readonly InspectionSession session;
    private readonly string driver;
    private bool requested = true;
    private bool disposed;
    private MetadataObject? displayed;
    private (int? Tables, int? Views, bool Complete)? catalogCounts;
    private string? connectionName;
    private string? field;
    private DefinitionPane? pane;

    internal event Action SessionLost
    {
        add => session.SessionLost += value;
        remove => session.SessionLost -= value;
    }

    public InspectorView(MetadataReader reader, string driverId)
    {
        ArgumentNullException.ThrowIfNull(reader);
        ArgumentException.ThrowIfNullOrWhiteSpace(driverId);
        driver = driverId;
        session = new(reader, driverId);
        InitializeComponent();
        // A closed ContextMenu is outside the resource tree during live language changes.
        More.ContextMenu.DataContext = More;
        More.ContextMenu.PlacementTarget = More;
        // The border metric is shared by all three densities.
        Resources["inspector.stroke"] = new Thickness((double)FindResource("border_width_px_never_scaled"));
        session.Changed += Render;
        Loaded += VisibilityChanged;
        Unloaded += VisibilityChanged;
        IsVisibleChanged += OnVisibilityChanged;
    }

    /// <summary>Display alias for this browsing session. Changing it leaves the current page and reads intact.</summary>
    public string? ConnectionName
    {
        get => connectionName;
        set
        {
            VerifyAccess();
            if (disposed || connectionName == value) return;
            connectionName = value;
            if (displayed != null) Identity.Content = ObjectHeader(displayed, value);
        }
    }

    /// <summary>Null clears the current object and preview, including pending reads.</summary>
    public void Select(MetadataObject? target, bool preview = false)
    {
        VerifyAccess();
        _ = session.SelectAsync(target, preview);
    }

    /// <summary>Apply only the loaded browser groups for the selected namespace. Null means unknown.</summary>
    internal void UpdateCatalogCounts(MetadataObject target, int? tables, int? views, bool complete)
    {
        VerifyAccess();
        if (disposed || !session.IsCatalog || session.Target != target) return;
        // Replaying the same browser state must not discard a selection in a read-only value.
        if (catalogCounts == (tables, views, complete)) return;
        catalogCounts = (tables, views, complete);
        bool known = tables.HasValue || views.HasValue;
        CatalogOverview.Content = known ? PropertiesPanel.Catalog(tables, views, complete) : null;
        CatalogOverview.Visibility = Show(known);
    }

    /// <summary>The host may also collapse an ancestor. Either form of hiding pauses reads.</summary>
    public void SetVisible(bool visible)
    {
        VerifyAccess();
        if (disposed) return;
        requested = visible;
        Visibility = Show(visible);
        SyncVisibility();
    }

    /// <summary>Open the ready definition without accessing the reader. No-op while unavailable.</summary>
    public void OpenSnapshot(Window owner)
    {
        VerifyAccess();
        ArgumentNullException.ThrowIfNull(owner);
        if (pane?.Ready == true && session.Definition is { } snapshot)
            DefinitionPane.Open(owner, snapshot, ConnectionName);
    }

    private void VisibilityChanged(object sender, RoutedEventArgs e) => SyncVisibility();
    private void OnVisibilityChanged(object sender, DependencyPropertyChangedEventArgs e) => SyncVisibility();
    private void SyncVisibility() => _ = session.SetVisibleAsync(requested && IsLoaded && IsVisible);
    private static Visibility Show(bool show) => show ? Visibility.Visible : Visibility.Collapsed;

    private void OpenMore(object sender, RoutedEventArgs e) => More.ContextMenu.IsOpen = true;

    private void RefreshPage(object sender, RoutedEventArgs e) => _ = session.RefreshAsync();
    private void RestoreTarget(object sender, RoutedEventArgs e) => _ = session.RestoreAsync();
    private void ChangePage(object sender, RoutedEventArgs e) => _ = session.SetPageAsync(sender == Ddl);

    private void Render()
    {
        More.ContextMenu.IsOpen = false;
        pane?.Dispose();
        pane = null;
        Definition.Content = null;
        Rows.ItemsSource = null;
        Fields.Tag = null;
        Fields.Visibility = EmptyFields.Visibility = Visibility.Collapsed;
        Facts.Content = null;
        Detail.Content = null;
        ColumnDetail.Visibility = Overview.Visibility = Visibility.Collapsed;
        var target = session.Target;
        if (displayed != target || session.Ddl)
        {
            field = null;
            catalogCounts = null;
            CatalogOverview.Content = null;
            CatalogOverview.IsExpanded = false;
            CatalogOverview.Visibility = Visibility.Collapsed;
            Basic.IsExpanded = Fields.IsExpanded = true;
        }
        displayed = target;
        Identity.Content = target == null ? null : ObjectHeader(target, ConnectionName);
        PreviewBar.Visibility = Show(session.Preview);
        Restore.Visibility = Show(session.CanRestore);
        More.Visibility = Show(session.CanRead);
        Pages.Visibility = Show(session.HasColumns);
        (session.Ddl ? Ddl : Info).IsChecked = true;
        SetStatus(session.Status, session.ErrorCode);
        if (target == null || target.Kind is MetadataKind.Catalog or MetadataKind.Schema) return;

        if (session.Ddl)
        {
            if (session.Definition is { } snapshot)
            {
                pane = new(snapshot, () =>
                {
                    if (Window.GetWindow(this) is { } owner) OpenSnapshot(owner);
                });
                Definition.Content = pane;
            }
            return;
        }

        Overview.Visibility = Visibility.Visible;
        Facts.Content = new PropertiesPanel().Add("inspector.fact_driver", driver);
        Fields.SetResourceReference(HeaderedContentControl.HeaderProperty,
            target.Kind == MetadataKind.Table ? "inspector.section_columns" : "inspector.section_output_columns");
        if (session.Columns is not { } result) return;
        Fields.Visibility = Visibility.Visible;
        Fields.Tag = result.Columns.Length.ToString();
        Rows.Visibility = Show(!result.Columns.IsEmpty);
        EmptyFields.Visibility = Show(result.Columns.IsEmpty);
        Rows.ItemsSource = result.Columns;
        if (field == null) return;
        var selected = result.Columns.FirstOrDefault(column => column.Name == field);
        if (selected != null) ShowColumn(selected);
        else
        {
            field = null;
            SetStatus("inspector.state_column_gone_head");
        }
    }

    private void SetStatus(string? key, string? code = null)
    {
        Status.Visibility = Show(key != null);
        Status.ClearValue(TagProperty);
        if (key == null) Status.ClearValue(TextBlock.TextProperty);
        else if (code == null) Status.SetResourceReference(TextBlock.TextProperty, key);
        else
        {
            Status.SetResourceReference(TagProperty, key);
            Status.SetBinding(TextBlock.TextProperty, new Binding(nameof(Tag))
            {
                Source = Status, StringFormat = "{0}（" + code + "）"
            });
        }
    }

    private void EnterColumn(object sender, RoutedEventArgs e)
    {
        if (sender is Button { DataContext: MetadataColumn column } &&
            session.Columns is { } current && current.Columns.Any(item => ReferenceEquals(item, column)))
            ShowColumn(column);
    }

    private void ShowColumn(MetadataColumn column)
    {
        More.ContextMenu.IsOpen = false;
        Pages.Visibility = Visibility.Collapsed;
        field = column.Name;
        Overview.Visibility = Visibility.Collapsed;
        ColumnDetail.Visibility = Visibility.Visible;
        Detail.Content = PropertiesPanel.Column(column);
        Detail.ScrollToHome();
        Detail.Focus();
    }

    private void BackToObject(object sender, RoutedEventArgs e)
    {
        More.ContextMenu.IsOpen = false;
        Pages.Visibility = Show(session.HasColumns);
        var name = field;
        field = null;
        Detail.Content = null;
        ColumnDetail.Visibility = Visibility.Collapsed;
        Overview.Visibility = Visibility.Visible;
        var result = session.Columns;
        if (result?.Columns.FirstOrDefault(column => column.Name == name) is not { } row) return;
        Rows.ScrollIntoView(row);
        Dispatcher.InvokeAsync(() =>
        {
            if (!disposed && field == null && session.Columns == result && Rows.IsVisible &&
                Rows.ItemContainerGenerator.ContainerFromItem(row) is ListBoxItem item)
                item.Focus();
        }, DispatcherPriority.Loaded);
    }

    internal static FrameworkElement ObjectHeader(MetadataObject target, string? connectionName)
    {
        var root = new StackPanel();
        AutomationProperties.SetAutomationId(root, "inspector.header");
        root.SetResourceReference(AutomationProperties.NameProperty, "inspector.identity");
        string kind = target.Kind == MetadataKind.MaterializedView ? "materialized_view" :
            target.Kind.ToString().ToLowerInvariant();
        var title = new DockPanel();
        if (target.Kind != MetadataKind.Other)
        {
            var icon = new ContentControl { Focusable = false, VerticalAlignment = VerticalAlignment.Center };
            icon.SetResourceReference(ContentProperty, target.Kind switch
            {
                MetadataKind.MaterializedView => "object.view",
                MetadataKind.Procedure => "object.function",
                _ => "object." + kind
            });
            icon.SetResourceReference(MarginProperty, "gap_sm_end");
            title.Children.Add(icon);
        }
        var name = Line(target.Name, "name");
        name.SetResourceReference(FontWeightProperty, "font_weight_title_weight");
        name.SetResourceReference(FontSizeProperty, "font_inspector_identity");
        title.Children.Add(name);
        root.Children.Add(title);
        var subtitle = new DockPanel();
        subtitle.SetResourceReference(TextBlock.ForegroundProperty, "display.secondary");
        var type = new TextBlock { TextTrimming = TextTrimming.CharacterEllipsis };
        AutomationProperties.SetAutomationId(type, "inspector.header.type");
        type.SetResourceReference(TextBlock.TextProperty, "object_tree.kind_" + kind);
        type.SetResourceReference(AutomationProperties.NameProperty, "object_tree.kind_" + kind);
        type.SetResourceReference(ToolTipProperty, "object_tree.kind_" + kind);
        subtitle.Children.Add(type);
        var hasCatalog = target.Kind != MetadataKind.Catalog && target.Catalog.Length > 0;
        var hasSchema = target.Kind != MetadataKind.Schema && target.Schema.Length > 0 && target.Schema != target.Catalog;
        if (hasCatalog || hasSchema)
        {
            subtitle.Children.Add(new TextBlock { Text = " · " });
            if (hasCatalog && hasSchema)
            {
                // Bound both names independently so a long catalog cannot push the schema out.
                var path = new Grid { HorizontalAlignment = HorizontalAlignment.Left, ToolTip = target.Catalog + "." + target.Schema };
                path.ColumnDefinitions.Add(new());
                path.ColumnDefinitions.Add(new() { Width = GridLength.Auto });
                path.ColumnDefinitions.Add(new());
                var catalog = Line(target.Catalog, "catalog");
                catalog.TextAlignment = TextAlignment.Right;
                var dot = new TextBlock { Text = "." };
                var schema = Line(target.Schema, "schema");
                Grid.SetColumn(dot, 1);
                Grid.SetColumn(schema, 2);
                path.Children.Add(catalog);
                path.Children.Add(dot);
                path.Children.Add(schema);
                subtitle.Children.Add(path);
            }
            else subtitle.Children.Add(hasCatalog
                ? Line(target.Catalog, "catalog") : Line(target.Schema, "schema"));
        }
        root.Children.Add(subtitle);
        if (!string.IsNullOrWhiteSpace(connectionName))
        {
            var connection = Line(connectionName, "connection");
            connection.SetResourceReference(TextBlock.ForegroundProperty, "display.secondary");
            root.Children.Add(connection);
        }
        return root;

        static TextBlock Line(string value, string id)
        {
            var line = new TextBlock { Text = value, ToolTip = value, TextTrimming = TextTrimming.CharacterEllipsis };
            AutomationProperties.SetName(line, value);
            AutomationProperties.SetAutomationId(line, "inspector.header." + id);
            return line;
        }
    }

    public void Dispose()
    {
        VerifyAccess();
        if (disposed) return;
        disposed = true;
        Loaded -= VisibilityChanged;
        Unloaded -= VisibilityChanged;
        IsVisibleChanged -= OnVisibilityChanged;
        session.Dispose();
        Render();
        Visibility = Visibility.Collapsed;
    }
}

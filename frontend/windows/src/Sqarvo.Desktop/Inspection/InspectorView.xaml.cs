using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Data;
using System.Windows.Input;
using System.Windows.Threading;
using Sqarvo.Infrastructure.Metadata;

namespace Sqarvo.Desktop.Inspection;

/// <summary>One reader per physical browsing session. Invoke on the owning dispatcher.</summary>
public sealed partial class InspectorView : UserControl, IDisposable
{
    private readonly InspectionSession session;
    private bool requested = true;
    private bool disposed;
    private MetadataObject? displayed;
    private (int? Tables, int? Views, bool Complete)? catalogCounts;
    private string? connectionName;
    private MetadataColumn? field;
    private DefinitionPane? pane;
    private MetadataColumns? renderedColumns;
    private bool fieldGone;
    private Action<int?>? updateKey;

    internal Func<MetadataObject, string?>? ResolveComment { get; set; }

    internal void InvalidateSession() => session.InvalidateSession();

    internal event Action SessionLost
    {
        add => session.SessionLost += value;
        remove => session.SessionLost -= value;
    }

    public InspectorView(MetadataReader reader, string driverId)
    {
        ArgumentNullException.ThrowIfNull(reader);
        ArgumentException.ThrowIfNullOrWhiteSpace(driverId);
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
    private void ChangePage(object sender, RoutedEventArgs e)
    {
        More.ContextMenu.IsOpen = false;
        _ = session.SetPageAsync(sender == Ddl);
    }

    private void Render()
    {
        var target = session.Target;
        if (displayed != target)
        {
            More.ContextMenu.IsOpen = false;
            displayed = target;
            Identity.Content = target == null ? null : ObjectHeader(target, ConnectionName);
            catalogCounts = null;
            CatalogOverview.Content = null;
            CatalogOverview.IsExpanded = false;
            CatalogOverview.Visibility = Visibility.Collapsed;
            Basic.IsExpanded = Fields.IsExpanded = true;
            PrimaryKey.IsExpanded = Indexes.IsExpanded = TriggerGroup.IsExpanded = false;
            Overview.ScrollToHome();
            Fields.SetResourceReference(HeaderedContentControl.HeaderProperty,
                target?.Kind == MetadataKind.Table ? "inspector.section_columns" : "inspector.section_output_columns");
            SetField(null);
        }
        if (session.ErrorCode == "session.not_found")
        {
            catalogCounts = null;
            CatalogOverview.Content = null;
            CatalogOverview.Visibility = Visibility.Collapsed;
        }
        if (session.Ddl || session.ErrorCode == "session.not_found") SetField(null);
        PreviewBar.Visibility = Show(session.Preview);
        Restore.Visibility = Show(session.CanRestore);
        More.Visibility = Show(session.CanRead);
        (session.Ddl ? Ddl : Info).IsChecked = true;
        if (session.Columns == null || session.Page.Loading) fieldGone = false;
        SetStatus(fieldGone ? "inspector.state_column_gone_head" : session.Status, session.ErrorCode);

        pane?.Dispose();
        pane = null;
        Definition.Content = null;
        if (session.Definition is { } snapshot)
        {
            pane = new(snapshot, () =>
            {
                if (Window.GetWindow(this) is { } owner) OpenSnapshot(owner);
            });
            Definition.Content = pane;
        }

        RenderStructure();
        var result = session.Columns;
        Fields.Tag = session.Page.Loading ? null : result?.Columns.Length.ToString();
        if (!ReferenceEquals(renderedColumns, result))
        {
            renderedColumns = result;
            Fields.Visibility = Show(result != null);
            Rows.Visibility = Show(result is { Columns.IsEmpty: false });
            if (result is not { Columns.IsEmpty: false }) SetGroupInset(0);
            EmptyFields.Visibility = Show(result is { Columns.IsEmpty: true });
            Rows.ItemsSource = result?.Columns;
            if (result != null && field != null)
            {
                var selected = result.Columns.FirstOrDefault(column => column.Name == field.Name);
                SetField(selected);
                if (selected == null)
                {
                    fieldGone = true;
                    SetStatus("inspector.state_column_gone_head");
                }
            }
        }
        UpdateFieldKey();
        ShowCurrentPage();
    }

    private static void SetReadMessage(TextBlock label, string key, string? code)
    {
        // Keep failures at full system contrast. Loading, empty and paging notes use ReadStatus.
        if (code != null || key.StartsWith("data_page.err_", StringComparison.Ordinal))
            label.SetResourceReference(TextBlock.ForegroundProperty, "display.foreground");
        else
            label.ClearValue(TextBlock.ForegroundProperty);
        label.SetResourceReference(TagProperty, key);
    }

    private void SetStatus(string? key, string? code = null)
    {
        Status.Visibility = Show(key != null);
        Status.ClearValue(TagProperty);
        Detail.ClearValue(AutomationProperties.HelpTextProperty);
        if (key == null)
        {
            Status.ClearValue(TextBlock.TextProperty);
            return;
        }
        SetReadMessage(Status, key, code);
        var message = new MultiBinding { StringFormat = code == null ? "{0}" : "{0}（" + code + "）" };
        message.Bindings.Add(new Binding(nameof(Tag)) { Source = Status });
        if (field != null && key != "inspector.info_loading" && session.Columns == null)
        {
            Detail.SetResourceReference(AutomationProperties.HelpTextProperty, "inspector.not_updated");
            message.Bindings.Add(new Binding { Source = Detail, Path = new PropertyPath(AutomationProperties.HelpTextProperty) });
            message.StringFormat = "{1} " + message.StringFormat;
        }
        Status.SetBinding(TextBlock.TextProperty, message);
    }

    // The field list has its own scrollbar. Keep every overview header on the same
    // axis as the realized rows without narrowing the header buttons' hit targets.
    private void AlignGroupHeaders(object sender, ScrollChangedEventArgs e)
    {
        if (Rows.HasItems && e.OriginalSource is ScrollViewer viewer && e.ViewportWidth > 0)
            SetGroupInset(Math.Max(0, viewer.ActualWidth - e.ViewportWidth));
    }

    private void SetGroupInset(double inset)
    {
        if (Fields.Padding.Right == inset) return;
        Basic.Padding = Fields.Padding = PrimaryKey.Padding = Indexes.Padding = TriggerGroup.Padding =
            new Thickness(0, 0, inset, 0);
    }

    private void EnterColumn(object sender, RoutedEventArgs e)
    {
        if (sender is Button { DataContext: MetadataColumn column } &&
            session.Columns is { } current && current.Columns.Any(item => ReferenceEquals(item, column)))
        {
            More.ContextMenu.IsOpen = false;
            fieldGone = false;
            SetField(column);
            SetStatus(session.Status, session.ErrorCode);
            ShowCurrentPage();
            Detail.ScrollToHome();
            Back.Focus();
        }
    }

    private void SetField(MetadataColumn? column)
    {
        // A refresh of the same field must not replace selected text or take keyboard focus.
        if (field == column) return;
        field = column;
        updateKey = null;
        Detail.Content = column == null ? null : PropertiesPanel.Column(column, out updateKey);
        UpdateFieldKey();
    }

    private void UpdateFieldKey()
    {
        if (field != null)
            updateKey?.Invoke(session.Positions?.TryGetValue(field.Name, out int position) == true ? position : null);
    }

    private void ShowCurrentPage()
    {
        Pages.Visibility = Show(session.HasColumns && session.CanRead && field == null);
        Overview.Visibility = Show(session.ShowingInfo && field == null);
        ColumnDetail.Visibility = Show(field != null);
    }

    private void BackToObject(object sender, RoutedEventArgs e)
    {
        More.ContextMenu.IsOpen = false;
        var name = field?.Name;
        SetField(null);
        ShowCurrentPage();
        SetStatus(session.Status, session.ErrorCode);
        var result = session.Columns;
        if (result?.Columns.FirstOrDefault(column => column.Name == name) is not { } row) return;
        var focus = Keyboard.FocusedElement;
        Rows.ScrollIntoView(row);
        Dispatcher.InvokeAsync(() =>
        {
            if (!disposed && field == null && session.Columns == result && Rows.IsVisible &&
                Keyboard.FocusedElement == focus &&
                Rows.ItemContainerGenerator.ContainerFromItem(row) is ListBoxItem item)
                item.MoveFocus(new(FocusNavigationDirection.First));
        }, DispatcherPriority.Loaded);
    }

    internal static FrameworkElement ObjectHeader(MetadataObject target, string? connectionName)
    {
        var root = new StackPanel();
        AutomationProperties.SetAutomationId(root, "inspector.header");
        root.SetResourceReference(AutomationProperties.NameProperty, "inspector.identity");
        root.SetResourceReference(TextBlock.FontSizeProperty, "font_ui");
        root.SetResourceReference(TextBlock.FontWeightProperty, "font_weight_ui_weight");
        Gap("gap_xs");
        string kind = target.Kind == MetadataKind.MaterializedView ? "materialized_view" :
            target.Kind.ToString().ToLowerInvariant();
        var title = new DockPanel();
        if (target.Kind != MetadataKind.Other)
        {
            var icon = new ContentControl
            {
                Focusable = false,
                IsTabStop = false,
                VerticalAlignment = VerticalAlignment.Center,
                HorizontalContentAlignment = HorizontalAlignment.Center,
                VerticalContentAlignment = VerticalAlignment.Center
            };
            icon.SetResourceReference(ContentProperty, target.Kind switch
            {
                MetadataKind.MaterializedView => "object.view",
                MetadataKind.Procedure => "object.function",
                _ => "object." + kind
            });
            icon.SetResourceReference(WidthProperty, "icon_box");
            icon.SetResourceReference(HeightProperty, "icon_box");
            icon.SetResourceReference(ForegroundProperty, "workspace.title");
            icon.SetResourceReference(MarginProperty, "gap_sm_end");
            title.Children.Add(icon);
        }
        var name = Line(target.Name, "name");
        name.VerticalAlignment = VerticalAlignment.Center;
        name.SetResourceReference(ForegroundProperty, "workspace.title");
        name.SetResourceReference(FontSizeProperty, "font_inspector_identity");
        name.SetResourceReference(FontWeightProperty, "font_weight_ui_weight");
        title.Children.Add(name);
        root.Children.Add(title);
        Gap("gap_xxs");
        var subtitle = new DockPanel();
        subtitle.SetResourceReference(TextBlock.ForegroundProperty, "workspace.panelSecondary");
        var type = new TextBlock { TextTrimming = TextTrimming.CharacterEllipsis };
        AutomationProperties.SetAutomationId(type, "inspector.header.type");
        type.SetResourceReference(TextBlock.TextProperty, "object_tree.kind_" + kind);
        type.SetResourceReference(AutomationProperties.NameProperty, "object_tree.kind_" + kind);
        type.SetResourceReference(ToolTipProperty, "object_tree.kind_" + kind);
        subtitle.Children.Add(type);
        var hasCatalog = target.Kind != MetadataKind.Catalog && !string.IsNullOrWhiteSpace(target.Catalog);
        var hasSchema = target.Kind != MetadataKind.Schema && !string.IsNullOrWhiteSpace(target.Schema) && target.Schema != target.Catalog;
        var fullPath = string.Join(" / ", new[] { connectionName, hasCatalog ? target.Catalog : null,
            hasSchema ? target.Schema : null }.Where(part => !string.IsNullOrWhiteSpace(part)));
        AutomationProperties.SetHelpText(root, fullPath);
        if (hasCatalog || hasSchema)
        {
            subtitle.Children.Add(new TextBlock { Text = " · " });
            if (hasCatalog && hasSchema)
            {
                // Bound both names independently so a long catalog cannot push the schema out.
                var path = new Grid { HorizontalAlignment = HorizontalAlignment.Left, ToolTip = fullPath };
                path.ColumnDefinitions.Add(new());
                path.ColumnDefinitions.Add(new() { Width = GridLength.Auto });
                path.ColumnDefinitions.Add(new());
                var catalog = Line(target.Catalog, "catalog");
                catalog.TextAlignment = TextAlignment.Right;
                var separator = new TextBlock { Text = " / " };
                var schema = Line(target.Schema, "schema");
                Grid.SetColumn(separator, 1);
                Grid.SetColumn(schema, 2);
                path.Children.Add(catalog);
                path.Children.Add(separator);
                path.Children.Add(schema);
                subtitle.Children.Add(path);
            }
            else subtitle.Children.Add(hasCatalog
                ? Line(target.Catalog, "catalog") : Line(target.Schema, "schema"));
        }
        root.Children.Add(subtitle);
        if (!string.IsNullOrWhiteSpace(connectionName))
        {
            Gap("gap_xxs");
            var connection = Line(connectionName, "connection");
            connection.ToolTip = fullPath;
            AutomationProperties.SetHelpText(connection, fullPath);
            connection.SetResourceReference(TextBlock.ForegroundProperty, "workspace.panelSecondary");
            root.Children.Add(connection);
        }
        Gap("gap_xs");
        return root;

        void Gap(string metric)
        {
            var space = new Border();
            space.SetResourceReference(HeightProperty, metric);
            root.Children.Add(space);
        }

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
        ResolveComment = null;
        session.Dispose();
        Render();
        Visibility = Visibility.Collapsed;
    }
}

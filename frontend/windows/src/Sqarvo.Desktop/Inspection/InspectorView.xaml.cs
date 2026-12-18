using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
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
    private string? field;
    private DefinitionPane? pane;

    public InspectorView(MetadataReader reader, string driverId)
    {
        ArgumentNullException.ThrowIfNull(reader);
        ArgumentException.ThrowIfNullOrWhiteSpace(driverId);
        driver = driverId;
        session = new(reader, driverId);
        InitializeComponent();
        session.Changed += Render;
        Loaded += VisibilityChanged;
        Unloaded += VisibilityChanged;
        IsVisibleChanged += OnVisibilityChanged;
    }

    /// <summary>Null clears the current object and preview, including pending reads.</summary>
    public void Select(MetadataObject? target, bool preview = false)
    {
        VerifyAccess();
        _ = session.SelectAsync(target, preview);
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
            DefinitionPane.Open(owner, snapshot);
    }

    private void VisibilityChanged(object sender, RoutedEventArgs e) => SyncVisibility();
    private void OnVisibilityChanged(object sender, DependencyPropertyChangedEventArgs e) => SyncVisibility();
    private void SyncVisibility() => _ = session.SetVisibleAsync(requested && IsLoaded && IsVisible);
    private static Visibility Show(bool show) => show ? Visibility.Visible : Visibility.Collapsed;

    private void RefreshPage(object sender, RoutedEventArgs e) => _ = session.RefreshAsync();
    private void RestoreTarget(object sender, RoutedEventArgs e) => _ = session.RestoreAsync();
    private void ChangePage(object sender, RoutedEventArgs e) => _ = session.SetPageAsync(sender == Ddl);

    private void Render()
    {
        pane?.Dispose();
        pane = null;
        Definition.Content = null;
        Rows.ItemsSource = null;
        Detail.Content = null;
        ColumnDetail.Visibility = Overview.Visibility = Visibility.Collapsed;
        var target = session.Target;
        if (displayed != target || session.Ddl)
        {
            field = null;
            Basic.IsExpanded = Fields.IsExpanded = true;
        }
        displayed = target;
        Identity.Content = target == null ? null : ObjectHeader(target);
        PreviewBar.Visibility = Show(session.Preview);
        Restore.Visibility = Show(session.CanRestore);
        Refresh.Visibility = Show(session.CanRead);
        Pages.Visibility = Show(session.HasColumns);
        (session.Ddl ? Ddl : Info).IsChecked = true;
        SetStatus(session.Status);
        if (target == null) return;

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
        Fields.Visibility = Show(session.HasColumns);
        Fields.Tag = session.Columns?.Columns.Length.ToString();
        if (session.Columns is not { } result) return;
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

    private void SetStatus(string? key)
    {
        Status.Visibility = Show(key != null);
        if (key == null) Status.ClearValue(TextBlock.TextProperty);
        else Status.SetResourceReference(TextBlock.TextProperty, key);
    }

    private void EnterColumn(object sender, RoutedEventArgs e)
    {
        if (sender is Button { DataContext: MetadataColumn column }) ShowColumn(column);
    }

    private void ShowColumn(MetadataColumn column)
    {
        field = column.Name;
        Overview.Visibility = Visibility.Collapsed;
        ColumnDetail.Visibility = Visibility.Visible;
        Detail.Content = PropertiesPanel.Column(column);
        Detail.ScrollToHome();
        Detail.Focus();
    }

    private void BackToObject(object sender, RoutedEventArgs e)
    {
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

    internal static FrameworkElement ObjectHeader(MetadataObject target)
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
        name.SetResourceReference(FontSizeProperty, "font_inspector_identity");
        title.Children.Add(name);
        root.Children.Add(title);
        var type = new TextBlock();
        type.SetResourceReference(TextBlock.ForegroundProperty, "display.secondary");
        type.SetResourceReference(TextBlock.TextProperty, "object_tree.kind_" + kind);
        root.Children.Add(type);
        if (target.Catalog.Length > 0) root.Children.Add(Line(target.Catalog, "catalog"));
        if (target.Schema.Length > 0) root.Children.Add(Line(target.Schema, "schema"));
        return root;

        static TextBlock Line(string value, string id)
        {
            var line = new TextBlock { Text = value, ToolTip = value, TextTrimming = TextTrimming.CharacterEllipsis };
            line.SetResourceReference(TextBlock.ForegroundProperty, "display.foreground");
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

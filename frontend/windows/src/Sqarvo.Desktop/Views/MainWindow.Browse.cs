using System.Windows;
using System.Windows.Controls;
using Sqarvo.Core.Workspace;
using Sqarvo.Desktop.Browser;
using Sqarvo.Desktop.Inspection;
using Sqarvo.Infrastructure.Metadata;
using Sqarvo.Infrastructure.Rpc;

namespace Sqarvo.Desktop.Views;

public partial class MainWindow
{
    private sealed class BrowserHost(BrowserView view, InspectorView inspector) : IDisposable
    {
        internal BrowserView View => view;
        internal InspectorView Inspector => inspector;
        internal bool TreeSelection => View.NavigationReference != null;
        internal RoutedPropertyChangedEventHandler<object>? NavigationChanged { get; set; }
        internal MetadataObject? Selection { get; set; }
        internal void ShowSelection(bool preview = false)
        {
            Inspector.Select(Selection, preview);
            UpdateCounts();
        }

        internal void UpdateCounts()
        {
            if (Selection is not { Kind: MetadataKind.Catalog or MetadataKind.Schema } target) return;
            var counts = View.GroupCounts(target);
            Inspector.UpdateCatalogCounts(target, counts.Tables, counts.Views, counts.Complete);
        }

        public void Dispose()
        {
            if (NavigationChanged != null)
                view.Navigation.RemoveHandler(TreeView.SelectedItemChangedEvent, NavigationChanged);
            NavigationChanged = null;
            view.Dispose();
            inspector.Dispose();
        }
    }

    private readonly Dictionary<WorkspaceConnection, BrowserHost> browsers = [];

    private static ConnectionTarget Target(ProfileInfo profile) =>
        new(profile.Id, profile.Revision, profile.Fields.Driver);

    private async Task CreateBrowserAsync(WorkspaceConnection connection)
    {
        var profile = connection.Profile;
        var view = new BrowserView(connection.Metadata, profile.Fields.Driver, standalone: false);
        var inspector = new InspectorView(connection.Metadata, profile.Fields.Driver);
        inspector.ConnectionName = profile.Name;
        inspector.ResolveComment = view.LoadedComment;
        view.CommentChanged += inspector.UpdateComment;
        var host = new BrowserHost(view, inspector);
        view.KindChanged += UpdateToolbar;
        view.GroupCountsChanged += host.UpdateCounts;
        view.TargetAvailabilityChanged += () =>
        {
            if (view.SessionUnavailable) inspector.InvalidateSession();
            UpdateToolbar();
        };
        inspector.SessionLost += view.ReportSessionLost;
        host.NavigationChanged = (_, _) =>
        {
            if (closing || updatingSearch || connection != selected) return;
            if (host.TreeSelection) pages.Navigation = new(Target(profile), connection.SessionId);
            UpdateToolbar();
            if (nodes.TryGetValue(profile.Id, out var row))
                SetProfileHighlight(row, row.IsSelected && !host.TreeSelection);
        };
        view.Navigation.AddHandler(TreeView.SelectedItemChangedEvent, host.NavigationChanged);
        browsers.Add(connection, host);
        view.ProjectionChanged += ProjectSearch;
        view.NavigationRequested += () =>
        {
            if (searching && !updatingSearch && selected != connection && !closing && !offline &&
                active.GetValueOrDefault(profile.Id) == connection)
                Activate(connection);
        };
        view.ScopeActivated += () =>
        {
            if (!closing && selected == connection) tabs.SelectedItem = objects;
        };
        view.SelectionChanged += target =>
        {
            host.Selection = target;
            if (closing || connection != selected) return;
            host.ShowSelection(tabs.SelectedItem != objects);
        };
        view.OpenRequested += async target =>
        {
            if (closing || connection != selected || target.SessionId != connection.SessionId) return;
            if (target.Kind is MetadataKind.Table or MetadataKind.View) return;
            try
            {
                var raw = await connection.Metadata.GetDdlAsync(target, Token);
                var snapshot = await Task.Run(() => DefinitionSnapshot.Create(raw, profile.Fields.Driver), Token);
                if (!closing && selected == connection && host.Selection == target)
                    DefinitionPane.Open(this, snapshot, profile.Name);
            }
            catch (Exception error)
            {
                if (error is MetadataException { Code: "session.not_found" }) view.ReportSessionLost();
                if (!closing && selected == connection && host.Selection == target)
                    connectionMessage.Text = Text("inspector.note_read_failed");
            }
        };
        Activate(connection);
        await view.LoadAsync(Token);
    }

    private void SelectDisconnected(ProfileInfo profile)
    {
        if (selected != null) browsers[selected].Inspector.SetVisible(false);
        selected = null;
        pages.Navigation = new(Target(profile), null);
        pages.ObjectsScope = null;
        UpdateToolbar();
        explorer.Content = null;
        objects.Content = LabelFor("objects_page.empty_body_startup");
        Panes.Inspector.Content = Panes.EmptyInspector;
        tabs.SelectedItem = objects;
        if (searching) ProjectSearch();
    }

    private void Activate(WorkspaceConnection connection)
    {
        if (!browsers.TryGetValue(connection, out var host)) return;
        if (selected != null && selected != connection) browsers[selected].Inspector.SetVisible(false);
        selected = connection;
        pages.Navigation = pages.ObjectsScope = new(Target(connection.Profile), connection.SessionId);
        if (!searching) explorer.Content = host.View.Navigation;
        objects.Content = host.View.Objects;
        Panes.Inspector.Content = host.Inspector;
        tabs.SelectedItem = objects;
        if (!nodes[connection.Profile.Id].IsSelected) nodes[connection.Profile.Id].IsSelected = true;
        SetProfileHighlight(nodes[connection.Profile.Id], !host.TreeSelection);
        UpdateToolbar();
        host.Inspector.SetVisible(Panes.InspectorVisible);
        host.ShowSelection();
        if (searching) ProjectSearch();
    }

    private void RetireBrowser(WorkspaceConnection connection)
    {
        if (!browsers.TryGetValue(connection, out var host)) return;
        if (selected == connection) SelectDisconnected(connection.Profile);
        browsers.Remove(connection);
        host.Dispose();
        ProjectSearch();
    }
}

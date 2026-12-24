using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;
using Sqarvo.Core.Workspace;
using Sqarvo.Desktop.Browser;
using Sqarvo.Infrastructure.Metadata;
using Sqarvo.Infrastructure.Rpc;

namespace Sqarvo.Desktop.Views;

public partial class MainWindow
{
    private Button? queryAction;
    private MenuItem? queryMenu;
    private ToolbarTargets? displayedTargets;

    // The workspace command owns the binding and session identities. These additional
    // scopes describe what the Windows controls will actually do, including during a prompt.
    private sealed record ToolbarTargets(CommandTarget Command, ConnectionTarget? Query,
        ConnectionTarget? Workspace, ConnectionTarget? Objects, ConnectionTarget? Navigation,
        BrowserView? Browser, bool ConnectionOnly, bool Available)
    {
        internal bool UnknownSchema => Query is { DriverId: "postgresql" or "sqlserver", Schema: null };
        internal bool SameScope => Available && !ConnectionOnly && !UnknownSchema && Query is { Database: not null } &&
            Query == Workspace && (Objects == null || Query == Objects) &&
            (Navigation == null || Query == Navigation);
    }

    private bool CurrentProfile(ConnectionTarget target) =>
        profiles.TryGetValue(target.ProfileId, out var profile) && profile.Revision == target.Revision &&
        profile.Fields.Driver == target.DriverId;

    // ConnectAsync sends the saved profile unchanged. It does not select the browser's
    // catalog or schema. A new SQLite file connection opens main, never an attached catalog.
    private static ConnectionTarget ProfileScope(ProfileInfo profile)
    {
        var fields = profile.Fields;
        string? database = fields.Database.Length == 0 ? null : fields.Database;
        if (fields.Driver == "sqlite") database = fields.Path == ":memory:" ? null : "main";
        return Target(profile) with { Database = database };
    }

    private static ConnectionTarget? BrowseScope(WorkspaceConnection connection, MetadataObject? item)
    {
        if (item == null || item.SessionId != connection.SessionId) return null;
        var database = item.Kind == MetadataKind.Catalog ? item.Name : item.Catalog;
        var schema = item.Kind == MetadataKind.Schema ? item.Name : item.Schema;
        return Target(connection.Profile) with
        {
            Database = database.Length == 0 ? null : database,
            Schema = schema.Length == 0 ? null : schema
        };
    }

    private BrowserView? LiveBrowser()
    {
        if (selected is not { } connection || NavigationBrowser() is not { SessionUnavailable: false } view ||
            active.GetValueOrDefault(connection.Profile.Id) != connection ||
            pages.ObjectsScope is not { } scope || scope.BrowseSessionId != connection.SessionId ||
            scope.Target != Target(connection.Profile) || !CurrentProfile(scope.Target) ||
            pages.Backend is not { } backend ||
            pages.FindBrowseSession(backend, connection.SessionId) is not { } registration)
            return null;
        return registrations.GetValueOrDefault(connection) == registration ? view : null;
    }

    private ToolbarTargets CaptureToolbarTargets()
    {
        var command = pages.CaptureTarget();
        bool available = !offline && command.Status == CommandStatus.Allowed;
        ConnectionTarget? query = null, objectsScope = null, navigation = null, workspace = null;
        if (command.Target is { } target)
        {
            available &= CurrentProfile(target);
            query = available ? ProfileScope(profiles[target.ProfileId]) : target;
        }
        var browser = LiveBrowser();
        if (selected is { } connection && browser != null)
        {
            objectsScope = BrowseScope(connection, browser.ObjectsNamespace);
            if (pages.Navigation != null)
            {
                navigation = BrowseScope(connection, browser.NavigationReference);
                available &= !browser.NavigationUnavailable;
            }
        }
        if (pages.Active == pages.Objects) workspace = objectsScope;
        else if (pages.Active.Target is { } bound && CurrentProfile(bound) &&
            drafts.TryGetValue(pages.Active, out var draft) && draft.Session is { } session &&
            Target(session.Profile) == bound && pages.Active.Session == new SessionIdentity(session.ConnectionId, session.SessionId))
            workspace = ProfileScope(session.Profile);

        if (command.BrowseSessionId != null)
            available &= browser != null && selected != null && selected.SessionId == command.BrowseSessionId &&
                command.Target == Target(selected.Profile);
        else if (command.Target != null)
            available &= workspace != null;

        // A different or unbound draft cannot browse the selected connection's categories.
        if (editing || pages.Active != pages.Objects && workspace?.ProfileId != selected?.Profile.Id)
            browser = null;
        return new(command, query, workspace, browser == null ? null : objectsScope, navigation,
            browser, pages.Navigation != null && navigation == null, available);
    }

    private string TargetText(ConnectionTarget target, bool available = true)
    {
        var name = Text("object_tree.connections");
        if (profiles.TryGetValue(target.ProfileId, out var profile))
        {
            name = profile.Name;
            if (profiles.Values.Any(other => other.Id != profile.Id && other.Name == name))
                name += $" ({profile.Id})";
        }
        if (target.Database != null) name += " / " + target.Database;
        if (target.Schema != null) name += " / " + target.Schema;
        return Text(available ? "shell.target" : "shell.target_unavailable").Replace("{target}", name);
    }

    private static void Describe(FrameworkElement element, string text)
    {
        element.ToolTip = text;
        AutomationProperties.SetHelpText(element, text);
    }

    private void UpdateTargetHint(ToolbarTargets targets)
    {
        if (queryAction == null || queryMenu == null)
        {
            CommandTarget.Visibility = Visibility.Collapsed;
            return;
        }
        var target = targets.Available ? targets.Query : targets.Navigation ?? targets.Query;
        var query = target is { } scope ? TargetText(scope, targets.Available) :
            Text(targets.Available ? "shell.target_unbound" : "object_tree.target_unavailable");
        if (targets.Available && targets.Query is { Database: null })
            query += " · " + Text("shell.target_connection_only");
        else if (targets.Available && targets.ConnectionOnly)
            query += " · " + Text("shell.layout_navigation") + " · " + Text("shell.target_connection_only");
        if (targets.Available && targets.UnknownSchema)
            query += " · " + Text("shell.target_schema_unspecified");
        var help = Text("shell.tooltip_new_query") + "\n" + query;
        Describe(queryAction, help);
        Describe(queryMenu, help);
        if (tabs.Template?.FindName("AddQuery", tabs) is Button add) Describe(add, help);

        var summary = targets.Query == null ? query : Text("shell.toolbar_new_query") + " · " + query;
        if (targets.Available && targets.Objects is { } browse && browse != targets.Query)
            summary += "   ·   " + AutomationProperties.GetName(objects) + " · " + TargetText(browse);
        if (targets.Available && targets.Navigation is { } nav && nav != targets.Query && nav != targets.Objects)
            summary += "   ·   " + Text("shell.layout_navigation") + " · " + TargetText(nav);
        displayedTargets = targets;
        ShowTargetHint(summary, !targets.SameScope);
    }

    private void ShowTargetHint(string summary, bool visible)
    {
        CommandTarget.Text = summary;
        AutomationProperties.SetName(CommandTarget, Text("shell.target_name"));
        AutomationProperties.SetLiveSetting(CommandTarget, AutomationLiveSetting.Polite);
        Describe(CommandTarget, summary);
        CommandTarget.Visibility = visible ? Visibility.Visible : Visibility.Collapsed;
    }

    private Func<string, bool>? TargetConfirmation(string action)
    {
        var label = CommandTarget;
        if (!label.IsVisible || label.TextWrapping == TextWrapping.Wrap) return null;
        var line = new FormattedText(label.Text, label.Language.GetSpecificCulture(), label.FlowDirection,
            new Typeface(label.FontFamily, label.FontStyle, label.FontWeight, label.FontStretch),
            label.FontSize, label.Foreground, VisualTreeHelper.GetDpi(label).PixelsPerDip);
        if (line.WidthIncludingTrailingWhitespace <= label.ActualWidth - label.Padding.Left - label.Padding.Right)
            return null;
        return text => MessageBox.Show(this, text, Text(action), MessageBoxButton.OKCancel,
            MessageBoxImage.Question, MessageBoxResult.Cancel) == MessageBoxResult.OK;
    }

    private bool CheckTarget(ToolbarTargets captured, Func<string, bool>? confirm)
    {
        if (closing || editing || offline) return false;
        if (captured.Available && captured == displayedTargets)
        {
            if (confirm == null) return true;
            if (!confirm(CommandTarget.Text)) return false;
            if (!closing && !editing && !offline && captured == CaptureToolbarTargets()) return true;
        }
        UpdateToolbar();
        if (displayedTargets is { Available: true })
            ShowTargetHint(Text("object_tree.target_unavailable") + " · " + CommandTarget.Text, true);
        return false;
    }
}

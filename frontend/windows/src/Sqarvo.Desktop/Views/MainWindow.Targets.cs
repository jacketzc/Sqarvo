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
    private string emptyPageKey = "shell.title_not_connected";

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
        if (browser == null) objectsScope = null;
        // Keep the failed session's breadcrumb for disclosure only. Never restore its browser.
        if (!available && selected is { } lost && command.BrowseSessionId == lost.SessionId &&
            command.Target == Target(lost.Profile) && NavigationBrowser() is { SessionUnavailable: true } failed)
            objectsScope = BrowseScope(lost, failed.ObjectsNamespace);
        return new(command, query, workspace, objectsScope, navigation,
            browser, pages.Navigation != null && navigation == null, available);
    }

    private string TargetText(ConnectionTarget target, bool available = true, ProfileInfo? profile = null)
    {
        var name = Text("object_tree.connections");
        profile ??= profiles.GetValueOrDefault(target.ProfileId);
        if (profile != null)
        {
            name = profile.Name;
            if (DuplicateName(profile))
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

    // Full disclosure is derived from the command, never reconstructed from visible text.
    private sealed record TargetCopy(string Query, string Details, string Local, bool RequiresProfileRow);

    private TargetCopy TargetDescription(ToolbarTargets targets)
    {
        var target = targets.Available ? targets.Query : targets.Navigation ?? targets.Query;
        var query = target is { } scope ? TargetText(scope, targets.Available) :
            Text(targets.Available ? "shell.target_unbound" : "object_tree.target_unavailable");
        if (targets.Available && targets.Query is { Database: null })
            query += " · " + Text("shell.target_connection_only");
        else if (targets.Available && targets.ConnectionOnly)
            query += " · " + Text("shell.layout_navigation") + " · " + Text("shell.target_connection_only");
        if (targets.Available && targets.UnknownSchema)
            query += " · " + Text("shell.target_schema_unspecified");

        var details = targets.Query == null ? query : Text("shell.toolbar_new_query") + " · " + query;
        var local = targets.Available ? details : query;
        if (targets.Objects is { } browse && browse != target)
        {
            var browseText = Text("shell.target_objects").Replace("{target}", TargetText(browse, targets.Available));
            details += "\n" + browseText;
            if (targets.Available && pages.Active != pages.Objects) local += " · " + browseText;
        }
        if (targets.Available && targets.Navigation is { } nav && nav != targets.Query && nav != targets.Objects)
        {
            var selection = Text("shell.layout_navigation") + " · " + TargetText(nav);
            details += "\n" + selection;
            local += " · " + selection;
        }
        if (targets.Available && targets.Workspace is { } bound && bound != targets.Query &&
            drafts.TryGetValue(pages.Active, out var draft))
            details += "\n" + Caption(draft.Model) + " · " + TargetText(bound);

        if (targets.SameScope) return new(query, details, "", false);
        if (targets.Available && !targets.ConnectionOnly && !targets.UnknownSchema &&
            targets.Query is { Database: { } database } source && targets.Objects is { Database: { } catalog } path &&
            (targets.Navigation == null || targets.Navigation == path) && catalog != database &&
            source with { Database = catalog } == path)
        {
            var uses = Text("shell.target_new_query_uses").Replace("{database}", database);
            // On a draft the binding itself identifies the profile. Never borrow an inactive
            // Objects breadcrumb or repeat its long profile name in the same row.
            if (pages.Active != pages.Objects && targets.Workspace == source)
                return new(query, details, uses + " · " + Text("shell.target_objects").Replace("{target}", catalog), false);
            // Clearing navigation keeps ObjectsScope but removes the active profile marker.
            if (pages.Active == pages.Objects && targets.Navigation == path && !DuplicateName(profiles[source.ProfileId]))
                return new(query, details, uses, true);
        }

        return new(query, details, local, false);
    }

    private bool DuplicateName(ProfileInfo profile) =>
        profiles.Values.Any(other => other.Id != profile.Id && other.Name == profile.Name);

    private TextBlock? LocalTarget() => drafts.TryGetValue(pages.Active, out var draft)
        ? draft.TargetHint : objects.Content is ObjectsPanel panel ? panel.TargetHint : objects.Content as TextBlock;

    private void UpdateTargetHint(ToolbarTargets targets)
    {
        if (queryAction == null || queryMenu == null) return;
        var copy = TargetDescription(targets);
        var help = Text("shell.tooltip_new_query") + "\n" + copy.Query;
        Describe(queryAction, help);
        Describe(queryMenu, help);
        if (tabs.Template?.FindName("AddQuery", tabs) is Button add) Describe(add, help);

        // Keep the reference across harmless refreshes. A change and restoration during
        // a modal prompt must still invalidate the original authorization.
        if (displayedTargets != targets) displayedTargets = targets;
        ShowTargetHint(copy);
    }

    private string LocalText(TextBlock label, TargetCopy copy) =>
        label == objects.Content ? copy.Local + " · " + Text(emptyPageKey) : copy.Local;

    private void ShowTargetHint(TargetCopy copy)
    {
        if (LocalTarget() is not { } label) return;
        var text = LocalText(label, copy);
        label.Text = text.ReplaceLineEndings(" ");
        AutomationProperties.SetAutomationId(label, "shell.toolbar.target");
        AutomationProperties.SetName(label, Text("shell.target_name"));
        AutomationProperties.SetLiveSetting(label, AutomationLiveSetting.Polite);
        Describe(label, text.Length == 0 ? "" : copy.Details);
        label.Visibility = text.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
    }

    private static bool Fits(TextBlock label)
    {
        if (!label.IsMeasureValid || !label.IsArrangeValid ||
            label.ActualWidth <= 0 || label.ActualHeight <= 0 || label.Text.Length == 0)
            return false;
        var line = new FormattedText(label.Text, label.Language.GetSpecificCulture(), label.FlowDirection,
            new Typeface(label.FontFamily, label.FontStyle, label.FontWeight, label.FontStretch),
            label.FontSize, label.Foreground, VisualTreeHelper.GetDpi(label).PixelsPerDip);
        if (line.WidthIncludingTrailingWhitespace > label.ActualWidth - label.Padding.Left - label.Padding.Right)
            return false;

        // IsVisible also holds for rows scrolled out of the connections viewport.
        var bounds = new Rect(label.RenderSize);
        for (Visual? visual = label; visual != null; visual = VisualTreeHelper.GetParent(visual) as Visual)
        {
            if (VisualTreeHelper.GetClip(visual) is not { } clip) continue;
            var region = visual == label ? bounds : label.TransformToAncestor(visual).TransformBounds(bounds);
            if (!clip.Bounds.Contains(region)) return false;
        }
        return true;
    }

    private bool NeedsConfirmation(ToolbarTargets targets, TargetCopy copy,
        Func<TextBlock, (bool Visible, bool Complete)> read)
    {
        bool FullyShown(TextBlock part) => read(part) is (true, true);
        if (targets.SameScope) return false;
        if (LocalTarget() is not { } label || label.Text != LocalText(label, copy) || !FullyShown(label)) return true;
        if (pages.Active == pages.Objects && targets.Objects is { } browse)
        {
            var path = string.Join(" / ", new[] { browse.Database, browse.Schema }.Where(part => part != null));
            if (objects.Content is not ObjectsPanel panel || !FullyShown(panel.Scope) ||
                !panel.Scope.Text.StartsWith(path + " ", StringComparison.Ordinal)) return true;
        }
        if (copy.RequiresProfileRow)
        {
            // A subtree selection suppresses the profile marker without clearing IsSelected.
            // With multiple online profiles, the catalog names alone cannot identify the owner.
            if (active.Count != 1 || selected == null ||
                !nodes.TryGetValue(selected.Profile.Id, out var node) || !node.IsSelected ||
                node.Header is not DockPanel header || !header.Children.OfType<TextBlock>().Any(name =>
                    name.Text == selected.Profile.Name && FullyShown(name))) return true;
        }
        return drafts.TryGetValue(pages.Active, out var draft) && targets.Workspace is { } bound &&
            (draft.Status.Text != TargetText(bound) || !FullyShown(draft.Status));
    }

    private Func<string, bool> TargetConfirmation(string action) =>
        text => MessageBox.Show(this, text, Text(action), MessageBoxButton.OKCancel,
            MessageBoxImage.Question, MessageBoxResult.Cancel) == MessageBoxResult.OK;

    private bool CheckTarget(ToolbarTargets captured, Func<string, bool> confirm)
    {
        if (closing || editing || offline) return false;
        var shown = displayedTargets;
        if (captured.Available && captured == shown)
        {
            var copy = TargetDescription(captured);
            if (!NeedsConfirmation(captured, copy, static label =>
                label.IsVisible ? (true, Fits(label)) : (false, false))) return true;
            if (!confirm(copy.Details) || closing || editing || offline) return false;
            if (ReferenceEquals(shown, displayedTargets) && captured == CaptureToolbarTargets() &&
                copy == TargetDescription(captured)) return true;
        }
        UpdateToolbar();
        if (displayedTargets is { Available: true } current)
        {
            var copy = TargetDescription(current);
            var warning = Text("object_tree.target_unavailable");
            ShowTargetHint(copy with
            {
                Local = copy.Local.Length == 0 ? warning : warning + " · " + copy.Local,
                Details = warning + "\n" + copy.Details
            });
        }
        return false;
    }
}

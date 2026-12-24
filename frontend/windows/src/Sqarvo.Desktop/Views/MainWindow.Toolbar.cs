using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Media;
using Sqarvo.Core.Workspace;
using Sqarvo.Desktop.Browser;
using Sqarvo.Infrastructure.Metadata;

namespace Sqarvo.Desktop.Views;

public partial class MainWindow
{
    private readonly List<(MetadataKind Kind, string Name, Button Button)> categories = [];

    private static Button ToolbarAction(string action, string icon)
    {
        var button = ActionButton("shell.toolbar." + action, "shell.toolbar_" + action);
        button.SetResourceReference(ToolTipProperty, "shell.tooltip_" + action);
        var glyph = new ContentControl { Focusable = false, VerticalAlignment = VerticalAlignment.Center };
        glyph.SetResourceReference(ContentProperty, icon);
        glyph.SetResourceReference(MarginProperty, "gap_sm_end");
        var text = new TextBlock { VerticalAlignment = VerticalAlignment.Center };
        text.SetResourceReference(TextBlock.TextProperty, "shell.toolbar_" + action);
        button.Content = new StackPanel { Orientation = Orientation.Horizontal, Children = { glyph, text } };
        ToolBar.SetOverflowMode(button, OverflowMode.Never);
        return button;
    }

    private void SetupCategories()
    {
        Commands.Items.Add(new Separator());
        foreach (var (kind, name) in new[]
        {
            (MetadataKind.Table, "tables"), (MetadataKind.View, "views"),
            (MetadataKind.Function, "functions"), (MetadataKind.Procedure, "procedures"),
            (MetadataKind.Trigger, "triggers")
        })
        {
            var button = ActionButton("shell.toolbar." + name, "shell.kind_" + name);
            ToolTipService.SetShowOnDisabled(button, true);
            button.Click += async (_, _) =>
            {
                if (CurrentBrowser() is { } browser) await browser.ActivateKindAsync(kind);
            };
            categories.Add((kind, name, button));
            Commands.Items.Add(button);
        }
        UpdateToolbar();
    }

    private BrowserView? NavigationBrowser() =>
        !closing && !offline && selected != null && browsers.TryGetValue(selected, out var host) ? host.View : null;

    private BrowserView? CurrentBrowser()
    {
        if (editing || selected == null) return null;
        // Never direct a draft's toolbar at an unrelated browsing session.
        if (tabs.SelectedItem != objects &&
            (!drafts.TryGetValue(pages.Active, out var draft) || draft.Session?.Profile.Id != selected.Profile.Id))
            return null;
        return NavigationBrowser();
    }

    private void UpdateToolbar()
    {
        navigationMore.IsEnabled = !closing && !editing && !offline;
        collapseAll.Visibility = NavigationBrowser() == null ? Visibility.Collapsed : Visibility.Visible;
        collapseAll.IsEnabled = navigationMore.IsEnabled;
        var browser = CurrentBrowser();
        var available = browser?.AvailableKinds.ToHashSet();
        Button? activeCategory = null;
        foreach (var (kind, name, button) in categories)
        {
            bool supported = available?.Contains(kind) == true;
            bool current = supported && tabs.SelectedItem == objects && browser?.ActiveKind == kind;
            button.Visibility = supported || (available is not { Count: > 0 } && kind is MetadataKind.Table or MetadataKind.View)
                ? Visibility.Visible : Visibility.Collapsed;
            button.IsEnabled = supported;
            button.SetResourceReference(ToolTipProperty, supported ? "shell.tooltip_kind_" + name :
                browser == null ? "object_tree.target_connection_required" : "object_tree.target_database_required");
            if (current)
            {
                activeCategory = button;
                button.SetResourceReference(BackgroundProperty, "display.accent");
            }
            else button.Background = Brushes.Transparent;
            button.SetResourceReference(ForegroundProperty, current ? "brand.onMid" : "display.foreground");
        }
        Commands.Tag = activeCategory;
        // Ctrl+T, the toolbar and the tab strip prioritize the navigation target.
        // The active draft's own connection stays visible on its local command row.
        var command = pages.CaptureTarget();
        CommandTarget.Text = "";
        if (!offline && command.Target is { } target)
        {
            profiles.TryGetValue(target.ProfileId, out var profile);
            bool valid = profile != null && profile.Revision == target.Revision &&
                profile.Fields.Driver == target.DriverId;
            var key = valid && command.Status == CommandStatus.Allowed ? "shell.target" : "shell.target_unavailable";
            CommandTarget.Text = Text(key).Replace("{target}", valid ? profile!.Name : Text("object_tree.connections"));
        }
        CommandTarget.ToolTip = CommandTarget.Text.Length == 0 ? null : CommandTarget.Text;
    }
}

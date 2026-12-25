using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Media;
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
        var separator = new Separator();
        ToolBar.SetOverflowMode(separator, OverflowMode.Never);
        Commands.Items.Add(separator);
        foreach (var (kind, name) in new[]
        {
            (MetadataKind.Table, "tables"), (MetadataKind.View, "views"),
            (MetadataKind.Function, "functions"), (MetadataKind.Procedure, "procedures"),
            (MetadataKind.Trigger, "triggers")
        })
        {
            var button = ActionButton("shell.toolbar." + name, "shell.kind_" + name);
            ToolTipService.SetShowOnDisabled(button, true);
            button.Click += async (_, _) => await RequestCategoryAsync(kind, TargetConfirmation("shell.kind_" + name));
            categories.Add((kind, name, button));
            Commands.Items.Add(button);
        }
        UpdateToolbar();
    }

    private Task RequestCategoryAsync(MetadataKind kind, Func<string, bool> confirm)
    {
        var targets = CaptureToolbarTargets();
        if (targets.Browser is not { } browser || targets.Objects == null ||
            !browser.AvailableKinds.Contains(kind) || !CheckTarget(targets, confirm))
            return Task.CompletedTask;
        return browser.ActivateKindAsync(kind);
    }

    private BrowserView? NavigationBrowser() =>
        !closing && !offline && selected != null && browsers.TryGetValue(selected, out var host) ? host.View : null;

    private void UpdateCollapseAction()
    {
        bool available = searching
            ? browsers.Values.Any(host => host.View.HasProjectedBranches)
            : NavigationBrowser() != null;
        collapseAll.Visibility = available ? Visibility.Visible : Visibility.Collapsed;
        collapseAll.IsEnabled = available && navigationMore.IsEnabled;
    }

    private void UpdateToolbar()
    {
        navigationMore.IsEnabled = !closing && !editing && !offline && pages.Backend != null;
        search.Refresh.IsEnabled = !editing && NavigationBrowser() is { SessionUnavailable: false };
        search.Refresh.SetResourceReference(ToolTipProperty, search.Refresh.IsEnabled
            ? "object_tree.ctx_menu_refresh_connection" : "object_tree.target_connection_required");
        UpdateCollapseAction();
        var targets = CaptureToolbarTargets();
        // Never leave the overflow menu open with a previous target's actions.
        if (Commands.IsOverflowOpen && targets != displayedTargets) Commands.IsOverflowOpen = false;
        var browser = targets.Browser;
        var available = targets.Available && targets.Objects != null ? browser?.AvailableKinds.ToHashSet() : null;
        var browseTarget = targets.Objects == null ? null : TargetText(targets.Objects);
        Button? activeCategory = null;
        foreach (var (kind, name, button) in categories)
        {
            bool supported = available?.Contains(kind) == true;
            bool current = supported && tabs.SelectedItem == objects && browser?.ActiveKind == kind;
            button.Visibility = supported || (available is not { Count: > 0 } && kind is MetadataKind.Table or MetadataKind.View)
                ? Visibility.Visible : Visibility.Collapsed;
            button.IsEnabled = supported;
            Describe(button, supported
                ? Text("shell.tooltip_kind_" + name) + "\n" + browseTarget
                : Text(!targets.Available ? "object_tree.target_unavailable" :
                    browser == null ? "object_tree.target_connection_required" : "object_tree.target_database_required"));
            if (current)
            {
                activeCategory = button;
                button.SetResourceReference(BackgroundProperty, "display.accent");
            }
            else button.Background = Brushes.Transparent;
            button.SetResourceReference(ForegroundProperty, current ? "brand.onMid" : "workspace.body");
        }
        Commands.Tag = activeCategory;
        UpdateTargetHint(targets);
    }
}

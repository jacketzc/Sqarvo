using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using Sqarvo.Core.Layout;
using Sqarvo.Desktop.Browser;
using Sqarvo.Infrastructure.Rpc;

namespace Sqarvo.Desktop.Views;

public partial class MainWindow
{
    private readonly NavigationSearch search = new();
    private bool searching;
    private bool updatingSearch;

    private void MountSearch(DockPanel navigation)
    {
        search.Mount(navigation);
        search.Box.TextChanged += (_, _) => ProjectSearch();
        search.Refresh.Click += async (_, _) =>
        {
            if (!editing && NavigationBrowser() is { SessionUnavailable: false } view)
                await view.LoadAsync(Token);
        };
        search.Box.PreviewKeyDown += async (_, e) =>
        {
            if (!search.Composing && e.Key == Key.F5 && Keyboard.Modifiers == ModifierKeys.None &&
                !editing && NavigationBrowser() is { SessionUnavailable: false } view)
            {
                e.Handled = true;
                await view.RefreshTreeAsync();
            }
        };
        PreviewKeyDown += SearchKeys;
        ProjectSearch();
    }

    private void SearchKeys(object sender, KeyEventArgs e)
    {
        if (closing || search.Composing || e.Key != Key.F || !search.Box.IsEnabled ||
            Keyboard.Modifiers is not (ModifierKeys.Control or (ModifierKeys.Control | ModifierKeys.Shift)))
            return;
        // Let native editor find commands own Ctrl+F in SQL and read-only editors.
        for (var source = e.OriginalSource as DependencyObject; source is System.Windows.Media.Visual;
            source = System.Windows.Media.VisualTreeHelper.GetParent(source))
            if (source is ICSharpCode.AvalonEdit.TextEditor) return;
        TextBox box = search.Box;
        if (Keyboard.Modifiers.HasFlag(ModifierKeys.Shift))
        {
            if (tabs.SelectedItem != objects || objects.Content is not ObjectsPanel panel) return;
            box = panel.Filter;
        }
        else if (Panes.Navigation.Visibility != Visibility.Visible) Panes.Toggle(Side.Navigation);
        if (box.Focus())
        {
            box.SelectAll();
            e.Handled = true;
        }
    }

    private static bool Matches(ProfileInfo profile, string term)
    {
        var fields = profile.Fields;
        // ProfileInfo.Name prefers the alias. Also match ConnectionDraft.DefaultName
        // without including the directory or any connection credentials.
        var name = fields.Driver == "sqlite" ? System.IO.Path.GetFileName(fields.Path) :
            $"{fields.Username}@{fields.Host}" + (fields.Database == "" ? "" : "/" + fields.Database);
        return profile.Name.Contains(term, StringComparison.OrdinalIgnoreCase) ||
            fields.Alias.Contains(term, StringComparison.OrdinalIgnoreCase) ||
            name.Contains(term, StringComparison.OrdinalIgnoreCase);
    }

    // Keep the real browser trees and their identity-bound commands. While filtering,
    // each is hosted under its own profile instead of the single active explorer slot.
    private void ProjectSearch()
    {
        if (updatingSearch || closing) return;
        updatingSearch = true;
        try
        {
            var term = search.Box.Text.Trim();
            bool any = connections.Items.Count != 0;
            search.Box.IsEnabled = any;
            search.Box.SetResourceReference(ToolTipProperty, any
                ? "object_tree.search_placeholder" : "object_tree.search_registry_empty_hint");
            bool wasSearching = searching;
            searching = term.Length != 0;
            if (!searching && !wasSearching) return;
            if (!wasSearching)
            {
                explorer.Content = null;
                explorer.Visibility = Visibility.Collapsed;
                connections.ClearValue(MaxHeightProperty);
            }
            bool matched = false;
            foreach (ProfileItem row in connections.Items)
            {
                var profile = row.Profile;
                bool own = searching && Matches(profile, term);
                var view = active.TryGetValue(profile.Id, out var connection) &&
                    browsers.TryGetValue(connection, out var host) ? host.View : null;
                view?.FilterLoaded(term, own);
                view?.SetNavigationCurrent(!searching || selected == connection);
                bool show = own || view?.Projection.Visible == true;
                matched |= own || view?.Projection.Matched == true;
                row.ShowResults(searching ? view?.Navigation : null);
                row.Visibility = !searching || show ? Visibility.Visible : Visibility.Collapsed;
            }
            if (!searching)
            {
                connections.SetResourceReference(MaxHeightProperty, "workspace_target_height");
                explorer.Content = NavigationBrowser()?.Navigation;
                explorer.Visibility = Visibility.Visible;
            }
            search.Report(searching, matched);
        }
        finally { updatingSearch = false; }
    }
}

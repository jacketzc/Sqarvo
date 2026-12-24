using System.Reflection;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Sqarvo.Core.Editor;
using Sqarvo.Core.Workspace;
using Sqarvo.Desktop.Display;
using Sqarvo.Infrastructure.Metadata;
using Sqarvo.Infrastructure.Rpc;
using Sqarvo.Services.V1;
using Sqarvo.Services.V1.Profiles;

// Exercise the real shell without Loaded, service startup, user profiles or desktop input.
internal static class ShellChecks
{
    public static async Task RunAsync(Window window, DisplayService display, MetadataReader reader)
    {
        const BindingFlags flags = BindingFlags.Instance | BindingFlags.NonPublic;
        var type = window.GetType();
        type.GetMethod("ShowWorkspace", flags)!.Invoke(window, null);
        var tabs = (TabControl)type.GetField("tabs", flags)!.GetValue(window)!;
        var toolbar = (ToolBar)window.FindName("Commands");
        Button Command(string id) => toolbar.Items.OfType<Button>()
            .Single(button => AutomationProperties.GetAutomationId(button) == id);
        var create = Command("shell.toolbar.new_query");
        if (Command("shell.toolbar.tables").IsEnabled || Command("shell.toolbar.views").IsEnabled)
            throw new InvalidOperationException("No target for toolbar kinds");
        var more = (Button)type.GetField("navigationMore", flags)!.GetValue(window)!;
        if (more.ContextMenu.Items.OfType<MenuItem>().Count() != 2 ||
            more.ContextMenu.Items.OfType<MenuItem>().Any(item => string.IsNullOrEmpty(AutomationProperties.GetName(item))))
            throw new InvalidOperationException("Navigation menu");
        if (AutomationProperties.GetName(create) != "New Query" ||
            AutomationProperties.GetName(Command("shell.toolbar.connect")) != "Connect")
            throw new InvalidOperationException("Toolbar command names");
        tabs.ApplyTemplate();
        var add = (Button)tabs.Template.FindName("AddQuery", tabs);
        if (add.Command == null || add.Command != create.Command)
            throw new InvalidOperationException("Shared new draft command");
        type.GetMethod("AddDraft", flags)!.Invoke(window, null);
        var draft = (TabItem)tabs.SelectedItem;
        var drafts = (System.Collections.IDictionary)type.GetField("drafts", flags)!.GetValue(window)!;
        var entry = drafts[draft.Tag]!;
        var editor = (ISqlEditor)entry.GetType().GetProperty("Buffer", flags)!.GetValue(entry)!;
        await editor.PasteAsync("select 1");
        editor.Select(0, 6);
        var selection = editor.Position;
        display.SetTheme("light");
        display.SetLanguage("zh");
        if (tabs.Items.Count != 2 || tabs.SelectedIndex != 1 ||
            AutomationProperties.GetName((TabItem)tabs.Items[1]) != "查询 1")
            throw new InvalidOperationException("Localized independent draft");
        if (!editor.IsCurrent(selection) || string.IsNullOrEmpty(AutomationProperties.GetItemStatus(draft)))
            throw new InvalidOperationException("Theme change lost draft state");
        var list = (ContextMenu)type.GetMethod("BuildTabList", flags)!.Invoke(window, null)!;
        ((MenuItem)list.Items[0]).RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        if (tabs.SelectedIndex != 0 || tabs.Items.Count != 2)
            throw new InvalidOperationException("Return to fixed Objects tab");
        ((MenuItem)list.Items[1]).RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        display.SetTheme("dark");
        if (tabs.SelectedItem != draft || !editor.Undo() || editor.Capture().Raw.Length != 0 ||
            !string.IsNullOrEmpty(AutomationProperties.GetItemStatus(draft)))
            throw new InvalidOperationException("Draft undo after returning to the tab");
        tabs.SelectedItem = tabs.Items[0];
        display.SetLanguage("en");
        Console.WriteLine("PASS shell toolbar, navigation menu, tab list, selection and undo across language and theme");

        // No client, store or database. The reader only has Host's in-memory RPC replies.
        object Make(Type t, params object?[] args) => Activator.CreateInstance(t,
            flags | BindingFlags.Public, null, args, null)!;
        Type ConnectionType(string name) => typeof(ProfileInfo).Assembly.GetType(
            "Sqarvo.Infrastructure.Connections." + name, true)!;
        WorkspaceConnection Synthetic(string alias, string id)
        {
            var saved = Make(ConnectionType("SavedConnection"), new ConnectionProfile
            {
                ProfileId = Guid.NewGuid().ToString(), Revision = 1, DisplayName = alias, FilePath = id + ".sqlite",
                Params = new ConnectionParams { DriverId = "sqlite", Host = id + ".sqlite" }
            });
            var info = (ProfileInfo)Make(typeof(ProfileInfo), saved);
            var session = Make(ConnectionType("ConnectionSession"), null, saved,
                new ConnectResponse { ConnectionId = id + "-connection", SessionId = id });
            type.GetMethod("AddProfile", flags)!.Invoke(window, [info]);
            return (WorkspaceConnection)Make(typeof(WorkspaceConnection), info, session, reader);
        }
        var connection = Synthetic("Navigation A", "fixture");
        var profile = connection.Profile;
        ((System.Collections.IDictionary)type.GetField("active", flags)!.GetValue(window)!).Add(profile.Id, connection);
        await (Task)type.GetMethod("CreateBrowserAsync", flags)!.Invoke(window, [connection])!;
        var navigation = (ContentControl)type.GetField("explorer", flags)!.GetValue(window)!;
        var size = (Size)window.FindResource("layout_reference_window");
        navigation.Measure(size);
        navigation.Arrange(new Rect(size));
        var tree = ((DockPanel)navigation.Content).Children.OfType<TreeView>().Single();
        var catalog = tree.Items.OfType<TreeViewItem>().Single();
        var tables = catalog.Items.OfType<TreeViewItem>().First();
        tables.IsSelected = true;
        if (tree.SelectedItem != tables) throw new InvalidOperationException("Select Tables");
        if (!Command("shell.toolbar.views").IsEnabled || Command("shell.toolbar.functions").IsEnabled)
            throw new InvalidOperationException("SQLite category capabilities");
        Command("shell.toolbar.views").RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        var rows = (DataGrid)((FrameworkElement)((TabItem)tabs.Items[0]).Content).FindName("Rows");
        for (int n = 0; n < 100 && rows.Items.Count == 0; n++) await Task.Delay(10);
        if (!tables.IsSelected || rows.Items.Count != 1 || !rows.Items[0].ToString()!.Contains("v_first"))
            throw new InvalidOperationException("Toolbar category did not preserve navigation");
        ((Button)type.GetField("collapseAll", flags)!.GetValue(window)!).RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        if (catalog.IsExpanded || !tables.IsSelected) throw new InvalidOperationException("Collapse navigation");
        ((MenuItem)more.ContextMenu.Items[0]).RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        if (tree.SelectedItem != null || rows.Items.Count != 1 || tabs.SelectedIndex != 0)
            throw new InvalidOperationException("Clear selection changed Objects");
        var pages = (TabWorkspace)type.GetField("pages", flags)!.GetValue(window)!;
        var bound = Synthetic("Draft B", "second");
        var model = (WorkspaceTab)draft.Tag;
        var target = new ConnectionTarget(bound.Profile.Id, bound.Profile.Revision, "sqlite");
        if (pages.Bind(model, target) != CommandStatus.Allowed ||
            !pages.Connected(model.Lease!, new(bound.ConnectionId, bound.SessionId), target))
            throw new InvalidOperationException("Synthetic binding");
        entry.GetType().GetField("Session", flags)!.SetValue(entry, bound);
        type.GetMethod("Activate", flags)!.Invoke(window, [connection]);
        tabs.SelectedItem = draft;
        var hint = (TextBlock)window.FindName("CommandTarget");
        void CheckTarget(ProfileInfo expected)
        {
            if (pages.CaptureTarget().Target?.ProfileId != expected.Id ||
                hint.Text != display.Text("shell.target").Replace("{target}", expected.Name))
                throw new InvalidOperationException("Toolbar target differs from new query target");
        }
        CheckTarget(profile);
        ((MenuItem)more.ContextMenu.Items[0]).RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        CheckTarget(bound.Profile);
        catalog.IsExpanded = true;
        tables.IsSelected = true;
        tabs.SelectedItem = draft;
        CheckTarget(profile);
        Console.WriteLine("PASS toolbar follows navigation A, bound draft B after clear and A after reselection");
        type.GetMethod("RetireBrowser", flags)!.Invoke(window, [connection]);
        Console.WriteLine("PASS shell SQLite categories, tree selection, collapse and clear without losing Objects");
    }
}

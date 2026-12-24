using System.Reflection;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Sqarvo.Desktop.Display;

// Exercise the real shell without Loaded, service startup, user profiles or desktop input.
internal static class ShellChecks
{
    public static void Run(Window window, DisplayService display)
    {
        const BindingFlags flags = BindingFlags.Instance | BindingFlags.NonPublic;
        var type = window.GetType();
        type.GetMethod("ShowWorkspace", flags)!.Invoke(window, null);
        var tabs = (TabControl)type.GetField("tabs", flags)!.GetValue(window)!;
        var toolbar = (ToolBar)window.FindName("Commands");
        Button Command(string id) => toolbar.Items.OfType<Button>()
            .Single(button => AutomationProperties.GetAutomationId(button) == id);
        var create = Command("shell.toolbar.new_query");
        if (AutomationProperties.GetName(create) != "New Query" ||
            AutomationProperties.GetName(Command("shell.toolbar.connect")) != "Connect")
            throw new InvalidOperationException("Toolbar command names");
        tabs.ApplyTemplate();
        var add = (Button)tabs.Template.FindName("AddQuery", tabs);
        if (add.Command == null || add.Command != create.Command)
            throw new InvalidOperationException("Shared new draft command");
        type.GetMethod("AddDraft", flags)!.Invoke(window, null);
        display.SetLanguage("zh");
        if (tabs.Items.Count != 2 || tabs.SelectedIndex != 1 ||
            AutomationProperties.GetName((TabItem)tabs.Items[1]) != "查询 1")
            throw new InvalidOperationException("Localized independent draft");
        var list = (ContextMenu)type.GetMethod("BuildTabList", flags)!.Invoke(window, null)!;
        ((MenuItem)list.Items[0]).RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
        if (tabs.SelectedIndex != 0 || tabs.Items.Count != 2)
            throw new InvalidOperationException("Return to fixed Objects tab");
        display.SetLanguage("en");
        Console.WriteLine("PASS shell toolbar, tab list, independent draft and live language");
    }
}

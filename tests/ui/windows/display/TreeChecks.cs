using System;
using System.Linq;
using System.Reflection;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using Sqarvo.Desktop.Display;
using Sqarvo.Desktop.Views;
using Sqarvo.Infrastructure.Rpc;
using Sqarvo.Services.V1;
using Sqarvo.Services.V1.Profiles;

// object_tree.tree.row.conn, object_tree.tree.row, object_tree.tree.row.expander.
// Detached BAML and synthetic profiles only. No Show, Loaded, backend or OS input.
internal static class TreeChecks
{
    private const BindingFlags Instance = BindingFlags.Instance | BindingFlags.NonPublic;
    private static int passed;

    private static void Check(bool condition, string action)
    {
        if (!condition) throw new InvalidOperationException(action);
        passed++;
    }

    [STAThread]
    public static int Main()
    {
        try
        {
            var app = new Application();
            bool contrast = false;
            using var display = new DisplayService(app, new(Language: "en"),
                () => new Rect(0, 0, 4096, 4096), () => contrast, () => "en");
            Profiles(display);
            foreach (string tier in new[] { "comfortable", "large", "compact" })
            {
                contrast = tier == "large";
                display.RefreshSystem();
                display.SetTheme(tier == "compact" ? "dark" : "light");
                Check(display.TrySetTier(tier), "select tier");
                Rows(display);
            }
            Console.WriteLine($"PASS tree navigation and profile accessibility ({passed})");
            return 0;
        }
        catch (Exception e)
        {
            Console.Error.WriteLine($"FAIL after {passed}: {e}");
            return 1;
        }
    }

    private static void Profiles(DisplayService display)
    {
        var shell = new MainWindow(display, null);
        void Invoke(string method, params object[] args) =>
            typeof(MainWindow).GetMethod(method, Instance)!.Invoke(shell, args);
        Invoke("ShowWorkspace");
        var list = (TreeView)typeof(MainWindow).GetField("connections", Instance)!.GetValue(shell)!;
        TreeViewItem Add(string name, string? id = null)
        {
            id ??= Guid.NewGuid().ToString();
            var saved = typeof(ProfileInfo).Assembly.GetType("Sqarvo.Infrastructure.Connections.SavedConnection", true)!;
            var raw = Activator.CreateInstance(saved, Instance | BindingFlags.Public, null,
                [new ConnectionProfile { ProfileId = id, DisplayName = name, Revision = 1,
                    FilePath = "fixture.sqlite", Params = new ConnectionParams { DriverId = "sqlite", Host = "fixture.sqlite" } }], null);
            Invoke("AddProfile", Activator.CreateInstance(typeof(ProfileInfo), Instance, null, [raw], null)!);
            return list.Items.OfType<TreeViewItem>().Single(i => AutomationProperties.GetAutomationId(i) == "profile." + id);
        }
        void Arrange(double width)
        {
            var available = new Size(width, 500);
            list.Measure(available);
            list.Arrange(new Rect(available));
            list.UpdateLayout();
        }
        var first = Add("Fixture");
        Arrange(500);
        Check(first.ToolTip == null && AutomationProperties.GetName(first) == "Fixture", "full name without echo");
        Arrange(60);
        Check(first.ToolTip is ToolTip { Content: "Fixture" }, "truncated name available");
        Arrange(30);
        Check(first.ToolTip is ToolTip { Content: "Fixture" }, "name still available when only the icon fits");
        Arrange(500);
        Check(first.ToolTip == null, "widen removes tooltip");
        var twin = Add("Fixture");
        Arrange(500);
        foreach (var item in new[] { first, twin })
        {
            string identity = $"Fixture ({((ProfileInfo)item.Tag).Id})";
            Check(item.ToolTip is ToolTip tip && Equals(tip.Content, identity) &&
                AutomationProperties.GetHelpText(item) == identity && AutomationProperties.GetName(item) == "Fixture",
                "identical names distinguished");
        }
        first.IsSelected = true;
        twin.IsSelected = true;
        Check(!first.IsSelected && twin.IsSelected, "switch profile");
        var renamed = Add("中文连接" + new string('x', 200), ((ProfileInfo)twin.Tag).Id);
        Arrange(500);
        string firstId = ((ProfileInfo)first.Tag).Id;
        Check(first.ToolTip == null && !AutomationProperties.GetHelpText(first).Contains(firstId), "rename duplicate");
        Check(renamed.ToolTip is ToolTip full && Equals(full.Content, AutomationProperties.GetName(renamed)) &&
            Equals(full.Content, ((ProfileInfo)renamed.Tag).Name), "long name survives rename");
        var duplicate = Add("Fixture");
        Invoke("RemoveProfile", duplicate.Tag);
        Check(first.ToolTip == null && !AutomationProperties.GetHelpText(first).Contains(firstId), "remove duplicate");
        Invoke("SetOnline", firstId, true);
        Check(AutomationProperties.GetItemStatus(first) == display.Text("object_tree.badge_connected"), "online status");
        Invoke("SetOnline", firstId, false);
        Check(AutomationProperties.GetItemStatus(first) == display.Text("object_tree.badge_disconnected"), "offline status");
    }

    private static void Rows(DisplayService display)
    {
        var tree = new TreeView();
        FocusManager.SetIsFocusScope(tree, true);
        int presses = 0;
        tree.Resources.MergedDictionaries.Add(new ResourceDictionary
        {
            Source = new Uri("/Sqarvo;component/Browser/BrowserStyles.xaml", UriKind.Relative)
        });
        TreeViewItem Row(string name)
        {
            var header = new DockPanel { Background = Brushes.Transparent };
            header.Children.Add(new TextBlock { Text = name });
            var row = new TreeViewItem { Header = header };
            AutomationProperties.SetName(row, name);
            header.PreviewMouseDown += (_, _) => { presses++; row.IsSelected = true; };
            return row;
        }
        var parent = Row("main");
        var child = Row("Tables");
        parent.Items.Add(child);
        tree.Items.Add(parent);
        parent.IsExpanded = true;
        var size = (Size)Application.Current.FindResource("layout_reference_window");
        tree.Measure(size);
        tree.Arrange(new Rect(size));
        parent.IsSelected = true;
        var toggle = (ToggleButton)parent.Template.FindName("Expander", parent);
        Check(!toggle.Focusable && !toggle.IsTabStop &&
            AutomationProperties.GetName(toggle) == display.Text("object_tree.toggle_branch"), "arrow accessibility");
        // Use runtime control bounds only to dispatch input to the detached row.
        var header = (FrameworkElement)child.Header;
        var point = header.TranslatePoint(new Point(0, header.ActualHeight / 2), child);
        point.X /= 2;
        Press(child, point);
        Check(child.IsSelected && !parent.IsSelected && presses == 1, "leading space reaches only child header");
        var end = header.TranslatePoint(new Point(header.ActualWidth, header.ActualHeight / 2), child);
        end.X = (end.X + child.ActualWidth) / 2;
        Press(child, end);
        Check(child.IsSelected && presses == 2, "trailing space reactivates selected item once");
        FocusManager.SetFocusedElement(tree, child);
        foreach (var routed in new[] { Mouse.MouseEnterEvent, Mouse.MouseLeaveEvent })
            parent.RaiseEvent(new MouseEventArgs(Mouse.PrimaryDevice, Environment.TickCount) { RoutedEvent = routed });
        display.SetTheme(display.Preferences.Theme == "dark" ? "light" : "dark");
        Check(FocusManager.GetFocusedElement(tree) == child && tree.SelectedItem == child && parent.IsExpanded,
            "pointer events and theme switch preserve logical focus, selection and expansion");
        var arrow = toggle.TranslatePoint(new Point(toggle.ActualWidth / 2, toggle.ActualHeight / 2), parent);
        Press(parent, arrow);
        Check(presses == 2 && child.IsSelected, "arrow press bypasses header");
        toggle.SetCurrentValue(ToggleButton.IsCheckedProperty, false);
        Check(!parent.IsExpanded, "native arrow collapses parent");
    }

    private static void Press(TreeViewItem row, Point point)
    {
        UIElement? hit = null;
        VisualTreeHelper.HitTest(row,
            element => element is UIElement { IsHitTestVisible: false } ?
                HitTestFilterBehavior.ContinueSkipSelfAndChildren : HitTestFilterBehavior.Continue,
            result =>
            {
                hit = (UIElement)result.VisualHit;
                return HitTestResultBehavior.Stop;
            }, new PointHitTestParameters(point));
        if (hit == null) throw new InvalidOperationException("missing row hit");
        hit.RaiseEvent(new MouseButtonEventArgs(Mouse.PrimaryDevice, Environment.TickCount, MouseButton.Left)
            { RoutedEvent = Mouse.PreviewMouseDownEvent });
    }
}

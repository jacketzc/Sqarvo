using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;

namespace Sqarvo.Desktop.Browser;

/// <summary>One native search editor per navigation pane, including the standalone browser.</summary>
internal sealed class NavigationSearch
{
    internal TextBox Box { get; } = new();
    internal Button Refresh { get; } = new();
    internal bool Composing { get; private set; }
    private readonly TextBlock status = new() { Visibility = Visibility.Collapsed,
        TextTrimming = TextTrimming.CharacterEllipsis };

    internal void Mount(DockPanel root)
    {
        var bar = new DockPanel();
        AutomationProperties.SetAutomationId(bar, "object_tree.search");
        bar.SetResourceReference(FrameworkElement.MarginProperty, "gap_sm_horizontal");
        DockPanel.SetDock(bar, Dock.Top);
        root.Children.Add(bar);
        var gap = new FrameworkElement();
        gap.SetResourceReference(FrameworkElement.HeightProperty, "gap_sm");
        DockPanel.SetDock(gap, Dock.Bottom);
        bar.Children.Add(gap);
        AutomationProperties.SetAutomationId(Refresh, "object_tree.refresh");
        Refresh.SetResourceReference(ContentControl.ContentProperty, "action.refresh");
        Refresh.SetResourceReference(FrameworkElement.WidthProperty, "icon_button_width");
        Refresh.SetResourceReference(FrameworkElement.HeightProperty, "objects_filter_height");
        Refresh.MinWidth = Refresh.MinHeight = 0;
        Refresh.Padding = default;
        Refresh.VerticalAlignment = VerticalAlignment.Center;
        Refresh.SetResourceReference(AutomationProperties.NameProperty, "object_tree.ctx_menu_refresh_connection");
        Refresh.SetResourceReference(FrameworkElement.ToolTipProperty, "object_tree.ctx_menu_refresh_connection");
        ToolTipService.SetShowOnDisabled(Refresh, true);
        DockPanel.SetDock(Refresh, Dock.Right);
        bar.Children.Add(Refresh);
        AutomationProperties.SetAutomationId(Box, "object_tree.search.box");
        Box.SetResourceReference(AutomationProperties.NameProperty, "object_tree.search_placeholder");
        Box.SetResourceReference(FrameworkElement.ToolTipProperty, "object_tree.search_placeholder");
        Box.SetResourceReference(FrameworkElement.StyleProperty, "BrowserSearch");
        Box.SetResourceReference(FrameworkElement.HeightProperty, "objects_filter_height");
        Box.SetResourceReference(FrameworkElement.MarginProperty, "gap_xs_end");
        ToolTipService.SetShowOnDisabled(Box, true);
        RegisterClear(Box, value => Composing = value);
        bar.Children.Add(Box);
        AutomationProperties.SetAutomationId(status, "object_tree.search.status");
        status.SetResourceReference(TextBlock.FontSizeProperty, "font_status");
        status.SetResourceReference(TextBlock.ForegroundProperty, "workspace.secondary");
        status.SetResourceReference(FrameworkElement.MarginProperty, "gap_sm_horizontal");
        AutomationProperties.SetLiveSetting(status, AutomationLiveSetting.Polite);
        DockPanel.SetDock(status, Dock.Bottom);
        root.Children.Add(status);
    }

    internal void Report(bool searching, bool matched)
    {
        status.Visibility = searching ? Visibility.Visible : Visibility.Collapsed;
        if (!searching) return;
        var key = matched ? "object_tree.search_local_scope" : "object_tree.search_local_empty";
        status.SetResourceReference(TextBlock.TextProperty, key);
        status.SetResourceReference(FrameworkElement.ToolTipProperty, key);
        status.SetResourceReference(AutomationProperties.NameProperty, key);
    }

    internal static void RegisterClear(TextBox box, Action<bool>? compositionChanged = null)
    {
        bool composing = false;
        void SetComposing(bool value)
        {
            composing = value;
            compositionChanged?.Invoke(value);
        }
        box.AddHandler(TextCompositionManager.PreviewTextInputStartEvent,
            new TextCompositionEventHandler((_, _) => SetComposing(true)), true);
        box.AddHandler(TextCompositionManager.PreviewTextInputUpdateEvent,
            new TextCompositionEventHandler((_, _) => SetComposing(true)), true);
        box.AddHandler(TextCompositionManager.PreviewTextInputEvent,
            new TextCompositionEventHandler((_, _) => SetComposing(false)), true);
        box.LostKeyboardFocus += (_, _) => SetComposing(false);
        box.AddHandler(Button.ClickEvent, new RoutedEventHandler((_, e) =>
        {
            if (e.OriginalSource is Button { Name: "Clear" }) Clear(e);
        }));
        box.PreviewKeyDown += (_, e) =>
        {
            if (!composing && e.Key == Key.Escape && Keyboard.Modifiers == ModifierKeys.None) Clear(e);
        };

        void Clear(RoutedEventArgs e)
        {
            if (!box.IsEnabled) return;
            e.Handled = true;
            // Move focus before clearing the text hides the button.
            if (!box.Focus()) FocusManager.SetFocusedElement(FocusManager.GetFocusScope(box), box);
            box.Clear();
        }
    }
}

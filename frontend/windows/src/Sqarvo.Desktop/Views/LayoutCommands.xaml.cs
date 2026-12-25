using System.Windows;
using System.Windows.Controls;
using Sqarvo.Core.Layout;

namespace Sqarvo.Desktop.Views;

public partial class LayoutCommands : UserControl
{
    private bool reflectingLayout;
    private WorkspacePanels? panels;

    public LayoutCommands() => InitializeComponent();

    internal void Attach(WorkspacePanels owner)
    {
        if (panels != null) panels.Arranged -= UpdateState;
        panels = owner;
        panels.Arranged += UpdateState;
        panels.Refresh();
    }

    private void UpdateState(PanelFrame frame, bool focused)
    {
        if (panels == null) return;
        // UIA TogglePattern changes checked state without invoking Click.
        reflectingLayout = true;
        try
        {
            Navigation.IsChecked = frame.Navigation > 0;
            Information.IsChecked = frame.Inspector > 0;
            FocusMode.IsChecked = focused;
        }
        finally { reflectingLayout = false; }
        FocusMode.SetResourceReference(ContentProperty, focused ? "layout.exit_focus" : "layout.focus");
        var preferences = panels.Preferences;
        Navigation.SetResourceReference(ToolTipProperty, focused ? "shell.layout_exit_focus" :
            preferences.Navigation && frame.Navigation == 0 ? "shell.layout_space" : "shell.layout_navigation");
        Information.SetResourceReference(ToolTipProperty, focused ? "shell.layout_exit_focus" :
            preferences.Inspector && frame.Inspector == 0 ? "shell.layout_space" : "shell.layout_inspector");
    }

    private void ToggleNavigation(object sender, RoutedEventArgs e)
    {
        if (!reflectingLayout) panels?.Toggle(Side.Navigation);
    }

    private void ToggleInspector(object sender, RoutedEventArgs e)
    {
        if (!reflectingLayout) panels?.Toggle(Side.Inspector);
    }

    private void ToggleFocus(object sender, RoutedEventArgs e)
    {
        if (!reflectingLayout) panels?.ToggleFocus();
    }

}

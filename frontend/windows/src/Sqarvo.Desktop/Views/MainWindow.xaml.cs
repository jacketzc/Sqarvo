using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using Sqarvo.Desktop.Display;
using Sqarvo.Infrastructure.Rpc;
using Sqarvo.Infrastructure.Settings;

namespace Sqarvo.Desktop.Views;

public partial class MainWindow : Window
{
    private readonly DisplayService display;
    private readonly WindowSettings? settings;
    private readonly CancellationTokenSource lifetime = new();
    private Task starting = Task.CompletedTask;
    private WorkspaceService? service;
    private bool closing;
    private bool drained;
    private IntPtr monitor;

    internal MainWindow(DisplayService display, WindowSettings? settings)
    {
        this.display = display;
        this.settings = settings;
        InitializeComponent();
        LayoutButtons.Attach(Panes);
        Panes.Restore(settings?.Panels ?? new());
        display.Changed += DisplayChanged;
        DisplayChanged(this, EventArgs.Empty);
        var preferred = (Size)FindResource("layout_reference_window");
        var work = WorkArea();
        Width = Math.Clamp(preferred.Width, MinWidth, work.Width);
        Height = Math.Clamp(preferred.Height, MinHeight, work.Height);
        Loaded += (_, _) =>
        {
            if (!closing && service == null && starting.IsCompleted) starting = StartAsync();
        };
        DpiChanged += (_, _) => Dispatcher.InvokeAsync(() => { if (!closing) display.RefreshSystem(); });
        LocationChanged += (_, _) =>
        {
            var next = MonitorFromWindow(new WindowInteropHelper(this).Handle, 2);
            if (next == monitor || closing) return;
            monitor = next;
            display.RefreshSystem();
        };
        Closing += Drain;
        PreviewKeyDown += DensityKey;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct MonitorInfo
    {
        internal int Size;
        internal int Left, Top, Right, Bottom;
        internal int WorkLeft, WorkTop, WorkRight, WorkBottom;
        internal int Flags;
    }

    [DllImport("user32.dll")]
    private static extern IntPtr MonitorFromWindow(IntPtr window, uint flags);

    [DllImport("user32.dll", EntryPoint = "GetMonitorInfoW")]
    private static extern bool GetMonitorInfo(IntPtr monitor, ref MonitorInfo info);

    internal Rect WorkArea()
    {
        var info = new MonitorInfo { Size = Marshal.SizeOf<MonitorInfo>() };
        var handle = new WindowInteropHelper(this).Handle;
        if (handle == IntPtr.Zero || !GetMonitorInfo(MonitorFromWindow(handle, 2), ref info))
            return SystemParameters.WorkArea;
        var dpi = VisualTreeHelper.GetDpi(this);
        return new Rect(0, 0, (info.WorkRight - info.WorkLeft) / dpi.DpiScaleX,
            (info.WorkBottom - info.WorkTop) / dpi.DpiScaleY);
    }

    private void DisplayChanged(object? sender, EventArgs e)
    {
        var work = WorkArea();
        MinWidth = Math.Min((double)FindResource("min_window_width"), Math.Max(0, work.Width - 32));
        MinHeight = Math.Min((double)FindResource("min_window_height"), Math.Max(0, work.Height - 48));
        var current = display.Preferences;
        foreach (MenuItem item in themeMenu.Items) item.IsChecked = (string)item.Tag == current.Theme;
        foreach (MenuItem item in languageMenu.Items) item.IsChecked = (string)item.Tag == current.Language;
        foreach (MenuItem item in densityMenu.Items)
        {
            var tier = (string)item.Tag;
            item.IsChecked = tier == current.Tier;
            item.IsEnabled = display.CanUseTier(tier);
            ToolTipService.SetShowOnDisabled(item, true);
            item.ToolTip = item.IsEnabled ? null : display.Text("shell.menu.tier_unavailable")
                .Replace("{tier}", display.Text("shell.menu.tier_" + tier));
        }
        Panes.Refresh();
    }

    private void ChooseDisplay(object sender, RoutedEventArgs args)
    {
        var item = (MenuItem)sender;
        var value = (string)item.Tag;
        if (item.Parent == themeMenu) display.SetTheme(value);
        else if (item.Parent == languageMenu) display.SetLanguage(value);
        else display.TrySetTier(value);
    }

    private void DensityKey(object sender, KeyEventArgs args)
    {
        if (Keyboard.Modifiers != ModifierKeys.Control) return;
        string[] tiers = ["compact", "comfortable", "large"];
        int index = Array.IndexOf(tiers, display.Preferences.Tier);
        int next = args.Key switch
        {
            Key.OemPlus or Key.Add => Math.Min(index + 1, tiers.Length - 1),
            Key.OemMinus or Key.Subtract => Math.Max(index - 1, 0),
            Key.D0 or Key.NumPad0 => 0,
            _ => -1
        };
        if (next < 0) return;
        display.TrySetTier(tiers[next]);
        args.Handled = true;
    }

    private void ResetLayout(object sender, RoutedEventArgs args) => Panes.Reset();

    private void RetryStartup(object sender, RoutedEventArgs args)
    {
        if (!closing && starting.IsCompleted && service == null) starting = StartAsync();
    }

    private async Task StartAsync()
    {
        Retry.Visibility = Visibility.Collapsed;
        Stage.SetResourceReference(TextBlock.TextProperty, "startup.loading_title");
        try
        {
            service = await WorkspaceService.StartAsync(lifetime.Token);
        }
        catch (OperationCanceledException) when (closing) { return; }
        catch (Exception)
        {
            if (closing) return;
            Stage.SetResourceReference(TextBlock.TextProperty, "shell.error_backend_title");
            Retry.Visibility = Visibility.Visible;
            return;
        }
        if (closing) return;
        ShowWorkspace();
        Startup.Visibility = Visibility.Collapsed;
    }

    private void ShowWorkspace()
    {
        var tree = new TreeView();
        var connections = new TreeViewItem { IsExpanded = true };
        connections.SetResourceReference(HeaderedItemsControl.HeaderProperty, "object_tree.connections");
        tree.Items.Add(connections);
        Panes.Navigation.Content = tree;

        var tabs = new TabControl();
        var page = new TabItem { Header = "Objects" };
        System.Windows.Automation.AutomationProperties.SetAutomationId(page, "objects.page");
        var hint = new TextBlock { HorizontalAlignment = HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center, TextWrapping = TextWrapping.Wrap };
        hint.SetResourceReference(TextBlock.TextProperty, "shell.title_not_connected");
        page.Content = hint;
        tabs.Items.Add(page);
        Panes.Workspace.Content = tabs;
        var identity = new TextBlock();
        identity.SetResourceReference(MarginProperty, "gap_lg_all");
        identity.SetResourceReference(TextBlock.TextProperty, "objects_page.empty_title");
        Panes.Inspector.Content = identity;
    }

    private void CloseWindow(object sender, ExecutedRoutedEventArgs args) => Close();

    private async void Drain(object? sender, CancelEventArgs args)
    {
        if (drained) return;
        args.Cancel = true;
        if (closing) return;
        closing = true;
        display.Changed -= DisplayChanged;
        IsEnabled = false;
        Startup.Visibility = Visibility.Visible;
        Retry.Visibility = Visibility.Collapsed;
        Stage.SetResourceReference(TextBlock.TextProperty, "startup.desc_stopping");
        lifetime.Cancel();
        await Task.Yield();
        try
        {
            await starting;
            if (service != null) await service.DisposeAsync();
        }
        catch (Exception)
        {
            System.Diagnostics.Trace.TraceError("Companion shutdown could not be confirmed.");
            Environment.ExitCode = 1;
        }
        finally
        {
            lifetime.Dispose();
            if (settings != null && !await settings.SaveAsync(display.Preferences, Panes.Preferences))
                System.Diagnostics.Trace.TraceWarning("Window preferences not saved.");
            drained = true;
            Close();
        }
    }
}

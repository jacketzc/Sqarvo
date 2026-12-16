using System.Windows;
using System.Windows.Input;

namespace Sqarvo.Desktop.Views;

public partial class MainWindow : Window
{
    public MainWindow()
    {
        InitializeComponent();
        var work = SystemParameters.WorkArea;
        // Logical work-area reserves from the shared shell.window contract.
        MinWidth = Math.Min((double)FindResource("min_window_width"), Math.Max(0, work.Width - 32));
        MinHeight = Math.Min((double)FindResource("min_window_height"), Math.Max(0, work.Height - 48));
        var preferred = (Size)FindResource("layout_reference_window");
        Width = Math.Clamp(preferred.Width, MinWidth, work.Width);
        Height = Math.Clamp(preferred.Height, MinHeight, work.Height);
    }

    private void CloseWindow(object sender, ExecutedRoutedEventArgs args) => Close();
}

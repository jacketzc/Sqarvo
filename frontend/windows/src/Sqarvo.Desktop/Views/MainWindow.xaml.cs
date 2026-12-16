using System.Windows;
using System.Windows.Input;

namespace Sqarvo.Desktop.Views;

public partial class MainWindow : Window
{
    public MainWindow() => InitializeComponent();

    private void CloseWindow(object sender, ExecutedRoutedEventArgs args) => Close();
}

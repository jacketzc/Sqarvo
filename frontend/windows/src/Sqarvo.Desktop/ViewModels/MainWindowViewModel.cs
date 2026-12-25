namespace Sqarvo.Desktop.ViewModels;

public sealed class MainWindowViewModel
{
    public string Title => typeof(MainWindowViewModel).Assembly.GetName().Name!;
}

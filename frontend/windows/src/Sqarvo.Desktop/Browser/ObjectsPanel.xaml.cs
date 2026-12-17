using System.Windows;
using System.Windows.Controls;
using Sqarvo.Infrastructure.Metadata;

namespace Sqarvo.Desktop.Browser;

internal sealed record ObjectRow(int Number, MetadataObject Target, string Kind, string Hint)
{
    public string Id => $"objects_page.table.row.{Target.Name}";
    public string Label => $"{Number}  {Target.Name}  {Kind}";
    public override string ToString() => Label;
}

internal partial class ObjectsPanel : UserControl
{
    internal ObjectsPanel() => InitializeComponent();

    internal event Action? LanguageChanged;

    protected override void OnPropertyChanged(DependencyPropertyChangedEventArgs e)
    {
        base.OnPropertyChanged(e);
        if (e.Property == LanguageProperty) LanguageChanged?.Invoke();
    }

    private void BindIcon(object sender, DependencyPropertyChangedEventArgs e)
    {
        var host = (ContentControl)sender;
        if (e.NewValue is ObjectRow row)
            host.SetResourceReference(ContentControl.ContentProperty, BrowserView.Icon(row.Target.Kind));
        else
            host.ClearValue(ContentControl.ContentProperty);
    }
}

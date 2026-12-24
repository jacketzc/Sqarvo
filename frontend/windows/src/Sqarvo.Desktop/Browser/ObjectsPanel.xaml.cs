using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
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
    // The native grid focuses cells. Only the row containing that focus draws
    // the keyboard cue, even when the next input stays in the same cell.
    public static readonly DependencyProperty KeyboardInputProperty = DependencyProperty.RegisterAttached(
        "KeyboardInput", typeof(bool), typeof(ObjectsPanel),
        new FrameworkPropertyMetadata(false, FrameworkPropertyMetadataOptions.Inherits));

    public static bool GetKeyboardInput(DependencyObject element) => (bool)element.GetValue(KeyboardInputProperty);

    // Share the tier's horizontal inset across native headers and recycled cells.
    private static readonly DependencyProperty CellInsetProperty = DependencyProperty.Register(
        "CellInset", typeof(double), typeof(ObjectsPanel), new PropertyMetadata(0d, (owner, args) =>
        {
            var inset = (double)args.NewValue;
            ((ObjectsPanel)owner).Rows.Resources["objects.cellInset"] = new Thickness(inset, 0, inset, 0);
        }));

    internal ObjectsPanel()
    {
        InitializeComponent();
        SetResourceReference(CellInsetProperty, "table_grid_cell_padding");
        Rows.PreviewGotKeyboardFocus += (_, _) =>
            Rows.SetValue(KeyboardInputProperty, InputManager.Current.MostRecentInputDevice is KeyboardDevice);
        // BrowserView can handle Enter on the panel before it reaches the grid.
        Rows.AddHandler(Keyboard.PreviewKeyDownEvent,
            new KeyEventHandler((_, _) => Rows.SetValue(KeyboardInputProperty, true)), handledEventsToo: true);
        Rows.PreviewMouseDown += (_, _) => Rows.SetValue(KeyboardInputProperty, false);
    }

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

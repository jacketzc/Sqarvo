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

    // Each native header owns its trailing edge and the line below it.
    private static readonly DependencyProperty GridLineProperty = DependencyProperty.Register(
        "GridLine", typeof(double), typeof(ObjectsPanel), new PropertyMetadata(0d, (owner, args) =>
        {
            var line = (double)args.NewValue;
            ((ObjectsPanel)owner).Rows.Resources["objects.headerEdges"] = new Thickness(0, 0, line, line);
        }));

    internal ObjectsPanel()
    {
        InitializeComponent();
        NavigationSearch.RegisterClear(Filter, value => FilterComposing = value);
        SetResourceReference(CellInsetProperty, "table_grid_cell_padding");
        SetResourceReference(GridLineProperty, "table_grid_line");
        Rows.PreviewGotKeyboardFocus += (_, _) =>
        {
            // Tab from outside the grid has no PreviewKeyDown here. Once inside,
            // moving focus between cells must not override the initiating input.
            if (!Rows.IsKeyboardFocusWithin)
                Rows.SetValue(KeyboardInputProperty, InputManager.Current.MostRecentInputDevice is KeyboardDevice &&
                    Mouse.LeftButton == MouseButtonState.Released && Mouse.RightButton == MouseButtonState.Released);
        };
        // BrowserView can handle Enter on the panel before it reaches the grid.
        Rows.AddHandler(Keyboard.PreviewKeyDownEvent, new KeyEventHandler((_, e) =>
        {
            if (e.Key is Key.Tab or Key.Left or Key.Right or Key.Up or Key.Down or Key.Home or Key.End
                or Key.PageUp or Key.PageDown or Key.Space or Key.Enter or Key.Apps ||
                (e.Key == Key.A && Keyboard.Modifiers == ModifierKeys.Control))
                Rows.SetValue(KeyboardInputProperty, true);
        }), handledEventsToo: true);
        Rows.AddHandler(Mouse.PreviewMouseDownEvent,
            new MouseButtonEventHandler((_, _) => Rows.SetValue(KeyboardInputProperty, false)), handledEventsToo: true);
    }

    internal bool FilterComposing { get; private set; }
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

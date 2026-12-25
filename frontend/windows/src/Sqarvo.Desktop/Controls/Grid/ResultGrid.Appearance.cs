using System.Globalization;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Data;
using System.Windows.Documents;
using System.Windows.Media;
using Sqarvo.Core.Grid;
using AutomationProperties = System.Windows.Automation.AutomationProperties;

namespace Sqarvo.Desktop.Controls.Grid;

public sealed partial class ResultGrid
{
    // Generated metrics are doubles. Project the current tier into a Thickness
    // once per grid, so a tier change never replaces columns or active editors.
    private static readonly DependencyProperty CellInsetProperty = DependencyProperty.Register(
        "CellInset", typeof(double), typeof(ResultGrid), new PropertyMetadata(0d, (owner, args) =>
        {
            double inset = (double)args.NewValue;
            ((ResultGrid)owner).Resources["grid.cellInset"] = new Thickness(inset, 0, inset, 0);
        }));

    // GridValue supplies the literal text but no database type metadata.
    // Format once per grid and refresh when either catalog entry changes.
    private const string LiteralNull = "NULL";
    private static readonly DependencyProperty TextTipProperty = DependencyProperty.Register(
        "TextTip", typeof(string), typeof(ResultGrid), new PropertyMetadata(UpdateLiteralNullTip));
    private static readonly DependencyProperty MissingTypeProperty = DependencyProperty.Register(
        "MissingType", typeof(string), typeof(ResultGrid), new PropertyMetadata(UpdateLiteralNullTip));

    private static void UpdateLiteralNullTip(DependencyObject owner, DependencyPropertyChangedEventArgs args)
    {
        var grid = (ResultGrid)owner;
        if (grid.GetValue(TextTipProperty) is string template && grid.GetValue(MissingTypeProperty) is string missing)
            grid.Resources["grid.literalNullTip"] = template.Replace("{type_name}", missing)
                .Replace("{chars}", LiteralNull.Length.ToString(CultureInfo.InvariantCulture));
        else
            grid.Resources.Remove("grid.literalNullTip");
    }

    private FontWeight Weight(string key) => FontWeight.FromOpenTypeWeight((int)Metric(key));

    // The standalone host loads Fluent and the generated metrics without DisplayService.
    private object BrushKey(string token, string fluent, ResourceKey system) =>
        TryFindResource(token) is Brush ? token : TryFindResource(fluent) is Brush ? fluent : system;

    private void ConfigureAppearance(object secondary)
    {
        var background = BrushKey("display.background", "ApplicationBackgroundBrush", SystemColors.WindowBrushKey);
        var foreground = BrushKey("display.foreground", "TextFillColorPrimaryBrush", SystemColors.WindowTextBrushKey);
        var border = BrushKey("display.border", "CardStrokeColorDefaultBrush", SystemColors.ControlDarkBrushKey);
        var neutral = BrushKey("display.neutral", "SolidBackgroundFillColorSecondaryBrush", SystemColors.ControlBrushKey);
        bool brand = TryFindResource("brand.hover") is Brush && TryFindResource("brand.onHover") is Brush;
        object selected = brand ? "brand.hover" : SystemColors.HighlightBrushKey;
        object onSelected = brand ? "brand.onHover" : SystemColors.HighlightTextBrushKey;
        SetResourceReference(BackgroundProperty, background);
        SetResourceReference(ForegroundProperty, foreground);
        SetResourceReference(RowBackgroundProperty, background);
        SetResourceReference(AlternatingRowBackgroundProperty, background);
        SetResourceReference(HorizontalGridLinesBrushProperty, border);
        SetResourceReference(VerticalGridLinesBrushProperty, border);
        SetResourceReference(BorderBrushProperty, border);
        SetResourceReference(CellInsetProperty, "table_grid_cell_padding");
        SetResourceReference(TextTipProperty, "data_page.value_text_tip");
        SetResourceReference(MissingTypeProperty, "data_page.value_type_missing");
        if (TryFindResource("display.fontFamily") is FontFamily)
            SetResourceReference(FontFamilyProperty, "display.fontFamily");
        GridLinesVisibility = DataGridGridLinesVisibility.All;
        FontWeight = Weight("font_weight_cell");

        Style Native(Type type) => new(type, TryFindResource(type) as Style);
        Trigger Highlight(DependencyProperty state) => new()
        {
            Property = state, Value = true,
            Setters =
            {
                new Setter(BackgroundProperty, new DynamicResourceExtension(selected)),
                new Setter(ForegroundProperty, new DynamicResourceExtension(onSelected))
            }
        };

        var cells = Native(typeof(DataGridCell));
        cells.Setters.Add(new Setter(BackgroundProperty, new DynamicResourceExtension(background)));
        cells.Setters.Add(new Setter(ForegroundProperty, new DynamicResourceExtension(foreground)));
        cells.Setters.Add(new Setter(BorderThicknessProperty, new Thickness(Metric("table_grid_line"))));
        cells.Setters.Add(new Setter(BorderBrushProperty, Brushes.Transparent));
        cells.Triggers.Add(Highlight(DataGridCell.IsSelectedProperty));
        cells.Triggers.Add(new Trigger
        {
            Property = IsKeyboardFocusWithinProperty, Value = true,
            Setters =
            {
                new Setter(BorderBrushProperty, new Binding(nameof(Foreground)) { RelativeSource = RelativeSource.Self })
            }
        });
        CellStyle = cells;

        var headers = Native(typeof(DataGridColumnHeader));
        headers.Setters.Add(new Setter(BackgroundProperty, new DynamicResourceExtension(neutral)));
        headers.Setters.Add(new Setter(ForegroundProperty, new DynamicResourceExtension(foreground)));
        headers.Setters.Add(new Setter(BorderBrushProperty, new DynamicResourceExtension(border)));
        headers.Setters.Add(new Setter(PaddingProperty, new DynamicResourceExtension("grid.cellInset")));
        headers.Setters.Add(new Setter(FontWeightProperty, Weight("font_weight_title")));
        headers.Setters.Add(new Setter(HorizontalContentAlignmentProperty, HorizontalAlignment.Left));
        headers.Setters.Add(new Setter(ToolTipProperty,
            new Binding(nameof(ContentControl.Content)) { RelativeSource = RelativeSource.Self }));
        headers.Triggers.Add(Highlight(IsMouseOverProperty));
        ColumnHeaderStyle = headers;

        // Native auto width accommodates page ordinals longer than the tier minimum.
        var numbers = Native(typeof(DataGridRowHeader));
        numbers.Setters.Add(new Setter(MinWidthProperty, new DynamicResourceExtension("table_grid_row_number_width")));
        numbers.Setters.Add(new Setter(FontSizeProperty, new DynamicResourceExtension("font_status")));
        numbers.Setters.Add(new Setter(Typography.NumeralAlignmentProperty, FontNumeralAlignment.Tabular));
        numbers.Setters.Add(new Setter(PaddingProperty, new DynamicResourceExtension("grid.cellInset")));
        numbers.Setters.Add(new Setter(HorizontalContentAlignmentProperty, HorizontalAlignment.Right));
        numbers.Setters.Add(new Setter(BackgroundProperty, new DynamicResourceExtension(neutral)));
        numbers.Setters.Add(new Setter(ForegroundProperty, new DynamicResourceExtension(secondary)));
        numbers.Triggers.Add(Highlight(DataGridRowHeader.IsRowSelectedProperty));
        RowHeaderStyle = numbers;
    }

    private static Style EditorStyle() => new(typeof(TextBox), DataGridTextColumn.DefaultEditingElementStyle)
    {
        Setters =
        {
            new Setter(PaddingProperty, new DynamicResourceExtension("grid.cellInset")),
            new Setter(VerticalContentAlignmentProperty, VerticalAlignment.Center)
        }
    };

    // An incomplete zero-length prefix is not evidence of an empty string.
    private static readonly GridValue EmptyCell = new("");
    private const string EmptyLabel = "\"\"";
    private string DisplayText(GridValue value) => value == EmptyCell ? EmptyLabel : value.Text ?? nullText;

    // A OneWay binding on DataGridBoundColumn would force it read-only. Only the
    // label projects display values, and triggers follow Item[] on recycled rows.
    private Style LabelStyle(int index, object secondary)
    {
        var style = new Style(typeof(TextBlock), DataGridTextColumn.DefaultElementStyle);
        style.Setters.Add(new Setter(TextBlock.TextProperty,
            new Binding($"[{index}].Text") { Mode = BindingMode.OneWay, TargetNullValue = nullText }));
        style.Setters.Add(new Setter(VerticalAlignmentProperty, VerticalAlignment.Center));
        style.Setters.Add(new Setter(MarginProperty, new DynamicResourceExtension("grid.cellInset")));
        style.Setters.Add(new Setter(TextBlock.TextTrimmingProperty, TextTrimming.CharacterEllipsis));

        DataTrigger Describe(Binding binding, object value, string key)
        {
            var trigger = new DataTrigger { Binding = binding, Value = value };
            trigger.Setters.Add(new Setter(ToolTipProperty, new DynamicResourceExtension(key)));
            trigger.Setters.Add(new Setter(AutomationProperties.HelpTextProperty, new DynamicResourceExtension(key)));
            style.Triggers.Add(trigger);
            return trigger;
        }

        var cell = new Binding($"[{index}]");
        var sqlNull = Describe(cell, new GridValue(null), "data_page.value_null_tip");
        sqlNull.Setters.Add(new Setter(TextBlock.FontStyleProperty, FontStyles.Italic));
        // Keep the paired selection foreground, especially in high contrast.
        style.Triggers.Add(new MultiDataTrigger
        {
            Conditions =
            {
                new Condition(cell, new GridValue(null)),
                new Condition(new Binding(nameof(DataGridCell.IsSelected))
                {
                    RelativeSource = new RelativeSource(RelativeSourceMode.FindAncestor, typeof(DataGridCell), 1)
                }, false)
            },
            Setters = { new Setter(TextBlock.ForegroundProperty, new DynamicResourceExtension(secondary)) }
        });
        var empty = Describe(cell, EmptyCell, "data_page.value_empty_text_tip");
        empty.Setters.Add(new Setter(TextBlock.TextProperty, EmptyLabel));
        Describe(cell, new GridValue(LiteralNull), "grid.literalNullTip");
        Describe(new Binding($"[{index}].Incomplete"), true, "data_page.cell_truncated_tip");
        return style;
    }
}

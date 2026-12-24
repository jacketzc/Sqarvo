using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Sqarvo.Infrastructure.Metadata;

namespace Sqarvo.Desktop.Inspection;

/// <summary>Only available values are included. Text selection here is for individual facts.</summary>
internal sealed class PropertiesPanel : Grid
{
    internal PropertiesPanel()
    {
        ColumnDefinitions.Add(new());
        ColumnDefinitions.Add(new() { Width = GridLength.Auto });
        ColumnDefinitions.Add(new());
        var gap = new Border();
        gap.SetResourceReference(WidthProperty, "gap_sm");
        SetColumn(gap, 1);
        Children.Add(gap);
    }

    internal PropertiesPanel Add(string key, string? value, bool localized = false)
    {
        if (string.IsNullOrWhiteSpace(value)) return this;
        var fact = new TextBox();
        if (localized) fact.SetResourceReference(TextBox.TextProperty, value);
        else fact.Text = value;
        AddRow(key, fact);
        return this;
    }

    private void AddRow(string key, TextBox fact)
    {
        AddInset();
        int index = RowDefinitions.Count;
        RowDefinitions.Add(new() { Height = GridLength.Auto });
        var label = new TextBlock { TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Top };
        label.SetResourceReference(TextBlock.ForegroundProperty, "display.secondary");
        label.SetResourceReference(TextBlock.FontWeightProperty, "font_weight_ui_weight");
        label.SetResourceReference(TextBlock.TextProperty, key);
        SetRow(label, index);
        Children.Add(label);

        fact.IsReadOnly = fact.IsReadOnlyCaretVisible = true;
        fact.IsUndoEnabled = false;
        fact.TextAlignment = TextAlignment.Right;
        fact.VerticalContentAlignment = VerticalAlignment.Top;
        fact.TextWrapping = TextWrapping.Wrap;
        fact.Background = System.Windows.Media.Brushes.Transparent;
        fact.BorderThickness = fact.Padding = default;
        AutomationProperties.SetLabeledBy(fact, label);
        fact.SetResourceReference(Control.ForegroundProperty, "display.foreground");
        fact.SetResourceReference(TextBox.CaretBrushProperty, "display.foreground");
        fact.SetResourceReference(Control.FontSizeProperty, "font_ui");
        fact.SetResourceReference(Control.FontWeightProperty, "font_weight_ui_weight");
        SetRow(fact, index);
        SetColumn(fact, 2);
        Children.Add(fact);
        AddInset();
    }

    private void AddInset()
    {
        var inset = new Border();
        inset.SetResourceReference(HeightProperty, "gap_xxs");
        SetRow(inset, RowDefinitions.Count);
        RowDefinitions.Add(new() { Height = GridLength.Auto });
        Children.Add(inset);
    }

    // Reformat the same observed count when the active language changes.
    private sealed class CountBox(int count) : TextBox
    {
        internal static readonly DependencyProperty FormatProperty = DependencyProperty.Register(
            "Format", typeof(string), typeof(CountBox),
            new PropertyMetadata(null, (sender, e) => ((CountBox)sender).Update(e.NewValue as string)));

        private void Update(string? format) => Text = format?.Replace("{n}", count.ToString()) ?? "";
    }

    internal static PropertiesPanel Catalog(int? tables, int? views, bool complete)
    {
        var panel = new PropertiesPanel();
        void Count(string key, int? value)
        {
            if (value is not int n) return;
            var fact = new CountBox(n);
            fact.SetResourceReference(CountBox.FormatProperty, "inspector.value_count");
            panel.AddRow(key, fact);
        }
        Count("inspector.label_tables_count", tables);
        Count("inspector.label_views_count", views);
        if (!complete) panel.Add("inspector.label_count_note", "inspector.count_note_body", true);
        return panel;
    }

    internal static StackPanel Column(MetadataColumn column, out Action<int?> updateKey)
    {
        var stack = new StackPanel();
        void Section(string key, PropertiesPanel body, bool expanded = false)
        {
            if (body.RowDefinitions.Count == 0) return;
            var section = new Expander { Content = body, IsExpanded = expanded };
            section.SetResourceReference(HeaderedContentControl.HeaderProperty, key);
            stack.Children.Add(section);
        }
        var type = column.Type;
        var typeName = ColumnTypeLabel.Resolve(type);
        Section("inspector.section_field_detail", new PropertiesPanel()
            .Add("inspector.column_label_name", column.Name)
            .Add("inspector.column_label_type", typeName ?? "data_page.type_fallback_unknown",
                localized: typeName is null), true);
        Section("inspector.section_type", new PropertiesPanel()
            .Add("table_design.field_length", type.Length?.ToString())
            .Add("table_design.field_precision", type.Precision?.ToString())
            .Add("inspector.column_scale", type.Scale?.ToString())
            .Add("inspector.column_label_charset", column.CharacterSet)
            .Add("inspector.column_label_collation", column.Collation));
        var constraints = new PropertiesPanel().Add("inspector.column_label_nullable",
            column.Nullable ? "table_design.yes" : "inspector.column_not_nullable", true);
        if (column.DefaultKind == MetadataDefault.Expression && !string.IsNullOrWhiteSpace(column.DefaultExpression))
            constraints.Add("inspector.column_label_default", column.DefaultExpression);
        else
            constraints.Add("inspector.column_label_default", column.DefaultKind switch
            {
                MetadataDefault.None => "inspector.column_default_none",
                MetadataDefault.Null => "inspector.column_default_null",
                MetadataDefault.Expression => "inspector.column_default_expr_missing",
                _ => "inspector.column_default_unknown"
            }, true);
        // Key metadata may arrive while a fact is selected. Update just this optional row.
        int start = constraints.Children.Count;
        var position = new TextBox();
        constraints.AddRow("inspector.column_pk_position", position);
        updateKey = value =>
        {
            string text = value?.ToString() ?? "";
            if (position.Text != text) position.Text = text;
            for (int i = start; i < constraints.Children.Count; i++)
                constraints.Children[i].Visibility = value.HasValue ? Visibility.Visible : Visibility.Collapsed;
        };
        Section("inspector.section_constraints", constraints);
        return stack;
    }
}

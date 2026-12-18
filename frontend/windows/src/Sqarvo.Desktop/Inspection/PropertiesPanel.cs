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
        ColumnDefinitions.Add(new());
    }

    internal PropertiesPanel Add(string key, string? value, bool localized = false)
    {
        if (string.IsNullOrWhiteSpace(value)) return this;
        int index = RowDefinitions.Count;
        RowDefinitions.Add(new() { Height = GridLength.Auto });
        var label = new TextBlock { TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center };
        label.SetResourceReference(TextBlock.ForegroundProperty, "display.secondary");
        label.SetResourceReference(TextBlock.TextProperty, key);
        label.SetResourceReference(MarginProperty, "gap_sm_end");
        SetRow(label, index);
        Children.Add(label);

        var fact = new TextBox
        {
            IsReadOnly = true, IsReadOnlyCaretVisible = true, TextWrapping = TextWrapping.Wrap,
            Background = System.Windows.Media.Brushes.Transparent, BorderThickness = default, Padding = default,
            IsUndoEnabled = false
        };
        AutomationProperties.SetLabeledBy(fact, label);
        fact.SetResourceReference(Control.ForegroundProperty, "display.foreground");
        fact.SetResourceReference(TextBox.CaretBrushProperty, "display.foreground");
        if (localized) fact.SetResourceReference(TextBox.TextProperty, value);
        else fact.Text = value;
        SetRow(fact, index);
        SetColumn(fact, 1);
        Children.Add(fact);
        return this;
    }

    internal static StackPanel Column(MetadataColumn column)
    {
        var stack = new StackPanel();
        void Section(string key, PropertiesPanel body, bool expanded = false)
        {
            if (body.Children.Count == 0) return;
            var section = new Expander { Content = body, IsExpanded = expanded };
            section.SetResourceReference(HeaderedContentControl.HeaderProperty, key);
            stack.Children.Add(section);
        }
        var type = column.Type;
        Section("inspector.section_field_detail", new PropertiesPanel()
            .Add("inspector.column_label_name", column.Name)
            .Add("inspector.column_label_type", type.OriginalTypeName), true);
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
        Section("inspector.section_constraints", constraints);
        return stack;
    }
}

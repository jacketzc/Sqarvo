using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using Sqarvo.Core.Grid;

namespace Sqarvo.Desktop.Controls.Grid;

/// <summary>
/// Native page-scoped DataGrid. The caller owns GridPages, display strings and status feedback.
/// Keep a grid per result. Replace the pair when snapshot identity or column order changes.
/// </summary>
public sealed partial class ResultGrid : DataGrid, IDisposable
{
    private readonly Action<string> writeText;
    private readonly string nullText;
    private GridPage? page;
    private bool disposed;

    public ResultGrid(string automationId, string accessibleName, IReadOnlyList<string> headers,
        string nullText, Action<string>? writeText = null)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(accessibleName);
        AutomationProperties.SetAutomationId(this, automationId);
        AutomationProperties.SetName(this, accessibleName);
        this.writeText = writeText ?? Clipboard.SetText;
        this.nullText = nullText;
        AutoGenerateColumns = false;
        CanUserAddRows = CanUserDeleteRows = CanUserSortColumns = CanUserReorderColumns = false;
        CanUserResizeRows = false;
        CanUserResizeColumns = true;
        IsReadOnly = true;
        EnableRowVirtualization = EnableColumnVirtualization = true;
        VirtualizingPanel.SetIsVirtualizing(this, true);
        VirtualizingPanel.SetVirtualizationMode(this, VirtualizationMode.Recycling);
        ScrollViewer.SetCanContentScroll(this, true);
        HorizontalScrollBarVisibility = ScrollBarVisibility.Visible;
        SelectionMode = DataGridSelectionMode.Extended;
        SelectionUnit = DataGridSelectionUnit.CellOrRowHeader;
        ClipboardCopyMode = DataGridClipboardCopyMode.None;
        SetResourceReference(RowHeightProperty, "table_grid_row_height");
        SetResourceReference(ColumnHeaderHeightProperty, "table_grid_header_height");
        SetResourceReference(FontSizeProperty, "table_grid_font");
        SetResourceReference(MinColumnWidthProperty, "table_grid_column_min");
        var secondary = BrushKey("display.secondary", "TextFillColorSecondaryBrush", SystemColors.WindowTextBrushKey);
        ConfigureAppearance(secondary);
        var editorStyle = EditorStyle();
        for (int c = 0; c < headers.Count; c++)
        {
            Columns.Add(new ResultColumn(c)
            {
                Header = headers[c],
                ElementStyle = LabelStyle(c, secondary),
                EditingElementStyle = editorStyle,
                Width = new DataGridLength(Metric("table_grid_column_max"))
            });
        }
        Loaded += Attach;
        Unloaded += Detach;
        // Also restore multi-selection if a child handled the press without selecting.
        AddHandler(Mouse.MouseUpEvent, new MouseButtonEventHandler((_, _) => FinishSelectionStart()), true);
    }

    private double Metric(string key) => (double)FindResource(key);

    public event Action<CopyStatus>? CopyCompleted;
    public event Action? DraftRejected;

    public bool ShowPage(GridPage next)
    {
        VerifyAccess();
        ObjectDisposedException.ThrowIf(disposed, this);
        if (next.Columns != Columns.Count) throw new ArgumentException(nameof(next));
        if (ReferenceEquals(next, page)) return true;
        if (!CommitEdit(DataGridEditingUnit.Row, true)) return false;
        FinishSelectionStart();
        EndResize();
        SelectedCells.Clear();
        CurrentCell = default;
        page = next;
        ItemsSource = next.Rows;
        if (next.Rows.Count != 0) ScrollIntoView(next.Rows[0], Columns[0]);
        return true;
    }

    protected override void OnLoadingRow(DataGridRowEventArgs e)
    {
        var row = (GridRow)e.Row.Item;
        e.Row.Header = row.Number;
        AutomationProperties.SetAutomationId(e.Row, $"row.{row.Ordinal}");
        base.OnLoadingRow(e);
    }

    // Draft mode is opt-in. Never send editor text directly to the database.
    protected override void OnBeginningEdit(DataGridBeginningEditEventArgs e)
    {
        base.OnBeginningEdit(e);
        if (((GridRow)e.Row.Item)[e.Column.DisplayIndex].Incomplete) e.Cancel = true;
    }

    protected override void OnPreparingCellForEdit(DataGridPreparingCellForEditEventArgs e)
    {
        base.OnPreparingCellForEdit(e);
        if (e.EditingElement is TextBox editor)
        {
            // MaxLength truncates a paste before validation. TryDraft must see the whole
            // proposal and reject it atomically against the UTF-8 and draft budgets.
            AutomationProperties.SetName(editor, (string)e.Column.Header);
        }
    }

    protected override void OnCellEditEnding(DataGridCellEditEndingEventArgs e)
    {
        base.OnCellEditEnding(e);
        if (e.Cancel || e.EditAction != DataGridEditAction.Commit || e.EditingElement is not TextBox editor)
            return;
        var row = (GridRow)e.Row.Item;
        int column = e.Column.DisplayIndex;
        if (editor.Text == EditorText(row[column]) && (int)editor.GetValue(NullUndoDepthProperty) == 0) return;
        if (!row.TryDraft(column, editor.Text))
        {
            e.Cancel = true;
            DraftRejected?.Invoke();
        }
    }

    protected override void OnPreviewKeyDown(KeyEventArgs e)
    {
        base.OnPreviewKeyDown(e);
        if (e.Handled || e.OriginalSource is TextBox || disposed) return;
        if (e.Key == Key.C && Keyboard.Modifiers == ModifierKeys.Control)
        {
            e.Handled = true;
            if (!e.IsRepeat)
            {
                var status = CopySelection();
                CopyCompleted?.Invoke(status);
            }
        }
        else if (e.Key == Key.Escape && SelectedCells.Count > 0)
        {
            SelectedCells.Clear();
            e.Handled = true;
        }
    }

    public CopyStatus CopySelection()
    {
        VerifyAccess();
        if (page == null || page.Rows.Count == 0) return CopyStatus.InvalidSelection;
        if (SelectedCells.Count > GridTsv.CellLimit) return CopyStatus.Limit;
        int PageIndex(object item)
        {
            if (item is not GridRow row) return -1;
            int index = row.Ordinal - page.Rows[0].Ordinal;
            return (uint)index < page.Rows.Count && ReferenceEquals(page.Rows[index], row) ? index : -1;
        }

        string text;
        CopyStatus status;
        if (SelectedItems.Count != 0)
        {
            // WPF mirrors row-header selections into SelectedCells. Never drop extra
            // partial cells from a mixed selection or infer row mode from its geometry.
            if (SelectedCells.Count != SelectedItems.Count * page.Columns) return CopyStatus.InvalidSelection;
            status = GridTsv.EncodeRows(page, SelectedItems.Cast<object>().Select(PageIndex), out text);
        }
        else
        {
            status = GridTsv.Encode(page, SelectedCells.Select(cell =>
                (PageIndex(cell.Item), cell.Column?.DisplayIndex ?? -1)), out text);
        }
        if (status != CopyStatus.Copied) return status;
        try { writeText(text); }
        catch (ExternalException) { return CopyStatus.Unavailable; }
        return status;
    }

    public void Dispose()
    {
        VerifyAccess();
        if (disposed) return;
        disposed = true;
        Loaded -= Attach;
        Unloaded -= Detach;
        Disconnect();
        CancelEdit(DataGridEditingUnit.Cell);
        CancelEdit(DataGridEditingUnit.Row);
        SelectedCells.Clear();
        CurrentCell = default;
        ItemsSource = null;
        Columns.Clear();
        page = null;
        CopyCompleted = null;
        DraftRejected = null;
    }

    // Display markers are never editor input. An untouched null stays null on commit.
    private static string EditorText(GridValue value) => value.Text ?? "";

    // Count native undo units from the initial SQL NULL, without retaining text.
    // Once that origin is evicted, exhausting undo can restore an explicit empty string.
    private const int OriginLost = -1;
    private static readonly DependencyProperty NullUndoDepthProperty = DependencyProperty.RegisterAttached(
        "NullUndoDepth", typeof(int), typeof(ResultGrid), new PropertyMetadata(0));

    private sealed class ResultColumn(int index) : DataGridTextColumn
    {
        protected override FrameworkElement GenerateEditingElement(DataGridCell cell, object dataItem)
        {
            var editor = (TextBox)base.GenerateEditingElement(cell, dataItem);
            var value = ((GridRow)dataItem)[index];
            editor.Text = EditorText(value);
            if (value.Text is null) editor.TextChanged += TrackNullEdit;
            return editor;
        }

        private static void TrackNullEdit(object sender, TextChangedEventArgs e)
        {
            if (e.Changes.Count == 0) return;
            var editor = (TextBox)sender;
            int depth = (int)editor.GetValue(NullUndoDepthProperty);
            if (depth == OriginLost) return;
            int next = e.UndoAction switch
            {
                UndoAction.Create or UndoAction.Redo when depth < editor.UndoLimit => depth + 1,
                UndoAction.Merge when depth > 0 => depth,
                UndoAction.Undo when depth > 0 => depth - 1,
                _ => OriginLost
            };
            if (next != depth) editor.SetValue(NullUndoDepthProperty, next);
        }
    }
}

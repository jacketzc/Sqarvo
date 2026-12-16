using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Data;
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
        SetResourceReference(RowHeaderWidthProperty, "table_grid_row_number_width");
        SetResourceReference(FontSizeProperty, "table_grid_font");
        SetResourceReference(MinColumnWidthProperty, "table_grid_column_min");
        for (int c = 0; c < headers.Count; c++)
        {
            Columns.Add(new ResultColumn(c, nullText)
            {
                Header = headers[c],
                Width = new DataGridLength(Metric("table_grid_column_max"))
            });
        }
        Loaded += Attach;
        Unloaded += Detach;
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
            editor.MaxLength = GridTsv.FieldLimit;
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
        if (editor.Text == (row[column].Text ?? nullText)) return;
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
        var cells = new List<(int, int)>(SelectedCells.Count);
        foreach (var cell in SelectedCells)
        {
            if (cell.Item is not GridRow row || cell.Column == null) return CopyStatus.InvalidSelection;
            int index = row.Ordinal - page.Rows[0].Ordinal;
            if ((uint)index >= page.Rows.Count || !ReferenceEquals(page.Rows[index], row))
                return CopyStatus.InvalidSelection;
            cells.Add((index, cell.Column.DisplayIndex));
        }
        var status = GridTsv.Encode(page, cells, out string text);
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

    // A OneWay Binding on DataGridBoundColumn itself would force it read-only.
    // Bind only the display element and stage edits explicitly at cell commit.
    private sealed class ResultColumn(int index, string nullText) : DataGridTextColumn
    {
        protected override FrameworkElement GenerateElement(DataGridCell cell, object dataItem)
        {
            var label = (TextBlock)base.GenerateElement(cell, dataItem);
            label.SetBinding(TextBlock.TextProperty, new Binding($"[{index}].Text")
            {
                Mode = BindingMode.OneWay,
                TargetNullValue = nullText
            });
            return label;
        }

        protected override FrameworkElement GenerateEditingElement(DataGridCell cell, object dataItem)
        {
            var editor = (TextBox)base.GenerateEditingElement(cell, dataItem);
            editor.Text = ((GridRow)dataItem)[index].Text ?? nullText;
            return editor;
        }
    }
}

using System.Globalization;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Data;
using System.Windows.Input;
using System.Windows.Media;

namespace Sqarvo.Desktop.Inspection;

/// <summary>Re-evaluate only realized fields when the key arrives or a container is recycled.</summary>
internal sealed class KeyVisibility : IMultiValueConverter
{
    public object Convert(object[] values, Type type, object parameter, CultureInfo culture) =>
        values[0] is string name && values[1] is Dictionary<string, int> keys && keys.ContainsKey(name)
            ? Visibility.Visible : Visibility.Collapsed;

    public object[] ConvertBack(object value, Type[] types, object parameter, CultureInfo culture) =>
        throw new NotSupportedException();
}

public sealed partial class InspectorView
{
    private string? renderedComment;

    internal void UpdateComment()
    {
        string? comment = session.ShowingInfo && session.Target is { } target ? ResolveComment?.Invoke(target) : null;
        if (string.IsNullOrWhiteSpace(comment)) comment = null;
        if (comment != renderedComment)
        {
            // Tag is the group count. Keep the comment available to UIA even when collapsed.
            renderedComment = comment;
            AutomationProperties.SetItemStatus(Basic, comment ?? "");
            Basic.Content = comment == null ? null : new PropertiesPanel().Add("inspector.fact_comment", comment);
            Basic.Visibility = Show(comment != null);
        }

        Divider.Visibility = Show((comment != null || session.Columns != null) &&
            (session.KeyNames != null || session.ChildrenRead));
    }

    private void RenderStructure()
    {
        RetryColumns.Visibility = Show(session.ShowingInfo && session.Page.CanRetry);
        Rows.Tag = session.Positions;
        KeyNames.ItemsSource = session.KeyNames;
        PrimaryKey.Tag = session.Key.Loading ? null : session.KeyNames?.Length.ToString();
        PrimaryKey.Visibility = Show(session.KeyNames != null);
        KeyNames.Visibility = Show(session.KeyNames is { Length: > 0 });
        EmptyKey.Visibility = Show(!session.Key.Loading && session.KeyNames is { Length: 0 });
        KeyFeedback.Visibility = Show(session.Key.Status != null);
        Feedback(KeyStatus, session.Key);
        RetryKey.Visibility = Show(session.Key.CanRetry);

        BindChildren(IndexNames, session.Indexes);
        BindChildren(TriggerNames, session.Triggers);
        bool groups = session.ChildrenRead || session.Children.Loading || session.Children.CanRetry;
        Indexes.Visibility = TriggerGroup.Visibility = Show(groups);
        Indexes.Tag = session.Complete ? session.Indexes.Count.ToString() : null;
        TriggerGroup.Tag = session.Complete ? session.Triggers.Count.ToString() : null;
        IndexNames.Visibility = Show(session.Indexes.Count > 0);
        TriggerNames.Visibility = Show(session.Triggers.Count > 0);
        EmptyIndexes.Visibility = Show(session.Complete && session.Indexes.Count == 0);
        EmptyTriggers.Visibility = Show(session.Complete && session.Triggers.Count == 0);
        var failed = session.Children.CanRetry || session.Children.Unsupported;
        ChildError.Visibility = Show(failed);
        ChildStatus.Visibility = Show(!failed);
        Feedback(failed ? ChildFailure : ChildStatus, session.Children,
            session.ChildrenRead && !session.Complete ? "inspector.note_children_partial" : null);
        LoadChildren.Visibility = Show(session.HasMore);
        LoadChildren.IsEnabled = !session.Children.Loading;
        RetryChildren.Visibility = Show(session.Children.CanRetry);
        SyncPaging();
        UpdateComment();
    }

    private static void BindChildren(ListBox list, InspectionSession.ChildNames rows)
    {
        if (ReferenceEquals(list.ItemsSource, rows)) return;
        int confirmed = list.ItemsSource is InspectionSession.ChildNames previous
            ? rows.ConfirmedIndex(previous, list.SelectedIndex) : -1;
        list.ItemsSource = rows;
        list.SelectedIndex = confirmed;
    }

    private static void Feedback(TextBlock label, InspectionSession.ReadState state, string? fallback = null)
    {
        if ((state.Status ?? fallback) is not { } key)
        {
            label.ClearValue(TextBlock.TextProperty);
            label.ClearValue(TagProperty);
            return;
        }
        label.SetResourceReference(TagProperty, key);
        label.SetBinding(TextBlock.TextProperty, new Binding(nameof(Tag))
        {
            Source = label,
            StringFormat = state.Code == null ? "{0}" : "{0}（" + state.Code + "）"
        });
    }

    private void SyncPaging()
    {
        Paging.Visibility = Show(!session.Children.Unsupported && (Indexes.IsExpanded || TriggerGroup.IsExpanded) &&
            (session.Children.Status != null || (session.ChildrenRead && !session.Complete)));
    }

    private void ToggleChildren(object sender, RoutedEventArgs e) => SyncPaging();
    private void RetryFields(object sender, RoutedEventArgs e) => _ = session.RetryColumnsAsync();
    private void RetryPrimaryKey(object sender, RoutedEventArgs e) => _ = session.RetryKeyAsync();

    private void ReadChildren(object sender, RoutedEventArgs e)
    {
        if (Indexes.IsExpanded || TriggerGroup.IsExpanded)
            _ = session.ContinueChildrenAsync(sender == RetryChildren);
    }

    // Let wheel input reach the other groups once a nested virtualized list reaches its edge.
    private void ScrollOverview(object sender, MouseWheelEventArgs e)
    {
        for (var item = e.OriginalSource as Visual; item != null && item != Overview;
            item = VisualTreeHelper.GetParent(item) as Visual)
        {
            if (item is not ScrollViewer scroll) continue;
            if (e.Delta < 0 && scroll.VerticalOffset >= scroll.ScrollableHeight)
                Overview.LineDown();
            else if (e.Delta > 0 && scroll.VerticalOffset <= 0)
                Overview.LineUp();
            else return;
            e.Handled = true;
            return;
        }
    }
}

using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;

namespace Sqarvo.Desktop.Browser;

/// <summary>Keep the header's native input route across the row, including blank space.</summary>
internal sealed class NavigationRow : Grid
{
    // The connection list keeps its owning profile selected while a browser node is current.
    public static readonly DependencyProperty IsCurrentProperty = DependencyProperty.RegisterAttached(
        "IsCurrent", typeof(bool), typeof(NavigationRow), new PropertyMetadata(false));

    public static bool GetIsCurrent(DependencyObject item) => (bool)item.GetValue(IsCurrentProperty);
    public static void SetIsCurrent(DependencyObject item, bool value) => item.SetValue(IsCurrentProperty, value);

    protected override HitTestResult? HitTestCore(PointHitTestParameters hitTestParameters)
    {
        // Interactive children (in particular the disclosure toggle) are hit first.
        // BrowserView listens on Header for presses, including repeated selection.
        var hit = base.HitTestCore(hitTestParameters);
        if (hit == null || TemplatedParent is not TreeViewItem { Focusable: true, Header: UIElement header })
            return hit;
        return new PointHitTestResult(header, TranslatePoint(hitTestParameters.HitPoint, header));
    }
}

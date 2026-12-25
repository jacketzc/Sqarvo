using System.Windows;
using System.Windows.Media;
using ICSharpCode.AvalonEdit.Highlighting;
using ICSharpCode.AvalonEdit.Rendering;

namespace Sqarvo.Desktop.Controls.Editor;

// Resolve the current theme at draw time, including for already open snapshots.
internal static class SqlPalette
{
    internal static readonly HighlightingBrush Keyword = new Token("sql.keyword");
    internal static readonly HighlightingBrush String = new Token("sql.string");
    internal static readonly HighlightingBrush Number = new Token("sql.number");
    internal static readonly HighlightingBrush Comment = new Token("sql.comment");
    internal static readonly HighlightingBrush Function = new Token("sql.function");

    private sealed class Token(string key) : HighlightingBrush
    {
        public override Brush GetBrush(ITextRunConstructionContext? context)
        {
            var view = context?.TextView;
            if (view is null) return SystemColors.WindowTextBrush;
            if (view.TryFindResource("display.highContrast") is not true &&
                view.TryFindResource(key) is Brush brush) return brush;
            return view.TryFindResource("display.foreground") as Brush ?? SystemColors.WindowTextBrush;
        }
    }
}

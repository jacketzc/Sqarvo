using System.Windows;
using System.Windows.Media;
using ICSharpCode.AvalonEdit.Highlighting;
using ICSharpCode.AvalonEdit.Rendering;

namespace Sqarvo.Desktop.Controls.Editor;

// Brush inputs for a dialect-aware highlighting definition. The editor has
// no dialect yet, so don't apply AvalonEdit's T-SQL rules to every document.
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

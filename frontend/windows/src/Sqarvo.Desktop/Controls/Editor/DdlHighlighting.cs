using System.Text.RegularExpressions;
using ICSharpCode.AvalonEdit.Highlighting;

namespace Sqarvo.Desktop.Controls.Editor;

// A small display-only vocabulary shared by DDL previews. AvalonEdit tracks
// multiline spans. No dialect inference, formatting or query parsing here.
internal sealed class DdlHighlighting : IHighlightingDefinition
{
    internal static readonly DdlHighlighting Instance = new();
    public string Name => "DDL";
    public HighlightingRuleSet MainRuleSet { get; } = new();
    public IDictionary<string, string> Properties { get; } = new Dictionary<string, string>();
    public IEnumerable<HighlightingColor> NamedHighlightingColors => [];
    public HighlightingColor? GetNamedColor(string name) => null;
    public HighlightingRuleSet? GetNamedRuleSet(string name) => null;

    private DdlHighlighting()
    {
        Span("--", "$", SqlPalette.Comment);
        Span(@"/\*", @"\*/", SqlPalette.Comment);
        Span("'", "'", SqlPalette.String);
        // Leave quoted identifiers alone even when they contain keywords.
        Span("\"", "\"");
        Span("`", "`");
        Span(@"\[", @"\]");
        Rule(@"\b(?:CREATE|OR|REPLACE|TEMP|TEMPORARY|IF|NOT|EXISTS|TABLE|VIEW|MATERIALIZED|INDEX|" +
            @"TRIGGER|FUNCTION|PROCEDURE|AS|SELECT|FROM|WHERE|ON|FOR|BEGIN|END|PRIMARY|KEY|FOREIGN|" +
            @"REFERENCES|UNIQUE|CONSTRAINT|CHECK|DEFAULT|NULL|COLLATE|INTEGER|INT|REAL|TEXT|BLOB|" +
            @"VARCHAR|CHAR|BOOLEAN|NUMERIC|DECIMAL|DATE|TIMESTAMP)\b", SqlPalette.Keyword);
        Rule(@"\b[0-9]+(?:\.[0-9]+)?\b", SqlPalette.Number);
    }

    private void Span(string start, string end, HighlightingBrush? brush = null) =>
        MainRuleSet.Spans.Add(new HighlightingSpan
        {
            StartExpression = new Regex(start), EndExpression = new Regex(end),
            SpanColor = brush == null ? null : new HighlightingColor { Foreground = brush },
            SpanColorIncludesStart = true, SpanColorIncludesEnd = true
        });

    private void Rule(string pattern, HighlightingBrush brush) =>
        MainRuleSet.Rules.Add(new HighlightingRule
        {
            Regex = new Regex(pattern, RegexOptions.IgnoreCase | RegexOptions.CultureInvariant),
            Color = new HighlightingColor { Foreground = brush }
        });
}

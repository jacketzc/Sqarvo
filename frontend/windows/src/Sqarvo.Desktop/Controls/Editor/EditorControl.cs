using System.Windows.Automation.Peers;
using System.Windows.Automation.Provider;
using ICSharpCode.AvalonEdit;
using ICSharpCode.AvalonEdit.Editing;
using ICSharpCode.AvalonEdit.Rendering;

namespace Sqarvo.Desktop.Controls.Editor;

internal sealed class EditorControl : TextEditor
{
    internal EditorControl() : base(new InputArea())
    {
        SetResourceReference(FontFamilyProperty, "display.monoFamily");
        SetResourceReference(FontSizeProperty, "font_data_cell");
        SetResourceReference(ForegroundProperty, "display.foreground");
        SetResourceReference(BackgroundProperty, "display.background");
        SetResourceReference(LineNumbersForegroundProperty, "display.secondary");

        // Keep AvalonEdit's native layers. DisplayService supplies the paired
        // system brushes when high contrast is active.
        TextArea.SetResourceReference(TextArea.SelectionBrushProperty, "brand.hover");
        TextArea.SetResourceReference(TextArea.SelectionForegroundProperty, "brand.onHover");
        TextArea.SelectionBorder = null;
        TextArea.TextView.SetResourceReference(TextView.CurrentLineBackgroundProperty, "display.neutral");
        TextArea.TextView.CurrentLineBorder = null;
        Options.HighlightCurrentLine = true;
    }

    // UIA ValuePattern has only a synchronous whole-document setter. Neither of
    // AvalonEdit's setters goes through preflight. Keep Value readable on both
    // peers, and let accessible editing use the same input commands as typing.
    protected override AutomationPeer OnCreateAutomationPeer() => new EditorPeer(this);

    private sealed class EditorPeer(TextEditor control) : TextEditorAutomationPeer(control), IValueProvider
    {
        bool IValueProvider.IsReadOnly => true;
        string IValueProvider.Value => ((TextEditor)Owner).Document?.Text ?? string.Empty;
        void IValueProvider.SetValue(string value) => throw new InvalidOperationException();

        public override object GetPattern(PatternInterface pattern) => pattern switch
        {
            PatternInterface.Value => this,
            // The outer AvalonEdit peer normally returns the area peer itself.
            // Our wrapper delegates Text to its native provider instead.
            PatternInterface.Text => CreatePeerForElement(((TextEditor)Owner).TextArea)
                .GetPattern(PatternInterface.Text),
            _ => base.GetPattern(pattern)
        };
    }

    private sealed class InputArea : TextArea
    {
        protected override AutomationPeer OnCreateAutomationPeer() =>
            new InputPeer(this, base.OnCreateAutomationPeer());
    }

    // The native TextArea peer is internal. Delegate its Text and Scroll
    // patterns rather than replacing its selection/range implementation.
    private sealed class InputPeer(TextArea area, AutomationPeer native)
        : FrameworkElementAutomationPeer(area), IValueProvider
    {
        protected override AutomationControlType GetAutomationControlTypeCore() => AutomationControlType.Document;
        protected override string GetClassNameCore() => nameof(TextArea);
        bool IValueProvider.IsReadOnly => true;
        string IValueProvider.Value => ((TextArea)Owner).Document?.Text ?? string.Empty;
        void IValueProvider.SetValue(string value) => throw new InvalidOperationException();

        public override object GetPattern(PatternInterface pattern) =>
            pattern == PatternInterface.Value ? this : native.GetPattern(pattern);
    }
}

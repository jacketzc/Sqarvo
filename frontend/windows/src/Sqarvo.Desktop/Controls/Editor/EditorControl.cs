using System.Windows.Automation.Peers;
using System.Windows.Automation.Provider;
using ICSharpCode.AvalonEdit;
using ICSharpCode.AvalonEdit.Editing;

namespace Sqarvo.Desktop.Controls.Editor;

// UIA ValuePattern has only a synchronous whole-document setter. Neither of
// AvalonEdit's setters goes through preflight. Keep Value readable on both
// peers, and let accessible editing use the same input commands as typing.
internal sealed class EditorControl() : TextEditor(new InputArea())
{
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

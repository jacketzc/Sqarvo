using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Threading;
using Sqarvo.Core.Documents;
using Sqarvo.Core.Editor;

namespace Sqarvo.Desktop.Controls.Editor;

public sealed partial class SqlEditor
{
    private HwndSource? source;
    private bool nativeComposition, routedComposition, focusPending;
    private DispatcherOperation? focusRequest;
    private long inputEpoch;

    public event EventHandler? InputStateChanged;
    public event Action<EditorResult>? PasteRejected;

    public bool IsComposing => nativeComposition || routedComposition;
    private bool AcceptsCommands => !disposed && editor.TextArea.IsKeyboardFocused && !IsComposing;
    public bool CanExecuteQuery => AcceptsCommands && Mode == SqlEditorMode.Query;
    public bool CanComplete => AcceptsCommands && !editor.IsReadOnly && DocumentMode == DocumentMode.Standard;

    public void FocusEditor()
    {
        VerifyAlive();
        focusPending = true;
        QueueFocus();
    }

    // WPF tab selection and template attachment can both move focus. Wait for
    // Loaded and layout to finish, then focus the actual AvalonEdit input peer.
    private void QueueFocus()
    {
        var area = editor.TextArea;
        if (!focusPending || !area.IsLoaded || !area.IsVisible || focusRequest != null) return;
        focusRequest = area.Dispatcher.InvokeAsync(() =>
        {
            focusRequest = null;
            if (!focusPending || disposed || !area.IsLoaded || !area.IsVisible) return;
            focusPending = false;
            if (area.IsEnabled && !area.IsKeyboardFocused) Keyboard.Focus(area);
        }, DispatcherPriority.Input);
    }

    private static readonly RoutedEvent[] CompositionEvents =
    [
        TextCompositionManager.PreviewTextInputStartEvent,
        TextCompositionManager.PreviewTextInputUpdateEvent,
        TextCompositionManager.PreviewTextInputEvent
    ];

    private void AttachInput()
    {
        editor.TextArea.GotKeyboardFocus += OnFocus;
        editor.TextArea.LostKeyboardFocus += OnBlur;
        editor.TextArea.Loaded += OnLoaded;
        editor.TextArea.IsVisibleChanged += OnVisibility;
        editor.PreviewKeyDown += OnKey;
        foreach (var phase in CompositionEvents)
            editor.TextArea.AddHandler(phase, new TextCompositionEventHandler(OnComposition), true);
        CommandManager.AddPreviewExecutedHandler(editor, OnCommand);
        CommandManager.AddPreviewCanExecuteHandler(editor, OnCanExecute);
    }

    private void DetachInput()
    {
        focusPending = false;
        focusRequest?.Abort();
        focusRequest = null;
        editor.TextArea.GotKeyboardFocus -= OnFocus;
        editor.TextArea.LostKeyboardFocus -= OnBlur;
        editor.TextArea.Loaded -= OnLoaded;
        editor.TextArea.IsVisibleChanged -= OnVisibility;
        editor.PreviewKeyDown -= OnKey;
        foreach (var phase in CompositionEvents)
            editor.TextArea.RemoveHandler(phase, new TextCompositionEventHandler(OnComposition));
        CommandManager.RemovePreviewExecutedHandler(editor, OnCommand);
        CommandManager.RemovePreviewCanExecuteHandler(editor, OnCanExecute);
        ResetInput();
    }

    private void OnLoaded(object sender, RoutedEventArgs e) => QueueFocus();

    private void OnVisibility(object sender, DependencyPropertyChangedEventArgs e)
    {
        if (!editor.TextArea.IsVisible)
        {
            focusPending = false;
            ResetInput();
        }
        else QueueFocus();
    }

    private void OnFocus(object sender, KeyboardFocusChangedEventArgs e)
    {
        if (!editor.TextArea.IsKeyboardFocused || source != null) return;
        source = PresentationSource.FromVisual(editor.TextArea) as HwndSource;
        source?.AddHook(ObserveMessage);
        InputStateChanged?.Invoke(this, EventArgs.Empty);
    }

    private void OnBlur(object sender, KeyboardFocusChangedEventArgs e) => ResetInput();

    private void ResetInput()
    {
        if (source is { IsDisposed: false }) source.RemoveHook(ObserveMessage);
        source = null;
        nativeComposition = routedComposition = false;
        inputEpoch++;
        if (!disposed) InputStateChanged?.Invoke(this, EventArgs.Empty);
    }

    // AvalonEdit can use IMM without routed pre-edit events. Observe lifecycle only.
    internal nint ObserveMessage(nint hwnd, int message, nint wParam, nint lParam, ref bool handled)
    {
        const int Start = 0x010D, End = 0x010E;
        if (message is Start or End)
        {
            nativeComposition = message == Start;
            if (!nativeComposition) routedComposition = false;
            CompositionChanged();
        }
        return 0;
    }

    private void OnComposition(object sender, TextCompositionEventArgs e)
    {
        if (e.RoutedEvent == TextCompositionManager.PreviewTextInputStartEvent &&
            e.TextComposition.AutoComplete == TextCompositionAutoComplete.On) return;
        bool composing = e.RoutedEvent != TextCompositionManager.PreviewTextInputEvent;
        if (routedComposition == composing) return;
        routedComposition = composing;
        CompositionChanged();
    }

    private void CompositionChanged()
    {
        inputEpoch++;
        InputStateChanged?.Invoke(this, EventArgs.Empty);
    }

    internal bool BlocksExecution(Key key, ModifierKeys modifiers) =>
        IsComposing && (key == Key.F5 || key == Key.Enter && modifiers.HasFlag(ModifierKeys.Control));

    private void OnKey(object sender, KeyEventArgs e)
    {
        if (!editor.TextArea.IsKeyboardFocused) return;
        var mods = e.KeyboardDevice.Modifiers;
        if (IsComposing)
        {
            // Leave candidate navigation, commit and cancellation to the IME.
            if (BlocksExecution(e.Key, mods)) e.Handled = true;
            return;
        }
        if (e.Key == Key.Z && mods == (ModifierKeys.Control | ModifierKeys.Shift))
        {
            e.Handled = true;
            Redo();
        }
        else if (e.Key == Key.V && mods == ModifierKeys.Control ||
            e.Key == Key.Insert && mods == ModifierKeys.Shift)
        {
            e.Handled = true;
            if (!e.IsRepeat && !editor.IsReadOnly) PasteClipboard();
        }
    }

    // Route menu and keyboard paste through the same preflight. Never read the
    // clipboard in CanExecute, or allow AvalonEdit to normalize the line endings.
    private void OnCanExecute(object sender, CanExecuteRoutedEventArgs e)
    {
        if (e.Command != ApplicationCommands.Paste) return;
        e.CanExecute = AcceptsCommands && !editor.IsReadOnly && pending == null;
        e.Handled = true;
    }

    private void OnCommand(object sender, ExecutedRoutedEventArgs e)
    {
        if (e.Command != ApplicationCommands.Paste) return;
        e.Handled = true;
        if (AcceptsCommands && !editor.IsReadOnly) PasteClipboard();
    }

    private async void PasteClipboard()
    {
        var target = Position;
        var epoch = inputEpoch;
        EditorResult result;
        try
        {
            // A delayed renderer can pump messages while GetClipboardData runs.
            var text = EditorClipboard.Read();
            if (epoch != inputEpoch || !AcceptsCommands || !IsCurrent(target)) return;
            result = text == null ? EditorResult.PasteTooLarge : await PasteAsync(text);
        }
        catch (OperationCanceledException) when (disposed) { return; }
        catch (Exception e) when (e is ExternalException or UnauthorizedAccessException or
            System.Security.SecurityException) { result = EditorResult.ClipboardUnavailable; }
        if (!disposed && result != EditorResult.Applied) PasteRejected?.Invoke(result);
    }
}

using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;

namespace Sqarvo.Desktop.Display;

/// <summary>Tracks input on individual workspace controls, including changes without a focus move.</summary>
public static class WorkspaceFocus
{
    public static readonly DependencyProperty TrackProperty = DependencyProperty.RegisterAttached(
        "Track", typeof(bool), typeof(WorkspaceFocus), new PropertyMetadata(false, OnTrackChanged));

    public static bool GetTrack(Control control) => (bool)control.GetValue(TrackProperty);
    public static void SetTrack(Control control, bool value) => control.SetValue(TrackProperty, value);

    private static readonly DependencyPropertyKey KeyboardInputKey = DependencyProperty.RegisterAttachedReadOnly(
        "KeyboardInput", typeof(bool), typeof(WorkspaceFocus), new PropertyMetadata(false, UpdateCue));

    public static readonly DependencyProperty KeyboardInputProperty = KeyboardInputKey.DependencyProperty;
    public static bool GetKeyboardInput(Control control) => (bool)control.GetValue(KeyboardInputProperty);

    // A forced system cue survives a switch to the pointer. Keep the input
    // state separate so turning the setting off restores the last modality.
    private static readonly DependencyProperty ForcedProperty = DependencyProperty.RegisterAttached(
        "Forced", typeof(bool), typeof(WorkspaceFocus), new PropertyMetadata(false, UpdateCue));

    private static readonly DependencyPropertyKey ShowCueKey = DependencyProperty.RegisterAttachedReadOnly(
        "ShowCue", typeof(bool), typeof(WorkspaceFocus), new PropertyMetadata(false));

    public static readonly DependencyProperty ShowCueProperty = ShowCueKey.DependencyProperty;
    public static bool GetShowCue(Control control) => (bool)control.GetValue(ShowCueProperty);

    private static void UpdateCue(object owner, DependencyPropertyChangedEventArgs args)
    {
        var control = (Control)owner;
        control.SetValue(ShowCueKey, control.IsKeyboardFocused &&
            (GetKeyboardInput(control) || (bool)control.GetValue(ForcedProperty)));
    }

    private static void OnTrackChanged(DependencyObject owner, DependencyPropertyChangedEventArgs args)
    {
        var control = (Control)owner;
        if ((bool)args.NewValue)
        {
            control.SetResourceReference(ForcedProperty, "display.alwaysShowFocus");
            control.IsKeyboardFocusedChanged += UpdateCue;
            control.AddHandler(Mouse.PreviewMouseDownEvent, new MouseButtonEventHandler(OnPointer), true);
            control.AddHandler(Keyboard.PreviewKeyDownEvent, new KeyEventHandler(OnKey), true);
            control.AddHandler(Keyboard.GotKeyboardFocusEvent, new KeyboardFocusChangedEventHandler(OnFocus), true);
            control.AddHandler(Keyboard.LostKeyboardFocusEvent, new KeyboardFocusChangedEventHandler(OnFocus), true);
            if (control.IsKeyboardFocused)
                control.SetValue(KeyboardInputKey, InputManager.Current.MostRecentInputDevice is KeyboardDevice);
        }
        else
        {
            control.IsKeyboardFocusedChanged -= UpdateCue;
            control.ClearValue(ForcedProperty);
            control.PreviewMouseDown -= OnPointer;
            control.PreviewKeyDown -= OnKey;
            control.GotKeyboardFocus -= OnFocus;
            control.LostKeyboardFocus -= OnFocus;
            control.ClearValue(KeyboardInputKey);
            control.ClearValue(ShowCueKey);
        }
    }

    private static void OnPointer(object sender, MouseButtonEventArgs args) =>
        ((Control)sender).SetValue(KeyboardInputKey, false);

    private static void OnKey(object sender, KeyEventArgs args) =>
        ((Control)sender).SetValue(KeyboardInputKey, true);

    private static void OnFocus(object sender, KeyboardFocusChangedEventArgs args)
    {
        // Tab and directional navigation start on the previous control.
        if (args.OriginalSource == sender)
            ((Control)sender).SetValue(KeyboardInputKey,
                args.NewFocus == sender && InputManager.Current.MostRecentInputDevice is KeyboardDevice);
    }
}

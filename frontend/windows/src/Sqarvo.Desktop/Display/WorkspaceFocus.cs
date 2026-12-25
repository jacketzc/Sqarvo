using System.Windows;
using System.Windows.Controls.Primitives;
using System.Windows.Input;

namespace Sqarvo.Desktop.Display;

/// <summary>Tracks input on individual workspace buttons, including changes without a focus move.</summary>
public static class WorkspaceFocus
{
    public static readonly DependencyProperty TrackProperty = DependencyProperty.RegisterAttached(
        "Track", typeof(bool), typeof(WorkspaceFocus), new PropertyMetadata(false, OnTrackChanged));

    public static bool GetTrack(ButtonBase button) => (bool)button.GetValue(TrackProperty);
    public static void SetTrack(ButtonBase button, bool value) => button.SetValue(TrackProperty, value);

    private static readonly DependencyPropertyKey KeyboardInputKey = DependencyProperty.RegisterAttachedReadOnly(
        "KeyboardInput", typeof(bool), typeof(WorkspaceFocus), new PropertyMetadata(false));

    public static readonly DependencyProperty KeyboardInputProperty = KeyboardInputKey.DependencyProperty;
    public static bool GetKeyboardInput(ButtonBase button) => (bool)button.GetValue(KeyboardInputProperty);

    private static void OnTrackChanged(DependencyObject owner, DependencyPropertyChangedEventArgs args)
    {
        var button = (ButtonBase)owner;
        if ((bool)args.NewValue)
        {
            button.AddHandler(Mouse.PreviewMouseDownEvent, new MouseButtonEventHandler(OnPointer), true);
            button.AddHandler(Keyboard.PreviewKeyDownEvent, new KeyEventHandler(OnKey), true);
            button.AddHandler(Keyboard.GotKeyboardFocusEvent, new KeyboardFocusChangedEventHandler(OnFocus), true);
            button.AddHandler(Keyboard.LostKeyboardFocusEvent, new KeyboardFocusChangedEventHandler(OnFocus), true);
            if (button.IsKeyboardFocused)
                button.SetValue(KeyboardInputKey, InputManager.Current.MostRecentInputDevice is KeyboardDevice);
        }
        else
        {
            button.PreviewMouseDown -= OnPointer;
            button.PreviewKeyDown -= OnKey;
            button.GotKeyboardFocus -= OnFocus;
            button.LostKeyboardFocus -= OnFocus;
            button.ClearValue(KeyboardInputKey);
        }
    }

    private static void OnPointer(object sender, MouseButtonEventArgs args) =>
        ((ButtonBase)sender).SetValue(KeyboardInputKey, false);

    private static void OnKey(object sender, KeyEventArgs args) =>
        ((ButtonBase)sender).SetValue(KeyboardInputKey, true);

    private static void OnFocus(object sender, KeyboardFocusChangedEventArgs args)
    {
        // Tab and directional navigation start on the previous control.
        if (args.OriginalSource == sender)
            ((ButtonBase)sender).SetValue(KeyboardInputKey,
                args.NewFocus == sender && InputManager.Current.MostRecentInputDevice is KeyboardDevice);
    }
}

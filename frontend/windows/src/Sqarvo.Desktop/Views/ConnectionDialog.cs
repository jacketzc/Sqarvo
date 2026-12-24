using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Input;
using Microsoft.Win32;
using Sqarvo.Infrastructure.Rpc;

namespace Sqarvo.Desktop.Views;

internal sealed class ConnectionDialog : Window
{
    // Preferred logical width from dialogs.connection, pending a shared metric.
    private const double PreferredWidth = 560;
    private readonly TextBlock odbc = new() { Text = "Microsoft ODBC Driver 18 for SQL Server", TextWrapping = TextWrapping.Wrap };
    private readonly ComboBox drivers = new(), tls = new();
    private readonly TextBox alias = new(), path = new(), host = new(), port = new(), user = new(), database = new();
    private readonly CheckBox readOnly = new();
    private readonly PasswordBox password = new();
    private readonly Label databaseLabel;
    private readonly StackPanel fileFields = new(), serverFields = new(), form = new();
    private readonly TextBlock feedback = new() { TextWrapping = TextWrapping.Wrap };
    private readonly ProfileEditor editor;
    private readonly ProfileInfo? original;
    private readonly CancellationToken token;
    private readonly Grid actions;
    private bool busy;
    internal ProfileInfo? Saved { get; private set; }
    internal bool Connect { get; private set; }

    internal ConnectionDialog(Window parent, DriverChoice[] choices, ProfileInfo? profile,
        ProfileEditor editor, CancellationToken token)
    {
        Owner = parent;
        this.editor = editor;
        original = profile;
        this.token = token;
        AutomationProperties.SetAutomationId(this, "dialogs.connection");
        WindowStartupLocation = WindowStartupLocation.CenterOwner;
        SetResourceReference(TitleProperty, profile == null ? "dialogs.title_new" : "dialogs.title_edit");
        SetResourceReference(FontFamilyProperty, "display.fontFamily");
        SetResourceReference(FontSizeProperty, "font_ui");
        SetResourceReference(BackgroundProperty, "display.background");
        SetResourceReference(ForegroundProperty, "display.foreground");
        SetResourceReference(LanguageProperty, "display.language");
        var work = parent is MainWindow shell ? shell.WorkArea() : SystemParameters.WorkArea;
        MaxHeight = parent is { ActualHeight: > 0 } ? Math.Min(parent.ActualHeight, work.Height) : work.Height;
        MaxWidth = parent is { ActualWidth: > 0 } ? Math.Min(parent.ActualWidth, work.Width) : work.Width;
        Width = Math.Min(PreferredWidth, MaxWidth);
        SizeToContent = SizeToContent.Height;
        var content = new Grid();
        content.SetResourceReference(MarginProperty, "gap_page_all");
        Content = content;
        content.RowDefinitions.Add(new RowDefinition());
        content.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        content.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        content.Children.Add(new ScrollViewer
        {
            Content = form, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Focusable = false
        });
        Row(form, drivers, "driver");
        Row(form, alias, "alias");
        form.Children.Add(fileFields);
        Row(fileFields, path, "file_path", "path");
        path.SetResourceReference(ToolTipProperty, "dialogs.file_path_tooltip");
        Button pick = ButtonFor("dialogs.file_chooser_title", "choose");
        pick.HorizontalAlignment = HorizontalAlignment.Left;
        pick.Click += (_, _) =>
        {
            var dialog = new OpenFileDialog { Title = Text("dialogs.file_chooser_title"),
                CheckFileExists = true, Multiselect = false, RestoreDirectory = true, AddToRecent = false };
            if (dialog.ShowDialog(this) == true) path.Text = dialog.FileName;
        };
        fileFields.Children.Add(pick);
        readOnly.SetResourceReference(ContentProperty, "dialogs.row_read_only");
        AutomationProperties.SetAutomationId(readOnly, "connection.read_only");
        fileFields.Children.Add(readOnly);
        form.Children.Add(serverFields);
        AutomationProperties.SetAutomationId(odbc, "connection.odbc");
        serverFields.Children.Add(odbc);
        serverFields.Children.Add(EndpointFields());
        databaseLabel = Row(serverFields, database, "database");
        Row(serverFields, user, "username");
        Row(serverFields, tls, "tls");
        Row(serverFields, password, "password");
        var note = new TextBlock { TextWrapping = TextWrapping.Wrap };
        var title = new Run();
        title.SetResourceReference(Run.TextProperty, "dialogs.credential_note_title");
        var detail = new Run();
        detail.SetResourceReference(Run.TextProperty, "dialogs.credential_note_subtitle");
        note.Inlines.Add(title);
        note.Inlines.Add(new LineBreak());
        note.Inlines.Add(detail);
        note.SetResourceReference(TextBlock.ForegroundProperty, "display.secondary");
        note.SetResourceReference(TextBlock.FontSizeProperty, "font_status");
        note.SetResourceReference(MarginProperty, "gap_xs_all");
        AutomationProperties.SetAutomationId(note, "connection.credential_note");
        serverFields.Children.Add(note);
        feedback.SetResourceReference(MarginProperty, "gap_md_all");
        AutomationProperties.SetLiveSetting(feedback, AutomationLiveSetting.Polite);
        Grid.SetRow(feedback, 1);
        content.Children.Add(feedback);
        actions = BuildActions();
        Grid.SetRow(actions, 2);
        content.Children.Add(actions);

        drivers.SelectionChanged += (_, _) => ChangeDriver();
        foreach (var driver in choices)
        {
            var item = new ComboBoxItem { Content = driver.Name, Tag = driver.Id };
            AutomationProperties.SetAutomationId(item, "driver." + driver.Id);
            drivers.Items.Add(item);
            if (profile?.Fields.Driver == driver.Id) drivers.SelectedItem = item;
        }
        if (profile == null) drivers.SelectedIndex = 0;
        else
        {
            drivers.IsEnabled = false;
            alias.Text = profile.Fields.Alias;
            if (profile.HasCredential) TrackCredentialHint(profile.Fields);
        }
        Closing += (_, e) => e.Cancel = busy;
        Closed += (_, _) => password.Clear();
    }

    private string Text(string key) => (string)FindResource(key);

    private void TrackCredentialHint(ProfileFields saved)
    {
        // Mirror ConnectionDraft.SameTarget for the hint only. ConnectionEdit
        // still decides whether to use a stored credential on submission.
        bool replacement = false;
        void Refresh()
        {
            if (!replacement && Driver == saved.Driver && host.Text == saved.Host &&
                int.TryParse(port.Text, out int number) && number == saved.Port &&
                user.Text == saved.Username && database.Text == saved.Database)
                password.SetResourceReference(ToolTipProperty, "dialogs.prefill_from_store");
            else
                password.ClearValue(ToolTipProperty);
        }

        foreach (var field in new[] { host, port, user, database })
            field.TextChanged += (_, _) => Refresh();
        drivers.SelectionChanged += (_, _) => Refresh();
        password.PasswordChanged += (_, _) =>
        {
            using var entered = password.SecurePassword;
            replacement = entered.Length != 0;
            Refresh();
        };
        Refresh();
    }

    private Grid EndpointFields()
    {
        var pair = new Grid();
        var hostField = new StackPanel();
        var portField = new StackPanel();
        Row(hostField, host, "host");
        Row(portField, port, "port");
        pair.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        pair.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        pair.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(3, GridUnitType.Star) });
        pair.ColumnDefinitions.Add(new ColumnDefinition());
        hostField.SetResourceReference(MarginProperty, "gap_md_end");
        Grid.SetColumn(portField, 1);
        pair.Children.Add(hostField);
        pair.Children.Add(portField);
        // Keep the same controls and keyboard order when the port needs its own row.
        port.SetResourceReference(MinWidthProperty, "design_property_label_width");
        pair.SizeChanged += (_, e) =>
        {
            bool stack = e.NewSize.Width / 4 < port.MinWidth;
            if (stack == (Grid.GetRow(portField) == 1)) return;
            Grid.SetColumnSpan(hostField, stack ? 2 : 1);
            Grid.SetRow(portField, stack ? 1 : 0);
            Grid.SetColumn(portField, stack ? 0 : 1);
            Grid.SetColumnSpan(portField, stack ? 2 : 1);
            hostField.SetResourceReference(MarginProperty, stack ? "gap_none_end" : "gap_md_end");
        };
        return pair;
    }

    private Grid BuildActions()
    {
        var test = ButtonFor("dialogs.btn_test", "test");
        test.HorizontalAlignment = HorizontalAlignment.Left;
        test.Click += async (_, _) => await SubmitAsync("test");
        var cancel = ButtonFor("dialogs.btn_cancel", "cancel");
        cancel.IsCancel = true;
        string command = original == null ? "save_connect" : "save";
        var save = ButtonFor("dialogs.btn_" + command, command);
        ConfigureDefault(save);
        save.SetResourceReference(MinHeightProperty, "fs_action_min_height");
        save.SetResourceReference(BackgroundProperty, "brand.primary");
        save.SetResourceReference(ForegroundProperty, "brand.onAccent");
        save.SetResourceReference(ToolTipProperty,
            original == null ? "dialogs.save_connect_tooltip" : "dialogs.save_only_tooltip");
        save.Click += async (_, _) => await SubmitAsync(command);
        return new ActionGrid(test, cancel, save);
    }

    private void ConfigureDefault(Button save)
    {
        // Leave Enter to WPF and the IME. A composition commit must not also save.
        save.IsDefault = true;
        TextCompositionEventHandler composition = (_, e) =>
        {
            if (e.RoutedEvent == TextCompositionManager.PreviewTextInputStartEvent &&
                e.TextComposition.AutoComplete == TextCompositionAutoComplete.On) return;
            save.IsDefault = e.RoutedEvent == TextCompositionManager.PreviewTextInputEvent;
        };
        form.AddHandler(TextCompositionManager.PreviewTextInputStartEvent, composition, true);
        form.AddHandler(TextCompositionManager.PreviewTextInputUpdateEvent, composition, true);
        form.AddHandler(TextCompositionManager.PreviewTextInputEvent, composition, true);
        form.AddHandler(Keyboard.LostKeyboardFocusEvent,
            new KeyboardFocusChangedEventHandler((_, _) => save.IsDefault = true), true);
    }

    private sealed class ActionGrid : Grid
    {
        private readonly Button test, cancel, save;

        internal ActionGrid(Button test, Button cancel, Button save)
        {
            (this.test, this.cancel, this.save) = (test, cancel, save);
            ColumnDefinitions.Add(new ColumnDefinition());
            ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            SetColumn(save, 2);
            foreach (var button in new[] { test, cancel, save })
            {
                RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
                Children.Add(button);
            }
            cancel.HorizontalAlignment = save.HorizontalAlignment = HorizontalAlignment.Right;
        }

        protected override Size MeasureOverride(Size available)
        {
            // Auto columns can make ActualWidth exceed the clipped viewport.
            // Decide from the incoming constraint and the current localized labels.
            var natural = new Size(double.PositiveInfinity, double.PositiveInfinity);
            foreach (Button button in Children) button.Measure(natural);
            double trailing = cancel.DesiredSize.Width + save.DesiredSize.Width;
            bool wrap = test.DesiredSize.Width + trailing > available.Width;
            bool separate = trailing > available.Width;
            SetColumnSpan(test, wrap ? 3 : 1);
            SetColumn(cancel, separate ? 2 : 1);
            SetRow(cancel, wrap ? 1 : 0);
            SetRow(save, separate ? 2 : wrap ? 1 : 0);
            return base.MeasureOverride(available);
        }
    }

    private static Button ButtonFor(string key, string id)
    {
        var button = new Button();
        button.SetResourceReference(ContentProperty, key);
        button.SetResourceReference(AutomationProperties.NameProperty, key);
        button.SetResourceReference(MinHeightProperty, "fs_button_min_height");
        button.SetResourceReference(MarginProperty, "gap_xs_all");
        AutomationProperties.SetAutomationId(button, "connection." + id);
        return button;
    }

    private static Label Row(Panel parent, Control control, string key, string? id = null)
    {
        var label = new Label { Target = control, Content = new TextBlock { TextWrapping = TextWrapping.Wrap } };
        SetLabel(label, key);
        control.SetResourceReference(MinHeightProperty, "min_target");
        AutomationProperties.SetLabeledBy(control, label);
        AutomationProperties.SetAutomationId(control, "connection." + (id ?? key));
        parent.Children.Add(label);
        parent.Children.Add(control);
        return label;
    }

    private static void SetLabel(Label label, string key)
    {
        ((TextBlock)label.Content).SetResourceReference(TextBlock.TextProperty, "dialogs.row_" + key);
        label.SetResourceReference(AutomationProperties.NameProperty, "dialogs.row_" + key);
    }

    private string Driver => (string)((ComboBoxItem)drivers.SelectedItem).Tag;

    private void ChangeDriver()
    {
        var fields = original?.Fields ?? ProfileFields.Defaults(Driver);
        var file = Driver == "sqlite";
        fileFields.Visibility = file ? Visibility.Visible : Visibility.Collapsed;
        odbc.Visibility = Driver == "sqlserver" ? Visibility.Visible : Visibility.Collapsed;
        serverFields.Visibility = file ? Visibility.Collapsed : Visibility.Visible;
        bool useDefault = Driver is "postgresql" or "sqlserver";
        SetLabel(databaseLabel, useDefault ? "default_database" : "database");
        database.SetResourceReference(ToolTipProperty,
            useDefault ? "dialogs.default_database_tooltip" : "dialogs.database_tooltip");
        password.Clear();
        host.Text = fields.Host;
        port.Text = fields.Port.ToString();
        user.Text = fields.Username;
        database.Text = fields.Database;
        path.Text = fields.Path;
        readOnly.IsChecked = fields.ReadOnly;
        feedback.Text = "";
        tls.Items.Clear();
        string[] choices = Driver switch
        {
            "sqlite" => ["Disabled"],
            "postgresql" => ["VerifyFull", "Disabled"],
            "sqlserver" => ["VerifyFull", "Required"],
            _ => ["VerifyFull", "VerifyCa", "Required", "Preferred", "Disabled"]
        };
        foreach (var mode in choices.Append(fields.Tls).Distinct())
        {
            var item = new ComboBoxItem { Tag = mode, Content = mode };
            if (Driver == "sqlserver" && mode == "Required")
                item.SetResourceReference(ContentProperty, "dialogs.tls_sqlserver_required");
            tls.Items.Add(item);
            if (fields.Tls == mode) tls.SelectedItem = item;
        }
    }

    private async Task SubmitAsync(string command)
    {
        if (busy || token.IsCancellationRequested) return;
        AutomationProperties.SetAutomationId(feedback, "connection.feedback");
        bool file = Driver == "sqlite";
        int number = 0;
        string? missing = file ? (string.IsNullOrWhiteSpace(path.Text) ? "dialogs.file_chooser_title" : null)
            : string.IsNullOrWhiteSpace(host.Text) ? "dialogs.form_host_required"
            : !int.TryParse(port.Text, out number) || number is < 1 or > 65535 ? "dialogs.form_port_range"
            : string.IsNullOrWhiteSpace(user.Text) ? "dialogs.form_username_required" : null;
        if (missing != null) { feedback.Text = Text(missing); return; }
        var fields = new ProfileFields(Driver, alias.Text, file ? path.Text : "", file && readOnly.IsChecked == true,
            file ? "" : host.Text, number, file ? "" : user.Text, file ? "" : database.Text,
            (string)((ComboBoxItem)tls.SelectedItem).Tag);
        busy = true;
        form.IsEnabled = actions.IsEnabled = false;
        feedback.Text = Text(command == "test" ? "startup.desc_testing" : "shell.title_connecting");
        bool uncertain = false;
        try
        {
            if (command == "test")
            {
                var result = await editor.TestAsync(fields, password.Password, token);
                feedback.Text = Text("dialogs.test_success").Replace("{latency}", result.Millis.ToString())
                    .Replace("{version}", result.Version == "" ? Text("dialogs.test_unknown_version") : result.Version);
                AutomationProperties.SetAutomationId(feedback, "connection.success");
            }
            else
            {
                Saved = await editor.SaveAsync(fields, password.Password, token);
                Connect = command == "save_connect";
            }
        }
        catch (Exception ex)
        {
            string code = WorkspaceService.FailureCode(ex);
            uncertain = code == "connection.outcome_unknown";
            string key = code switch
            {
                "profile.revision_conflict" => "dialogs.profile_revision_conflict",
                "credential.database_changed" => "dialogs.form_password_required_database_changed",
                "credential.required" => "dialogs.profile_password_required",
                _ => "shell.title_connect_failed"
            };
            feedback.Text = Text(key) + " · " + code;
            if (code == "sqlserver.odbc_missing") feedback.Text += " · " + odbc.Text;
            if (code == "connection.tls_trust_requires_new_profile")
                feedback.Text += " · " + Text("dialogs.title_new");
        }
        finally
        {
            busy = false;
            form.IsEnabled = actions.IsEnabled = true;
            if (uncertain || editor.CleanupError != null)
            {
                foreach (Button button in actions.Children) button.IsEnabled = button.IsCancel;
                if (editor.CleanupError != null) feedback.Text += " · " + editor.CleanupError;
            }
        }
        if (Saved != null) DialogResult = true;
    }
}

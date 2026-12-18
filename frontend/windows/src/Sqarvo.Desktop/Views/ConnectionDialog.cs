using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Microsoft.Win32;
using Sqarvo.Infrastructure.Rpc;

namespace Sqarvo.Desktop.Views;

internal sealed class ConnectionDialog : Window
{
    private readonly TextBlock odbc = new() { Text = "Microsoft ODBC Driver 18 for SQL Server", TextWrapping = TextWrapping.Wrap };
    private readonly ComboBox drivers = new(), tls = new();
    private readonly TextBox alias = new(), path = new(), host = new(), port = new(), user = new(), database = new();
    private readonly CheckBox readOnly = new();
    private readonly PasswordBox password = new();
    private readonly StackPanel fileFields = new(), serverFields = new(), form = new();
    private readonly TextBlock feedback = new() { TextWrapping = TextWrapping.Wrap };
    private readonly ProfileEditor editor;
    private readonly ProfileInfo? original;
    private readonly CancellationToken token;
    private readonly StackPanel actions = new() { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right };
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
        SetResourceReference(FontSizeProperty, "font_ui");
        SetResourceReference(BackgroundProperty, "display.background");
        SetResourceReference(ForegroundProperty, "display.foreground");
        SetResourceReference(LanguageProperty, "display.language");
        SetResourceReference(WidthProperty, "schema_dialog_small_width");
        MaxHeight = SystemParameters.WorkArea.Height;
        MaxWidth = SystemParameters.WorkArea.Width;
        SizeToContent = SizeToContent.Height;
        var content = new StackPanel();
        content.SetResourceReference(MarginProperty, "gap_page_all");
        Content = new ScrollViewer { Content = content, VerticalScrollBarVisibility = ScrollBarVisibility.Auto };
        content.Children.Add(form);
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
        fileFields.Children.Add(readOnly);
        form.Children.Add(serverFields);
        AutomationProperties.SetAutomationId(odbc, "connection.odbc");
        serverFields.Children.Add(odbc);
        Row(serverFields, host, "host");
        Row(serverFields, port, "port");
        Row(serverFields, user, "username");
        Row(serverFields, database, "database");
        Row(serverFields, tls, "tls");
        Row(serverFields, password, "password");
        if (profile?.HasCredential == true)
            password.SetResourceReference(ToolTipProperty, "dialogs.profile_password_required");
        feedback.SetResourceReference(MarginProperty, "gap_md_all");
        AutomationProperties.SetLiveSetting(feedback, AutomationLiveSetting.Polite);
        content.Children.Add(feedback);
        content.Children.Add(actions);
        foreach (var command in new[] { "test", "save", "save_connect", "cancel" })
        {
            var button = ButtonFor("dialogs.btn_" + command, command);
            if (command == "save_connect")
            {
                button.SetResourceReference(BackgroundProperty, "brand.primary");
                button.SetResourceReference(ForegroundProperty, "brand.onAccent");
            }
            if (command == "cancel") button.IsCancel = true;
            else button.Click += async (_, _) => await SubmitAsync(command);
            actions.Children.Add(button);
        }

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
        }
        Closing += (_, e) => e.Cancel = busy;
        Closed += (_, _) => password.Clear();
    }

    private string Text(string key) => (string)FindResource(key);

    private static Button ButtonFor(string key, string id)
    {
        var button = new Button();
        button.SetResourceReference(ContentProperty, key);
        button.SetResourceReference(MarginProperty, "gap_xs_all");
        AutomationProperties.SetAutomationId(button, "connection." + id);
        return button;
    }

    private static void Row(Panel parent, Control control, string key, string? id = null)
    {
        var label = new Label { Target = control };
        label.SetResourceReference(ContentProperty, "dialogs.row_" + key);
        AutomationProperties.SetLabeledBy(control, label);
        AutomationProperties.SetAutomationId(control, "connection." + (id ?? key));
        parent.Children.Add(label);
        parent.Children.Add(control);
    }

    private string Driver => (string)((ComboBoxItem)drivers.SelectedItem).Tag;

    private void ChangeDriver()
    {
        var fields = original?.Fields ?? ProfileFields.Defaults(Driver);
        var file = Driver == "sqlite";
        fileFields.Visibility = file ? Visibility.Visible : Visibility.Collapsed;
        odbc.Visibility = Driver == "sqlserver" ? Visibility.Visible : Visibility.Collapsed;
        serverFields.Visibility = file ? Visibility.Collapsed : Visibility.Visible;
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

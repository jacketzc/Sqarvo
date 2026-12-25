# shell.window: discover the application's own window, then request normal close.
param([Parameter(Mandatory)][string]$Exe, [switch]$IsolatedDesktop, [switch]$Workspace,
    [switch]$MissingService, [switch]$Connection, [switch]$Drafts, [switch]$ServiceExit,
    [switch]$HeadlessConnection)
$ErrorActionPreference = 'Stop'
$timer = [Diagnostics.Stopwatch]::StartNew()
$root = Join-Path ([IO.Path]::GetTempPath()) ("sqarvo-uia-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $root | Out-Null
$case = [ordered]@{test='shell.window'; outcome='BLOCKED'; step='environment'; expected='isolated desktop and executable'; actual='unavailable'; duration=0}
$process = $null
function Wait-MainWindow($process) {
    $condition = New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::ProcessIdProperty, $process.Id)
    while ($timer.Elapsed.TotalSeconds -lt 20 -and !$process.HasExited) {
        $window = [Windows.Automation.AutomationElement]::RootElement.FindFirst([Windows.Automation.TreeScope]::Children, $condition)
        if ($window -and $window.Current.AutomationId -eq 'shell.window' -and
            $window.Current.ControlType -eq [Windows.Automation.ControlType]::Window -and
            $window.Current.Name -match 'Sqarvo') { return $window }
        Start-Sleep -Milliseconds 100
    }
    throw 'Window unavailable'
}
function Assert-UnusedProfile {
    $local = [Environment]::GetFolderPath('LocalApplicationData')
    $roaming = [Environment]::GetFolderPath('ApplicationData')
    if (!$local -or !$roaming) { throw 'Known folders unavailable' }
    $config = Join-Path $roaming 'sqarvo\Sqarvo\config'
    foreach ($file in @("$config\connections.json", "$config\mcp.json",
        "$config\Sqarvo\connections.json", "$local\Sqarvo\connections.json")) {
        if (Test-Path -LiteralPath $file) { throw 'Profile already in use' }
    }
    if ((Test-Path -LiteralPath $config) -and
        (Get-ChildItem -LiteralPath $config -Force -Filter 'connections.json.tmp-*')) {
        throw 'Interrupted profile write'
    }
}
function Find-Control($id, $scope = $window) {
    $condition = New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::AutomationIdProperty, $id)
    $limit = [Diagnostics.Stopwatch]::StartNew()
    do {
        $control = $scope.FindFirst([Windows.Automation.TreeScope]::Descendants, $condition)
        if ($control) { return $control }
        Start-Sleep -Milliseconds 100
    } while ($limit.Elapsed.TotalSeconds -lt 20 -and !$process.HasExited)
    throw "Missing $id"
}
function Invoke-Control($control) {
    $control.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
}
# tabs, shell.toolbar.new_query. Two local pages must not displace the fixed Objects page.
function Test-Drafts {
    $case.step = 'independent query drafts'
    $case.expected = 'two unbound drafts, local reason, MRU and fixed Objects'
    foreach ($i in 1,2) {
        Invoke-Control (Find-Control 'shell.toolbar.new_query')
        $page = Find-Control "query.$i"
        $null = Find-Control 'tabs.query.editor' $page
        $null = Find-Control 'query.unbound' $page
    }
    Set-DisplayOption 'language' 'zh'
    if ((Find-Control 'query.2').Current.Name -ne ([string][char]0x67E5 + [char]0x8BE2 + ' 2')) { throw 'Chinese draft' }
    Set-DisplayOption 'language' 'en'
    if ((Find-Control 'query.2').Current.Name -cne 'Query 2') { throw 'English draft' }
    foreach ($i in 2,1) {
        $page = Find-Control "query.$i"
        if (!$page.GetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern).Current.IsSelected) {
            throw 'Unexpected page'
        }
        Invoke-Control (Find-Control 'tabs.tab_close' $page)
        Start-Sleep -Milliseconds 200
    }
    if (!(Find-Control 'objects.page').GetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern).Current.IsSelected) {
        throw 'Objects was not restored'
    }
}
# shell.window: deliberate fault only on this test window's exact owned, newly launched child.
function Test-ServiceExit {
    $case.step = 'owned service exit'
    $case.expected = 'draft survives, explicit restart, new owned service, no duplicate workspace'
    $childPath = Join-Path (Split-Path $Exe) 'sqarvo-backend.exe'
    Invoke-Control (Find-Control 'shell.toolbar.new_query')
    $before = (Find-Control 'query.unbound').GetRuntimeId() -join '-'
    $peers = @(Get-Process -Name sqarvo-backend)
    if ($peers.Count -ne 1) { throw 'Unexpected service count' }
    $peer = $peers[0]
    $null = $peer.Handle
    $owned = Get-CimInstance Win32_Process -Filter "ProcessId=$($peer.Id) AND ParentProcessId=$($process.Id)" -Property ProcessId,ParentProcessId
    if (!$owned -or $peer.Path -ne $childPath -or $peer.StartTime -lt $process.StartTime -or
        $peer.HasExited -or $process.HasExited) { throw 'Unverified instance' }
    $peer.Kill()
    if (!$peer.WaitForExit(5000)) { throw 'Exit timeout' }
    $restart = Find-Control 'shell.service.restart'
    if (!$restart.Current.IsEnabled -or (Get-Process -Name sqarvo-backend -ErrorAction SilentlyContinue)) {
        throw 'Unexpected automatic restart'
    }
    Invoke-Control $restart
    $limit = [Diagnostics.Stopwatch]::StartNew()
    do {
        Start-Sleep -Milliseconds 150
        $new = @(Get-Process -Name sqarvo-backend -ErrorAction SilentlyContinue)
        if ($new.Count -eq 1 -and $new[0].Path -eq $childPath -and
            (Find-Control 'shell.toolbar.connect').Current.IsEnabled) { break }
    } while ($limit.Elapsed.TotalSeconds -lt 15)
    if ($new.Count -ne 1 -or $new[0].Path -ne $childPath -or !(Find-Control 'shell.toolbar.connect').Current.IsEnabled -or
        $before -ne ((Find-Control 'query.unbound').GetRuntimeId() -join '-')) { throw 'Lost workspace' }
    Invoke-Control (Find-Control 'tabs.tab_close')
    $null = Find-Control 'objects.page'
}
# dialogs.connection.fields, dialogs.connection.fields.database, dialogs.connection.credential_note,
# dialogs.connection.actions.save, dialogs.connection.fields.password, dialogs.connection.status
# -Exe <Release x64 Sqarvo.exe> -HeadlessConnection. Use the built WPF controls
# without showing a window or connecting to a service.
function Test-HeadlessConnection {
    $case.test = 'dialogs.connection'
    $case.expected = 'driver fields, credential reuse hint, reachable default action and submit guards'
    $bin = Split-Path -Parent $Exe
    $sdk = (Get-Content -Raw "$PSScriptRoot/../../../frontend/windows/global.json" | ConvertFrom-Json).sdk.version
    $dotnet = (Get-Command dotnet.exe -ErrorAction SilentlyContinue).Source
    if (!$dotnet -or !(Test-Path "$bin/Sqarvo.dll")) { return }
    $compiler = "$(Split-Path $dotnet)/sdk/$sdk/Roslyn/bincore/csc.dll"
    if (!(Test-Path $compiler)) { return }
    $case.outcome = 'FAIL'
    $case.step = 'compile isolated form checks'
    # Use the existing Infrastructure test assembly grant for synthetic ProfileInfo.
    $target = "$root/Sqarvo.IntegrationTests"
    $libs = 'Sqarvo','Sqarvo.Core','Sqarvo.Infrastructure','Google.Protobuf','Grpc.Core.Api'
    foreach ($lib in $libs) { Copy-Item "$bin/$lib.dll" -Destination $root }
    $refs = ($libs + @('System.Private.CoreLib','System.Runtime','System.Collections','System.Linq','System.Console',
        'System.ObjectModel','System.ComponentModel','System.ComponentModel.Primitives','System.Threading','WindowsBase','System.Xaml',
        'PresentationCore','PresentationFramework','UIAutomationTypes')) | ForEach-Object { "-reference:$bin/$_.dll" }
    @'
using System;
using System.Collections.Generic;
using System.Linq;
using System.Reflection;
using System.Threading;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using Sqarvo.Desktop.Display;
using Sqarvo.Infrastructure.Connections;
using Sqarvo.Infrastructure.Rpc;
using Sqarvo.Services.V1;
using Sqarvo.Services.V1.Profiles;

static class FormChecks
{
    // Use WPF's hit test in the constrained form. A clipped button still exists
    // in the logical tree and can even raise Click when called directly.
    static void InvokePrimary(FrameworkElement content, Button primary, string step)
    {
        var target = primary.TranslatePoint(new Point(primary.RenderSize.Width / 2,
            primary.RenderSize.Height / 2), content);
        var hit = VisualTreeHelper.HitTest(content, target)?.VisualHit;
        if (!primary.IsEnabled || hit == null || (hit != primary && !primary.IsAncestorOf(hit)))
            throw new Exception("unreachable primary command " + step);
        primary.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
    }

    static void CheckDefault(Button primary, FrameworkElement field)
    {
        if (!primary.IsDefault) throw new Exception("missing default save command");
        var input = new TextComposition(InputManager.Current, field, "", TextCompositionAutoComplete.Off);
        void Raise(RoutedEvent phase) => field.RaiseEvent(
            new TextCompositionEventArgs(Keyboard.PrimaryDevice, input) { RoutedEvent = phase });
        Raise(TextCompositionManager.PreviewTextInputStartEvent);
        Raise(TextCompositionManager.PreviewTextInputUpdateEvent);
        if (primary.IsDefault) throw new Exception("IME Enter would save");
        Raise(TextCompositionManager.PreviewTextInputEvent);
        if (!primary.IsDefault) throw new Exception("default command lost after IME");
        Raise(TextCompositionManager.PreviewTextInputStartEvent);
        field.RaiseEvent(new KeyboardFocusChangedEventArgs(Keyboard.PrimaryDevice, 0, field, null)
            { RoutedEvent = Keyboard.LostKeyboardFocusEvent });
        if (!primary.IsDefault) throw new Exception("default command lost on blur");
    }

    // Re-enter while the real submit path disables the controls. The first
    // request stops at the missing credential check, before any RPC.
    static void CheckReentry(Button primary, TextBlock feedback)
    {
        bool attempted = false, blocked = false;
        void Repeat(object sender, DependencyPropertyChangedEventArgs e)
        {
            if (primary.IsEnabled || attempted) return;
            attempted = true;
            feedback.Text = "";
            primary.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            blocked = feedback.Text == "" && !primary.IsEnabled;
        }
        primary.IsEnabledChanged += Repeat;
        primary.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        primary.IsEnabledChanged -= Repeat;
        if (!blocked || !primary.IsEnabled || !feedback.Text.Contains("credential.required"))
            throw new Exception("repeat submit guard");
    }

    static void CheckReuse(Func<string, FrameworkElement> find, string hint)
    {
        var password = (PasswordBox)find("password");
        void Expect(bool reuse, string step)
        {
            if (Equals(password.ToolTip, hint) != reuse) throw new Exception("credential hint " + step);
        }
        Expect(true, "after host restore");
        ((TextBox)find("alias")).Text = "renamed";
        ((ComboBox)find("tls")).SelectedIndex = 1;
        Expect(true, "alias and TLS");
        foreach (var id in new[] { "host", "port", "database", "username" })
        {
            var field = (TextBox)find(id);
            var saved = field.Text;
            field.Text = id == "port" ? "1434" : saved.ToUpperInvariant();
            Expect(false, id);
            field.Text = "";
            Expect(false, "empty " + id);
            field.Text = id == "port" ? "0" + saved : saved;
            Expect(true, "restore " + id);
        }
        password.Password = Guid.NewGuid().ToString();
        Expect(false, "replacement");
        password.Clear();
        Expect(true, "replacement cleared");
    }

    static IEnumerable<FrameworkElement> Controls(FrameworkElement parent)
    {
        if (parent is not Window && parent.Visibility != Visibility.Visible) yield break;
        yield return parent;
        foreach (var child in LogicalTreeHelper.GetChildren(parent).OfType<FrameworkElement>())
            foreach (var item in Controls(child)) yield return item;
    }

    [STAThread]
    static int Main()
    {
        try { Run(); return 0; }
        catch (Exception ex) { Console.Error.WriteLine(ex.GetBaseException().Message); return 1; }
    }

    static void Run()
    {
        using var display = new DisplayService(new Application(), new("dark", "compact", "en"),
            () => new Rect(0, 0, 1920, 1280));
        var type = typeof(DisplayService).Assembly.GetType("Sqarvo.Desktop.Views.ConnectionDialog", true);
        DriverChoice[] drivers = [new("sqlserver", "SQL Server"), new("sqlite", "SQLite"), new("mysql", "MySQL")];
        var saved = new ProfileInfo(new SavedConnection(new ConnectionProfile {
            ProfileId = Guid.NewGuid().ToString(), Revision = 1, DisplayName = "fixture",
            Params = new ConnectionParams { DriverId = "sqlserver", Port = 1433, TlsMode = TlsMode.VerifyFull,
                Host = "fixture.invalid", Username = "tester", Database = "sample",
                CredentialRef = "sqarvo:conn/" + Guid.NewGuid().ToString() }
        }));
        foreach (var profile in new[] { null, saved })
        {
            var editor = new ProfileEditor(new ConnectionEdit(null, profile?.Source));
            var dialog = (Window)Activator.CreateInstance(type, BindingFlags.Instance | BindingFlags.NonPublic,
                null, new object[] { null, drivers, profile, editor, CancellationToken.None }, null);
            FrameworkElement Find(string id) => Controls(dialog).SingleOrDefault(
                c => AutomationProperties.GetAutomationId(c) == "connection." + id);
            var content = (FrameworkElement)dialog.Content;
            var host = (TextBox)Find("host");
            bool create = profile == null;
            var primary = (Button)Find(create ? "save_connect" : "save");
            bool reuseHint = Equals(Find("password").ToolTip, display.Text("dialogs.prefill_from_store"));
            if (reuseHint != (profile?.HasCredential == true))
                throw new Exception("initial credential hint");
            string previousHost = host.Text;
            host.Clear();
            foreach (string language in new[] { "en", "zh" })
            foreach (string tier in new[] { "compact", "comfortable", "large" })
            {
                display.SetLanguage(language);
                if (!display.TrySetTier(tier)) throw new Exception("density switch");
                foreach (var size in new[] { new Size(560, 540), new Size(300, 400), new Size(560, 540) })
                {
                    if (Find("feedback") is TextBlock status) status.Text = "";
                    content.Measure(size);
                    content.Arrange(new Rect(size));
                    content.UpdateLayout();
                    if (Find("host") != host || Find("port") == null || Find("test") == null)
                        throw new Exception("controls lost after resize");
                    InvokePrimary(content, primary, language + " " + tier + (size.Width == 300 ? " narrow" : " wide"));
                    if (((TextBlock)Find("feedback")).Text != display.Text("dialogs.form_host_required"))
                        throw new Exception("primary command did not validate");
                }
            }
            var driver = (ComboBox)Find("driver");
            CheckDefault(primary, host);
            display.SetLanguage(create ? "zh" : "en");
            if (driver.IsEnabled != create || Find(create ? "save" : "save_connect") != null ||
                Find(create ? "save_connect" : "save") is not Button save ||
                !Equals(save.Content, display.Text(create ? "dialogs.btn_save_connect" : "dialogs.btn_save")) ||
                Find("cancel") is not Button { IsCancel: true }) throw new Exception("save mode");
            save.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            if (((TextBlock)Find("feedback")).Text != display.Text("dialogs.form_host_required"))
                throw new Exception("empty host validation");
            foreach (var id in new[] { "host", "port", "database", "username", "tls", "password" })
                if (Find(id) is not Control field || AutomationProperties.GetLabeledBy(field) is not Label { Target: var target }
                    || target != field) throw new Exception(id);
            if (Find("odbc") == null || Find("path") != null || Find("credential_note") == null ||
                ((PasswordBox)Find("password")).Password != "" ||
                !Equals(Find("database").ToolTip, display.Text("dialogs.default_database_tooltip")))
                throw new Exception("server fields");
            if (create)
            {
                host.Text = "fixture.invalid";
                ((TextBox)Find("username")).Text = "tester";
                CheckReentry(primary, (TextBlock)Find("feedback"));
                driver.SelectedIndex = 1;
                if (Find("path") == null || Find("read_only") is not CheckBox || Find("credential_note") != null ||
                    Find("host") != null || Find("password") != null || Find("odbc") != null)
                    throw new Exception("SQLite fields");
                Find("test").RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
                if (((TextBlock)Find("feedback")).Text != display.Text("dialogs.file_chooser_title"))
                    throw new Exception("empty file validation");
                driver.SelectedIndex = 2;
                if (!Equals(Find("database").ToolTip, display.Text("dialogs.database_tooltip")) ||
                    Find("credential_note") == null || Find("odbc") != null) throw new Exception("MySQL fields");
            }
            else
            {
                if (((TextBox)Find("alias")).Text != "fixture") throw new Exception("edit prefill");
                host.Text = previousHost;
                CheckReuse(Find, display.Text("dialogs.prefill_from_store"));
            }
            dialog.Close();
            editor.DisposeAsync().GetAwaiter().GetResult();
        }
    }
}
'@ | Set-Content -Encoding Ascii "$target.cs"
    & $dotnet $compiler -nologo -noconfig -nostdlib -target:exe "-out:$target.dll" @refs "$target.cs"
    if ($LASTEXITCODE) { throw 'Form check compilation failed' }
    '{"runtimeOptions":{"framework":{"name":"Microsoft.WindowsDesktop.App","version":"10.0.0"}}}' |
        Set-Content -Encoding Ascii "$target.runtimeconfig.json"
    $case.step = 'check new and edit forms'
    & $dotnet "$target.dll"
    if ($LASTEXITCODE) { throw 'Form checks failed' }
    $case.actual = $case.expected
    $case.outcome = 'PASS'
}

# shell.toolbar.connect, dialogs.connection. A fresh file is created in the per-run directory.
# Exercise the production TestConnection RPC without saving a profile or touching the clipboard.
function Test-ConnectionDialog {
    $case.step = 'connection dialog'
    $case.expected = 'successful SQLite test and unchanged file selection'
    $database = Join-Path $root 'synthetic.sqlite'
    & python -B -c "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.executescript('CREATE TABLE item(id INTEGER PRIMARY KEY, label TEXT); CREATE VIEW names AS SELECT label FROM item;'); c.close()" $database
    if ($LASTEXITCODE) { throw 'Fixture unavailable' }
    Invoke-Control (Find-Control 'shell.toolbar.connect')
    $dialog = Find-Control 'dialogs.connection'
    $drivers = Find-Control 'connection.driver' $dialog
    $drivers.GetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern).Expand()
    (Find-Control 'driver.sqlserver' $drivers).GetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern).Select()
    $drivers.GetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern).Collapse()
    if ((Find-Control 'connection.odbc' $dialog).Current.Name -cne 'Microsoft ODBC Driver 18 for SQL Server') {
        throw 'Missing driver requirement'
    }
    $drivers.GetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern).Expand()
    (Find-Control 'driver.sqlite' $drivers).GetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern).Select()
    $drivers.GetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern).Collapse()
    $pathValue = (Find-Control 'connection.path' $dialog).GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern)
    Invoke-Control (Find-Control 'connection.test' $dialog)
    if (!(Find-Control 'connection.feedback' $dialog).Current.Name) { throw 'Missing validation' }
    $pathValue.SetValue($database)
    Invoke-Control (Find-Control 'connection.test' $dialog)
    $null = Find-Control 'connection.success' $dialog
    if ($pathValue.Current.Value -ne $database) { throw 'Selection changed' }
    Invoke-Control (Find-Control 'connection.cancel' $dialog)
}
# shell.menu, shell.density: changing an option must not discard the workspace.
function Set-DisplayOption($section, $value) {
    $case.step = "display $value"
    $case.expected = 'accessible command and live workspace'
    $menu = Find-Control 'shell.menu.view'
    $expand = [Windows.Automation.ExpandCollapsePattern]::Pattern
    $menu.GetCurrentPattern($expand).Expand()
    $sub = Find-Control "shell.menu.$section" $menu
    $sub.GetCurrentPattern($expand).Expand()
    $item = Find-Control "shell.$section.$value" $sub
    if (!$item.Current.Name) { throw 'Missing name' }
    if ($section -eq 'density' -and !$item.Current.IsEnabled) {
        $menu.GetCurrentPattern($expand).Collapse()
        Write-Output "BLOCKED density $value (work area)"
        return
    }
    $item.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
    Start-Sleep -Milliseconds 200
}
# shell.layout, shell.toolbar.layout: assert visible-panel semantics using TogglePattern.
function Test-Panels {
    $case.step = 'focus and restore'
    $case.expected = 'both sidebars hidden in focus, requested sidebar restored'
    $nav = Find-Control 'layout.navigation'
    $focus = Find-Control 'layout.focus'
    $info = Find-Control 'layout.inspector'
    foreach ($control in @($nav,$focus,$info)) {
        if (!$control.Current.Name) { throw 'Unnamed layout command' }
    }
    $pattern = [Windows.Automation.TogglePattern]::Pattern
    $toggle = $focus.GetCurrentPattern($pattern)
    $toggle.Toggle()
    $wait = [Diagnostics.Stopwatch]::StartNew()
    while ($toggle.Current.ToggleState -ne 'On' -and $wait.Elapsed.TotalSeconds -lt 3) {
        Start-Sleep -Milliseconds 50
    }
    if ($toggle.Current.ToggleState -ne 'On' -or $nav.GetCurrentPattern($pattern).Current.ToggleState -ne 'Off' -or
        $info.GetCurrentPattern($pattern).Current.ToggleState -ne 'Off') { throw 'Focus state' }
    $nav.GetCurrentPattern($pattern).Toggle()
    $wait.Restart()
    while ($toggle.Current.ToggleState -ne 'Off' -and $wait.Elapsed.TotalSeconds -lt 3) {
        Start-Sleep -Milliseconds 50
    }
    if ($toggle.Current.ToggleState -ne 'Off' -or $nav.GetCurrentPattern($pattern).Current.ToggleState -ne 'On') {
        throw 'Navigation request'
    }
}
try {
    if ($HeadlessConnection) {
        Test-HeadlessConnection
    } elseif ($IsolatedDesktop -and [Environment]::UserInteractive -and (Test-Path -LiteralPath $Exe -PathType Leaf) -and
        !(Get-Process -Name Sqarvo,sqarvo-backend -ErrorAction SilentlyContinue)) {
        Assert-UnusedProfile
        Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
        $case.outcome = 'FAIL'
        $case.step = 'start'
        $case.expected = 'Sqarvo window'
        $process = Start-Process -FilePath $Exe -WorkingDirectory $root -PassThru -ArgumentList @(
            '--theme=dark', '--lang=zh', '--qa-tier=compact')
        $window = Wait-MainWindow $process
        if ($Workspace) {
            Test-Panels
            $case.step = 'companion'
            if ($MissingService) {
                $case.expected = 'startup failure and retry available'
                $null = Find-Control 'shell.error.retry'
            } else {
                $case.expected = 'authenticated service ready'
                $null = Find-Control 'objects.page'
                if (!(Get-Process -Name sqarvo-backend -ErrorAction SilentlyContinue)) { throw 'No service' }
                $case.step = 'window state'
                $case.expected = 'native maximize and restore retain the same workspace'
                $state = $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern)
                foreach ($target in 'Maximized','Normal') {
                    $state.SetWindowVisualState([Windows.Automation.WindowVisualState]$target)
                    $limit = [Diagnostics.Stopwatch]::StartNew()
                    while ($state.Current.WindowVisualState -ne $target -and $limit.Elapsed.TotalSeconds -lt 5) {
                        Start-Sleep -Milliseconds 100
                    }
                    if ($state.Current.WindowVisualState -ne $target) { throw 'Window state' }
                    $null = Find-Control 'objects.page'
                }
                Set-DisplayOption 'language' 'en'
                if ((Find-Control 'layout.focus').Current.Name -cne 'Focus Mode') { throw 'English' }
                Set-DisplayOption 'theme' 'light'
                Set-DisplayOption 'theme' 'system'
                Set-DisplayOption 'theme' 'dark'
                Set-DisplayOption 'theme' 'light'
                Set-DisplayOption 'theme' 'dark'
                $null = Find-Control 'objects.page'
                Set-DisplayOption 'density' 'comfortable'
                Set-DisplayOption 'density' 'large'
                Set-DisplayOption 'density' 'compact'
                if ($Drafts) { Test-Drafts }
                if ($ServiceExit) { Test-ServiceExit }
                if ($Connection) { Test-ConnectionDialog }
                Set-DisplayOption 'language' 'zh'
                if ((Find-Control 'layout.focus').Current.Name -ne ([string][char]0x4E13 + [char]0x6CE8 + [char]0x6A21 + [char]0x5F0F)) { throw 'Chinese' }
                $null = Find-Control 'objects.page'
            }
        }
        $case.step = 'close'
        $case.expected = 'exit 0 without companion'
        $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).Close()
        if (!$process.WaitForExit(15000) -or $process.ExitCode -ne 0 -or
            (Get-Process -Name sqarvo-backend -ErrorAction SilentlyContinue)) { throw 'Exit failed' }
        $case.actual = $case.expected
        $case.outcome = 'PASS'
    }
} catch {
    $case.actual = "$($_.Exception.GetType().Name) at line $($_.InvocationInfo.ScriptLineNumber)"
    if ($_.Exception.Message -match '^(Focus state|Navigation request|Missing [a-z.]+|Unnamed layout command|English|Chinese|No service|Exit failed)$') {
        $case.actual += " $($_.Exception.Message)"
    }
}
finally {
    if ($process -and !$process.HasExited) { $process.Kill(); $null = $process.WaitForExit(5000) }
    $case.duration = $timer.Elapsed.TotalSeconds
    ConvertTo-Json -InputObject @($case) | Set-Content -Encoding UTF8 (Join-Path $root 'report.json')
}
"UI TEST: $($case.outcome)"
"Passed: $([int]($case.outcome -eq 'PASS'))"
"Failed: $([int]($case.outcome -eq 'FAIL'))"
"Skipped: $([int]($case.outcome -eq 'BLOCKED'))"
"Duration: $($case.duration)s"
if ($case.outcome -eq 'BLOCKED') { exit 3 }
if ($case.outcome -eq 'FAIL') {
    "Test: $($case.test) | Step: $($case.step) | Expected: $($case.expected) | Actual: $($case.actual) | Error: window lifecycle | Diagnostic: $root"
    exit 1
}
exit 0

using System.IO;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Data;
using Sqarvo.Core.Documents;
using Sqarvo.Core.Editor;
using Sqarvo.Desktop.Controls.Editor;

namespace Sqarvo.Desktop.Inspection;

/// <summary>Shared read-only surface. No reader, live selection or query commands.</summary>
internal sealed class DefinitionPane : DockPanel, IDisposable
{
    private const string EditorLabel = "inspector.synthesized_ddl_text";
    private readonly DefinitionSnapshot snapshot;
    private readonly SqlEditor editor;
    private readonly TextBlock status = new() { TextWrapping = TextWrapping.Wrap };
    private readonly Button copy;
    private readonly Button? enlarge;
    private readonly CancellationTokenSource lifetime = new();
    private readonly StackPanel pager = new() { Orientation = Orientation.Horizontal };
    private readonly TextBlock position = new() { VerticalAlignment = VerticalAlignment.Center };
    private readonly Button previous;
    private readonly Button next;
    private Range[]? segments;
    private int page;
    private bool disposed;
    internal bool Ready { get; private set; }

    internal DefinitionPane(DefinitionSnapshot snapshot, Action? open)
    {
        this.snapshot = snapshot;
        var tools = new DockPanel();
        AddTop(tools);
        if (open != null)
        {
            enlarge = Command("enlarge", "inspector.enlarge_ddl", "inspector.fullscreen", open);
            SetDock(enlarge, Dock.Right);
            tools.Children.Add(enlarge);
        }
        copy = Command("copy", "inspector.copy_ddl", "action.copy",
            () => CopyRaw(static text => Clipboard.SetText(text, TextDataFormat.UnicodeText)));
        SetDock(copy, Dock.Right);
        tools.Children.Add(copy);
        var title = new TextBlock { VerticalAlignment = VerticalAlignment.Center };
        title.SetResourceReference(TextBlock.TextProperty, "inspector.toggle_ddl");
        title.SetResourceReference(TextBlock.FontWeightProperty, "font_weight_title_weight");
        tools.Children.Add(title);

        if (!snapshot.Source.Exact)
        {
            var warning = new SourceWarning(snapshot) { TextWrapping = TextWrapping.Wrap };
            AutomationProperties.SetAutomationId(warning, "inspector.object.ddl.warning");
            warning.SetBinding(AutomationProperties.NameProperty, new Binding("Text") { Source = warning });
            warning.SetResourceReference(TextBlock.ForegroundProperty, "display.dirty");
            AddTop(warning);
            warning.SetResourceReference(SourceWarning.MessageProperty, "data_page.ddl_synth_warning");
        }
        AddTop(status);
        status.SetResourceReference(TextBlock.TextProperty, "data_page.ddl_loading_title");
        status.SetResourceReference(TextBlock.FontSizeProperty, "font_status");
        status.SetResourceReference(TextBlock.ForegroundProperty, "display.secondary");
        AutomationProperties.SetLiveSetting(status, AutomationLiveSetting.Polite);
        pager.Visibility = Visibility.Collapsed;
        AddTop(pager);
        previous = Command("previous", "data_page.pager_previous", "pager.previous", () => _ = LoadAsync(page - 1));
        next = Command("next", "data_page.pager_next", "pager.next", () => _ = LoadAsync(page + 1));
        pager.Children.Add(previous);
        pager.Children.Add(position);
        pager.Children.Add(next);

        editor = new(SqlEditorMode.ReadOnly, (string)FindResource(EditorLabel));
        editor.ClipboardFailed += _ => ClipboardError();
        editor.View.Visibility = Visibility.Hidden;
        Children.Add(editor.View);
        _ = LoadAsync(0);
    }

    // Re-evaluate named placeholders on a language change, using only the captured response.
    private sealed class SourceWarning(DefinitionSnapshot definition) : TextBlock
    {
        internal static readonly DependencyProperty MessageProperty = DependencyProperty.Register(
            "Message", typeof(string), typeof(SourceWarning),
            new PropertyMetadata(null, (sender, e) => ((SourceWarning)sender).Update(e.NewValue as string)));

        private void Update(string? template)
        {
            if (template == null) return;
            var source = definition.Source;
            string detail = string.IsNullOrWhiteSpace(source.SourceDetail)
                ? (string)FindResource("data_page.ddl_detail_no_synth_basis") : source.SourceDetail;
            if (source.GeneratorVersion.Length != 0)
                detail += ((string)FindResource("data_page.ddl_detail_generator"))
                    .Replace("{version}", source.GeneratorVersion);
            Text = template.Replace("{detail}", detail);
        }
    }

    private void AddTop(UIElement element)
    {
        SetDock(element, Dock.Top);
        Children.Add(element);
    }

    private static Button Command(string id, string label, string icon, Action action)
    {
        var button = new Button { IsEnabled = false, Padding = default };
        AutomationProperties.SetAutomationId(button, "inspector.object.ddl." + id);
        button.SetResourceReference(AutomationProperties.NameProperty, label);
        button.SetResourceReference(ToolTipProperty, label);
        button.SetResourceReference(WidthProperty, "icon_button_width");
        button.SetResourceReference(HeightProperty, "icon_button_height");
        button.SetResourceReference(ContentControl.ContentProperty, icon);
        button.Click += (_, _) => action();
        return button;
    }

    private async Task LoadAsync(int index)
    {
        if (disposed) return;
        var token = lifetime.Token;
        previous.IsEnabled = next.IsEnabled = false;
        try
        {
            string text = snapshot.Display;
            var result = await editor.LoadAsync(segments == null ? text : text[segments[index]], token: token);
            if (result == EditorResult.PreviewRequired)
            {
                // Keep only boundaries. The shared segmenter protects CRLF and surrogate pairs.
                segments = await Task.Run(() =>
                {
                    using var input = new StringReader(text);
                    int start = 0;
                    return SqlDocument.Segments(input, token).Select(chunk =>
                        new Range(start, start += chunk.Length)).ToArray();
                }, token);
                token.ThrowIfCancellationRequested();
                result = await editor.LoadAsync(text[segments[index]], token: token);
            }
            if (disposed) return;
            if (result != EditorResult.Applied) throw new InvalidDataException();
            if (!Ready) editor.ConfigureDefinition(EditorLabel, segments != null);
            page = index;
            status.Visibility = Visibility.Collapsed;
            editor.View.Visibility = Visibility.Visible;
            Ready = copy.IsEnabled = true;
            if (enlarge != null) enlarge.IsEnabled = true;
        }
        catch (OperationCanceledException) when (disposed) { }
        catch (Exception)
        {
            if (disposed) return;
            status.Visibility = Visibility.Visible;
            status.SetResourceReference(TextBlock.TextProperty, "inspector.ddl_unavailable");
        }
        if (!disposed && segments != null && Ready)
        {
            pager.Visibility = Visibility.Visible;
            position.Text = $"{page + 1} / {segments.Length}";
            previous.IsEnabled = page > 0;
            next.IsEnabled = page + 1 < segments.Length;
        }
    }

    private void CopyRaw(Action<string> write)
    {
        if (disposed || !Ready) return;
        if (snapshot.Source.Raw.Contains('\0')) { ClipboardError(); return; }
        try
        {
            write(snapshot.Source.Raw);
            status.Visibility = Visibility.Collapsed;
        }
        catch (Exception e) when (e is ExternalException or UnauthorizedAccessException or
            System.Security.SecurityException or InvalidOperationException) { ClipboardError(); }
    }

    private void ClipboardError()
    {
        status.SetResourceReference(TextBlock.TextProperty, "data_page.clipboard_write");
        status.Visibility = Visibility.Visible;
    }

    internal static void Open(Window owner, DefinitionSnapshot snapshot, string? connectionName = null)
    {
        var body = new DockPanel();
        body.SetResourceReference(MarginProperty, "gap_md_all");
        var header = InspectorView.ObjectHeader(snapshot.Source.Target, connectionName);
        SetDock(header, Dock.Top);
        body.Children.Add(header);
        var pane = new DefinitionPane(snapshot, null);
        body.Children.Add(pane);
        var window = new Window
        {
            Owner = owner, Content = body, WindowStartupLocation = WindowStartupLocation.CenterOwner,
            MaxWidth = SystemParameters.WorkArea.Width, MaxHeight = SystemParameters.WorkArea.Height
        };
        window.SetResourceReference(Window.TitleProperty, "inspector.ddl_snapshot");
        window.SetResourceReference(Window.BackgroundProperty, "display.background");
        window.SetResourceReference(Window.ForegroundProperty, "display.foreground");
        window.SetResourceReference(Control.FontSizeProperty, "font_ui");
        window.SetResourceReference(Control.FontWeightProperty, "font_weight_ui_weight");
        window.SetResourceReference(Control.FontFamilyProperty, "display.fontFamily");
        window.SetResourceReference(WidthProperty, "workspace_target_width");
        window.SetResourceReference(HeightProperty, "workspace_target_height");
        AutomationProperties.SetAutomationId(window, "inspector.object.ddl.snapshot");
        window.Closed += (_, _) => pane.Dispose();
        window.Show();
    }

    public void Dispose()
    {
        if (disposed) return;
        disposed = true;
        lifetime.Cancel();
        lifetime.Dispose();
        editor.Dispose();
    }
}

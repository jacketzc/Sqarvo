using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using Sqarvo.Infrastructure.Rpc;

namespace Sqarvo.Desktop.Views;

public partial class MainWindow
{
    private Task monitoring = Task.CompletedTask;
    private bool offline;
    private Button restart = null!;

    private async Task ObserveAsync(WorkspaceService owner)
    {
        try { await owner.WaitForExitAsync(Token); }
        catch (OperationCanceledException) when (closing) { return; }
        if (closing || service != owner) return;

        offline = true;
        CommandManager.InvalidateRequerySuggested();
        UpdateChoices();
        // An existing dialog may still be returning a receipt. Never replace its service underneath it.
        await pending;
        connections.IsEnabled = false;
        if (pages.Backend is { } instance) pages.Exited(instance);
        selected = null;
        pages.Navigation = pages.ObjectsScope = null;
        explorer.Content = null;
        objects.Content = LabelFor("shell.error_disconnected_title");
        Panes.Inspector.Content = LabelFor("objects_page.empty_title");
        foreach (var host in browsers.Values) host.Dispose();
        browsers.Clear();
        registrations.Clear();
        active.Clear();
        UpdateToolbar();
        profiles.Clear();
        nodes.Clear();
        connections.Items.Clear();
        await Task.WhenAll(drafts.Values.Select(d => d.Transition).Concat(retiring).ToArray());
        foreach (var draft in drafts.Values)
        {
            draft.Session = null;
            if (draft.Model.Target == null) continue;
            System.Windows.Automation.AutomationProperties.SetAutomationId(draft.Status, "query.disconnected");
            draft.Status.SetResourceReference(TextBlock.TextProperty, "shell.error_disconnected_title");
        }

        service = null;
        try { await owner.DisposeAsync(); }
        catch (InvalidOperationException)
        {
            // Stop reports an abnormal exit. The original handle already confirmed it.
            System.Diagnostics.Trace.TraceWarning("Owned companion exited unexpectedly.");
        }
        if (closing) return;
        connectionMessage.SetResourceReference(TextBlock.TextProperty, "shell.error_disconnected_title");
        restart.Visibility = Visibility.Visible;
    }

    private async Task RestartAsync()
    {
        restart.IsEnabled = false;
        connectionMessage.SetResourceReference(TextBlock.TextProperty, "startup.loading_title");
        try { service = await WorkspaceService.StartAsync(Token); }
        catch (OperationCanceledException) when (closing) { return; }
        catch (Exception)
        {
            connectionMessage.SetResourceReference(TextBlock.TextProperty, "shell.error_backend_title");
            restart.IsEnabled = true;
            return;
        }
        if (closing) return;
        restart.Visibility = Visibility.Collapsed;
        restart.IsEnabled = true;
        offline = false;
        // Rebuild the list only. No automatic profile binding, database access or SQL replay.
        pages.Online(Guid.NewGuid());
        objects.Content = LabelFor("shell.title_not_connected");
        RunConnectionAction(ReloadAsync);
        monitoring = ObserveAsync(service);
    }
}

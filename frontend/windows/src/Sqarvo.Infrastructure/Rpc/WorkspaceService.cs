namespace Sqarvo.Infrastructure.Rpc;

/// <summary>One authenticated service per window. No transport or token crosses this boundary.</summary>
public sealed partial class WorkspaceService : IAsyncDisposable
{
    private readonly Companion companion;

    private WorkspaceService(Companion companion) => this.companion = companion;

    /// <summary>Observes only the owned process handle. Cancel and drain before disposal.</summary>
    public async Task WaitForExitAsync(CancellationToken cancellationToken)
    {
        while (!companion.HasExited)
            await Task.Delay(TimeSpan.FromSeconds(1), cancellationToken).ConfigureAwait(false);
    }

    public static async Task<WorkspaceService> StartAsync(CancellationToken cancellationToken)
    {
        var owner = await Companion.StartAsync(cancellationToken).ConfigureAwait(false);
        return new(owner);
    }

    public ValueTask DisposeAsync() => companion.DisposeAsync();
}

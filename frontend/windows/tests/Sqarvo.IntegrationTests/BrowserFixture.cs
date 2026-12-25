using Grpc.Core;
using Sqarvo.Infrastructure.Metadata;
using Sqarvo.Infrastructure.Rpc;
using Sqarvo.Services.V1;

/// <summary>UI test assembly only. No profile or credential is loaded, created or edited.</summary>
public static class BrowserFixture
{
    public static async Task RunAsync(bool paging, Func<MetadataReader, Task> show, CancellationToken ct)
    {
        CompanionChecks.RequireUnusedProfile();
        string path = Path.Combine(Path.GetTempPath(), $"sqarvo-browser-{Guid.NewGuid():N}.sqlite");
        using (File.Open(path, FileMode.CreateNew, FileAccess.Write, FileShare.None)) { }
        try
        {
            await using var owner = await Companion.StartAsync(ct);
            var client = new ConnectionService.ConnectionServiceClient(owner.Calls);
            var connection = await client.ConnectAsync(new ConnectRequest
            {
                Params = new() { DriverId = "sqlite", Host = path }
            }, deadline: DateTime.UtcNow.AddSeconds(10), cancellationToken: ct);
            try
            {
                string[] statements = paging
                    ? Enumerable.Range(0, 101).Select(i => $"CREATE TABLE t{i:D3}(id INTEGER PRIMARY KEY)").ToArray()
                    : ["CREATE TABLE t_first(id INTEGER PRIMARY KEY, label TEXT)",
                       "CREATE VIEW v_first AS SELECT label FROM t_first"];
                foreach (var sql in statements)
                {
                    await using var query = new QueryRun(owner.Calls, connection.SessionId);
                    await query.ExecuteAsync(sql, 1, ct);
                }
                await show(new MetadataReader(owner.Calls, connection.SessionId));
            }
            finally
            {
                await client.DisconnectAsync(new DisconnectRequest { ConnectionId = connection.ConnectionId },
                    deadline: DateTime.UtcNow.AddSeconds(10));
            }
        }
        finally { File.Delete(path); }
    }
}

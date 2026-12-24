using Google.Protobuf;
using Sqarvo.Services.V1;

foreach (bool guarded in new[] { false, true })
{
    var nodes = new ListNodesRequest { RequireNoTransaction = guarded };
    var columns = new GetColumnsRequest { RequireNoTransaction = guarded };
    if (ListNodesRequest.RequireNoTransactionFieldNumber != 5 ||
        GetColumnsRequest.RequireNoTransactionFieldNumber != 2 ||
        ListNodesRequest.Parser.ParseFrom(nodes.ToByteArray()).RequireNoTransaction != guarded ||
        GetColumnsRequest.Parser.ParseFrom(columns.ToByteArray()).RequireNoTransaction != guarded ||
        (!guarded && (nodes.CalculateSize() != 0 || columns.CalculateSize() != 0)))
        throw new InvalidOperationException("Metadata guard wire compatibility");
}
Console.WriteLine("PASS metadata guards: field numbers, default omission and round trips");
if (args is ["--metadata"])
{
    MetadataChecks.Run();
    return;
}
CompanionChecks.CheckProfileGuard();
QueryChecks.CheckReceipts();
CellChecks.Run();
MetadataChecks.Run();
ConnectionChecks.Run();
if (args is not ["--child-owner"]) await PreferenceChecks.RunAsync();

if (args is ["--child-owner"] or ["--sqlite"] or ["--sqlite-scopes"])
    CompanionChecks.RequireUnusedProfile();

if (args is ["--child-owner"])
{
    using var limit = new CancellationTokenSource(TimeSpan.FromSeconds(45));
    await using var owner = await Sqarvo.Infrastructure.Rpc.Companion.StartAsync(limit.Token);
    Console.WriteLine($"READY {owner.ProcessId} {Path.GetFileName(owner.EndpointPath)} {owner.Address.Port}");
    await Task.Delay(Timeout.InfiniteTimeSpan, limit.Token);
}
else if (args is ["--sqlite"] or ["--sqlite-scopes"])
{
    using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(90));
    try
    {
        await CompanionChecks.RunAsync(timeout.Token, args[0] == "--sqlite-scopes");
        Console.WriteLine("PASS production SQLite RPC, active cancellation, recovery, concurrent instances and shutdown");
    }
    catch (Exception ex)
    {
        Console.Error.WriteLine($"FAIL {ex.GetType().Name} at {ex.TargetSite?.Name}");
        Environment.ExitCode = 1;
    }
}
else if (args is ["--abi"])
    AnalysisChecks.Run();
else if (args.Length != 0)
    throw new ArgumentException("Unknown test suite");

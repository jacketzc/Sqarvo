using Grpc.Core;
using Sqarvo.Infrastructure.Metadata;
using Sqarvo.Infrastructure.Rpc;

internal static class WorkspaceMetadataChecks
{
    internal static async Task RunAsync(CallInvoker calls, string sessionId, CancellationToken ct)
    {
        foreach (var sql in new[] {
            "CREATE TABLE sample_table(id INTEGER PRIMARY KEY, label TEXT)",
            "CREATE VIEW sample_view AS SELECT label FROM sample_table"
        })
        {
            await using var run = new QueryRun(calls, sessionId);
            await run.ExecuteAsync(sql, 1, ct);
        }
        var reader = new MetadataReader(calls, sessionId);
        var root = await reader.ListNodesAsync(new(RequireNoTransaction: true), ct);
        Console.WriteLine($"SQLite root kinds: {string.Join(',', root.Nodes.Select(n => n.Reference.Kind))}");
        var catalogs = await reader.ListNodesAsync(new(reader.CatalogRoot), ct);
        var parent = catalogs.Nodes.Single(n => n.Reference is { Kind: MetadataKind.Catalog, Name: "main" }).Reference;
        var views = await reader.ListNodesAsync(new(parent, Kinds: [MetadataKind.View],
            IncludeListMetadata: true), ct);
        if (!views.Nodes.Any(n => n.Reference.Name == "sample_view"))
            throw new InvalidOperationException("Unexpected view category");
        Console.WriteLine("PASS SQLite main catalog and categorized view metadata");
        var query = new NodeQuery(parent, PageSize: 1, Kinds: [MetadataKind.Table, MetadataKind.View],
            RequireNoTransaction: true);
        var objects = new List<MetadataObject>();
        for (int i = 0; i < 10; i++)
        {
            var page = await reader.ListNodesAsync(query, ct);
            objects.AddRange(page.Nodes.Select(n => n.Reference));
            if (page.NextPageToken == "") break;
            if (query.PageToken == page.NextPageToken) throw new InvalidOperationException("Repeated page");
            query = query with { PageToken = page.NextPageToken };
        }
        var table = objects.Single(o => o.Name == "sample_table" && o.Kind == MetadataKind.Table);
        var view = objects.Single(o => o.Name == "sample_view" && o.Kind == MetadataKind.View);
        var columns = await reader.GetColumnsAsync(table, ct, requireNoTransaction: true);
        var ddl = await reader.GetDdlAsync(view, ct);
        if (!columns.Columns.Select(c => c.Name).SequenceEqual(["id", "label"]) ||
            !ddl.Raw.Contains("sample_table", StringComparison.Ordinal))
            throw new InvalidOperationException("Unexpected metadata response");
        Console.WriteLine("PASS SQLite object paging, table columns and original view DDL");
    }
}

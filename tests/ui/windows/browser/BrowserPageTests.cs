// Non-UI checks for object_tree.tree and objects_page.table. No service or desktop.
using System;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using Sqarvo.Desktop.Browser;
using Sqarvo.Infrastructure.Metadata;

var schema = new MetadataObject("session", "Db", "", "Sales", MetadataKind.Schema);
var target = new MetadataObject("session", "Db", "Sales", " %_表 ", MetadataKind.Table);
var query = new NodeQuery(schema, Kinds: [MetadataKind.Table], IncludeListMetadata: true);
MetadataPage Reply(MetadataObject item, string next = "") =>
    new("session", schema, [new(item, "alias", false, "", null)], next, 0, false, null);
void Check(bool result, string name)
{
    if (!result) throw new InvalidDataException(name);
}

var delayed = new TaskCompletionSource<MetadataPage>();
var calls = 0;
using var page = new BrowserPage(query, (request, ct) =>
{
    if (request.PageToken != "")
        Check(request == (query with { PageToken = "opaque" }), "continuation changed scope");
    return ++calls switch
    {
        1 => delayed.Task,
        2 => Task.FromResult(Reply(target, "opaque")),
        3 => throw new InvalidDataException("private"),
        4 => Task.FromResult(Reply(target with { Name = "Beta" })),
        5 => Task.FromResult(Reply(target with { Schema = "sales" })),
        6 => Task.FromResult(Reply(target with { Catalog = "db" })),
        7 => Task.FromResult(Reply(target with { Kind = MetadataKind.View })),
        8 => Task.FromResult(Reply(target with { SessionId = "other" })),
        _ => Task.FromResult(Reply(target))
    };
});
var stale = page.RefreshAsync();
await page.RefreshAsync();
delayed.SetResult(Reply(target with { Name = "old" }));
await stale;
Check(page.Nodes.Single().Reference == target && page.HasMore, "late response");
await page.ContinueAsync();
Check(page.Error == "metadata.page" && page.Nodes.Count == 1, "keep data on page error");
await page.ContinueAsync();
Check(page.Error == null && !page.HasMore && page.Nodes.Count == 2, "retry continuation");
Check(page.Match("bET").Single().Reference.Name == "Beta" &&
    page.Match(" %_").Single().Reference == target && calls == 4, "local literal filter");
for (int i = 0; i < 4; i++)
{
    await page.RefreshAsync();
    Check(page.Error == "metadata.page" && page.Nodes.Count == 2, "wrong namespace, kind or session");
}
await page.ContinueAsync();
Check(page.Error == null && page.Nodes.Single().Reference == target, "retry refresh");
await page.RefreshAsync(new CancellationToken(true));
Check(page.Error == "cancelled" && page.Nodes.Count == 1, "cancellation");
var pending = new TaskCompletionSource<MetadataPage>();
var retired = new BrowserPage(query, (_, _) => pending.Task);
var task = retired.RefreshAsync();
retired.Dispose();
pending.SetResult(Reply(target));
await task;
Check(retired.Nodes.Count == 0, "disposed completion");

var catalogRoot = new MetadataObject("sqlite-session", "", "", "", MetadataKind.Catalog);
var catalog = catalogRoot with { Catalog = "main", Name = "main" };
var view = catalog with { Kind = MetadataKind.View, Name = "v_first" };
using var catalogs = new BrowserPage(new(catalogRoot), (request, _) =>
    Task.FromResult(new MetadataPage("sqlite-session", request.Parent,
        [new(catalog, "main", true, "", null)], "", 1, false, null)));
await catalogs.RefreshAsync();
Check(catalogs.Nodes.Single().Reference == catalog, "catalog identity");
var second = new TaskCompletionSource<MetadataPage>();
var reads = 0;
using var views = new BrowserPage(new(catalog, Kinds: [MetadataKind.View, MetadataKind.MaterializedView]),
    (request, _) => ++reads == 1
        ? Task.FromResult(new MetadataPage("sqlite-session", catalog, [new(view, "", false, "", null)],
            "next", null, false, null))
        : second.Task);
await views.RefreshAsync();
var continuation = views.ContinueAsync();
Check(!await views.ContinueAsync() && reads == 2, "duplicate page");
second.SetResult(new("sqlite-session", catalog, [new(view with { Name = "v_second" }, "", false, "", null)],
    "", 2, false, null));
Check(await continuation && views.Appended && views.Nodes.Count == 2, "SQLite views append");
Console.WriteLine("PASS browser page: identity, paging, filtering, retry, cancellation, stale, disposal");

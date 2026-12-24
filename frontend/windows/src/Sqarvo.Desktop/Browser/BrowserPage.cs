using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using Sqarvo.Infrastructure.Metadata;

namespace Sqarvo.Desktop.Browser;

/// <summary>One immutable request scope. Only the most recent read can commit rows or retry state.</summary>
internal sealed class BrowserPage(NodeQuery query, Func<NodeQuery, CancellationToken, Task<MetadataPage>> read,
    Func<int>? remaining = null, Action? sessionLost = null)
    : IDisposable
{
    private readonly List<MetadataNode> nodes = [];
    private CancellationTokenSource? pending;
    private string next = "";
    private string? failedToken;
    private bool disposed;

    public IReadOnlyList<MetadataNode> Nodes => nodes;
    public bool Loading => pending != null;
    public bool Loaded { get; private set; }
    public long Revision { get; private set; }
    public bool Appended { get; private set; }
    public bool HasMore => next.Length != 0 && !Limited;
    public bool Limited { get; private set; }
    public string? Error { get; private set; }

    public IEnumerable<MetadataNode> Match(string text) =>
        nodes.Where(n => n.Reference.Name.Contains(text, StringComparison.OrdinalIgnoreCase));

    public Task<bool> RefreshAsync(CancellationToken ct = default) => FetchAsync("", ct);

    public Task<bool> ContinueAsync() =>
        Loading || (failedToken == null && !HasMore)
            ? Task.FromResult(false)
            : FetchAsync(failedToken ?? next, default);

    private async Task<bool> FetchAsync(string token, CancellationToken ct)
    {
        if (disposed) return false;
        Revision++;
        using var request = CancellationTokenSource.CreateLinkedTokenSource(ct);
        var previous = pending;
        pending = request;
        previous?.Cancel();
        Error = null;
        failedToken = null;
        try
        {
            request.Token.ThrowIfCancellationRequested();
            var page = await read(query with { PageToken = token }, request.Token);
            request.Token.ThrowIfCancellationRequested();
            if (page.Parent != query.Parent || (query.Parent != null && page.SessionId != query.Parent.SessionId) ||
                page.Nodes.Length > query.PageSize ||
                (token.Length != 0 && page.NextPageToken == token) ||
                page.Nodes.Any(n => !InScope(n.Reference, page.SessionId)))
                throw new InvalidDataException();

            Appended = token.Length != 0;
            var available = remaining?.Invoke() ?? 10_000 - nodes.Count;
            if (!Appended)
            {
                available += nodes.Count;
                nodes.Clear();
            }
            nodes.AddRange(page.Nodes.Take(available));
            next = page.NextPageToken;
            Limited = page.Nodes.Length > available ||
                (next.Length == 0 ? page.Truncated : page.Nodes.Length == available);
            Loaded = true;
        }
        catch (Exception error)
        {
            // The UI can replace this page between RPC completion and this continuation.
            // Session identity belongs to the browser, independent of the current page revision.
            if (error is MetadataException { Code: "session.not_found" }) sessionLost?.Invoke();
            if (pending != request) return false;
            Error = error switch
            {
                OperationCanceledException => "cancelled",
                // Only an explicit session.not_found is terminal. Transport failures can be retried.
                MetadataException rpc => rpc.Code,
                _ => "metadata.page"
            };
            failedToken = token;
        }
        finally
        {
            if (pending == request) pending = null;
        }
        return true;
    }

    private bool InScope(MetadataObject item, string session)
    {
        if (item.SessionId != session || (!query.Kinds.IsDefaultOrEmpty && !query.Kinds.Contains(item.Kind)))
            return false;
        var parent = query.Parent;
        if (parent == null) return item.Kind == MetadataKind.Catalog;
        if (parent.SessionId != session) return false;
        if (parent.Name.Length == 0) return item.Kind == MetadataKind.Catalog;
        if (parent.Kind == MetadataKind.Schema)
            return item.Catalog == parent.Catalog && item.Schema == parent.Name;
        return item.Catalog == parent.Name && (item.Kind == MetadataKind.Schema || item.Schema.Length == 0);
    }

    public void Dispose()
    {
        disposed = true;
        var request = pending;
        pending = null;
        request?.Cancel();
    }
}

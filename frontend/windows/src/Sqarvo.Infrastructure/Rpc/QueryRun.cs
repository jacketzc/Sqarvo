using System;
using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;
using Grpc.Core;
using Sqarvo.Services.V1;

namespace Sqarvo.Infrastructure.Rpc;

/// <summary>The RPC ended before a receipt. Retire this session and never replay the SQL.</summary>
internal sealed class ExecutionUnknownException() : Exception("query.outcome_unknown");

/// <summary>
/// One execution on a borrowed session. The owner must drain this run before
/// releasing the session, and retire it on an unknown Execute or failed Close.
/// </summary>
internal sealed class QueryRun : IAsyncDisposable
{
    private const int ExecuteSeconds = 30;
    private const int ControlSeconds = 5;
    private readonly QueryService.QueryServiceClient client;
    private readonly string sessionId;
    private readonly object gate = new();
    private readonly Queue<uint> results = new();
    private readonly CancellationTokenSource executing = new();
    private string? queryId;
    private string token = "";
    private bool started;
    private TaskCompletionSource? active;
    private Task? cancellation;
    private Task? disposal;

    internal QueryRun(CallInvoker calls, string sessionId)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(sessionId);
        client = new QueryService.QueryServiceClient(calls);
        this.sessionId = sessionId;
    }

    internal uint NextStatement { get { lock (gate) return results.Peek(); } }

    internal bool HasMore
    {
        get
        {
            lock (gate) return results.Count != 0 && cancellation == null && disposal == null;
        }
    }

    internal Task<ExecuteQueryResponse> ExecuteAsync(string sql, int batch, CancellationToken ct)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(sql);
        return RequestAsync(true, batch, ct, () => client.ExecuteAsync(new ExecuteQueryRequest
        {
            SessionId = sessionId,
            Sql = sql,
            MaxRowsPerBatch = (uint)batch,
            TimeoutMillis = ExecuteSeconds * 1000
        }, deadline: DateTime.UtcNow.AddSeconds(ExecuteSeconds + ControlSeconds),
            cancellationToken: executing.Token), AcceptFirst);
    }

    internal Task<FetchBatchResponse> NextAsync(int batch, CancellationToken ct) =>
        RequestAsync(false, batch, ct, () => client.FetchBatchAsync(new FetchBatchRequest
        {
            QueryId = queryId!,
            StatementIndex = results.Peek(),
            PageToken = token,
            MaxRows = (uint)batch
        }, deadline: DateTime.UtcNow.AddSeconds(ExecuteSeconds)), AcceptNext);

    private async Task<T> RequestAsync<T>(bool execute, int batch, CancellationToken ct,
        Func<AsyncUnaryCall<T>> send, Action<T> accept)
    {
        AsyncUnaryCall<T> call;
        lock (gate)
        {
            ObjectDisposedException.ThrowIf(disposal != null, this);
            if (active != null || cancellation != null || (execute ? started : results.Count == 0))
                throw new InvalidOperationException("query_not_ready");
            ArgumentOutOfRangeException.ThrowIfNegative(batch);
            ct.ThrowIfCancellationRequested();
            started = true;
            // Admit and dispatch together so a concurrent Cancel cannot overtake Fetch.
            try
            {
                call = send();
            }
            catch
            {
                results.Clear();
                throw;
            }
            active = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        }

        try
        {
            // Prefer a received response, including a write acknowledgement racing a stop.
            T reply;
            using (call)
            using (ct.Register(() => _ = CancelAsync()))
                reply = await call.ResponseAsync.ConfigureAwait(false);
            lock (gate)
            {
                // Always capture a late ID so Cancel and Close can target it.
                accept(reply);
                if (ct.IsCancellationRequested) _ = CancelAsync();
                // An idempotent Cancel cannot undo an acknowledged write. Settle on the
                // RPC receipt and let the owner discard any remaining cursor pages.
                FinishRequest();
                return reply;
            }
        }
        catch (Exception error)
        {
            // A failed Fetch may already have advanced the server cursor.
            lock (gate)
            {
                results.Clear();
                FinishRequest();
            }
            if (execute && !HasFailureReceipt(error))
                throw new ExecutionUnknownException();
            throw;
        }
    }

    // A status alone cannot distinguish a failed transport or response mapping
    // from a driver error. Preserve the original trailers for partial scripts.
    internal static bool HasFailureReceipt(Exception error) =>
        error is RpcException rpc && !string.IsNullOrWhiteSpace(rpc.Trailers.GetValue("sqarvo-error-code"));

    private void FinishRequest()
    {
        active!.SetResult();
        active = null;
    }

    // Snapshot only the cursor, never retain caller-owned mutable protobufs.
    // Execute has already delivered the first result's initial page. Remaining
    // result sets each start with an empty token, even when they contain no rows.
    private void AcceptFirst(ExecuteQueryResponse first)
    {
        if (string.IsNullOrWhiteSpace(first.QueryId))
            throw new InvalidOperationException("query_missing_id");
        queryId = first.QueryId;
        foreach (var statement in first.Statements)
            if (statement.HasResultSet) results.Enqueue(statement.StatementIndex);

        if (first.HasMore)
        {
            if (results.Count == 0 || first.PageToken.Length == 0)
                throw new InvalidOperationException("query_missing_cursor");
            token = first.PageToken;
        }
        else
        {
            results.TryDequeue(out _);
        }
    }

    private void AcceptNext(FetchBatchResponse next)
    {
        if (!next.HasMore) results.Dequeue();
        if (next.Complete != (results.Count == 0) || (next.HasMore && next.PageToken.Length == 0))
            throw new InvalidOperationException("query_inconsistent_cursor");
        token = next.HasMore ? next.PageToken : "";
    }

    internal Task CancelAsync()
    {
        lock (gate)
        {
            if (disposal != null) return cancellation ?? Task.CompletedTask;
            return cancellation ??= CancelCoreAsync();
        }
    }

    private async Task CancelCoreAsync()
    {
        // Only Execute must settle first. Fetch must remain in flight while
        // Cancel is sent out of band, without holding the session execution lock.
        if (queryId == null && active != null)
        {
            // No ID yet. Closing Execute signals the server's wait_for_stop path.
            // Await settlement as a normal response can still supply an ID.
            Task settled = active.Task;
            await executing.CancelAsync().ConfigureAwait(false);
            await settled.ConfigureAwait(false);
        }
        if (queryId == null) return;
        using var cancel = client.CancelAsync(new CancelQueryRequest { QueryId = queryId },
            deadline: DateTime.UtcNow.AddSeconds(ControlSeconds));
        await cancel.ResponseAsync.ConfigureAwait(false);
    }

    public ValueTask DisposeAsync()
    {
        lock (gate)
        {
            if (active != null) cancellation ??= CancelCoreAsync();
            return new ValueTask(disposal ??= DrainAsync());
        }
    }

    private async Task DrainAsync()
    {
        if (active != null) await active.Task.ConfigureAwait(false);
        try
        {
            if (cancellation != null) await cancellation.ConfigureAwait(false);
        }
        finally
        {
            executing.Dispose();
            // Even a missing Cancel acknowledgement must not prevent Close.
            if (queryId != null)
            {
                using var close = client.CloseAsync(new CloseQueryRequest { QueryId = queryId },
                    deadline: DateTime.UtcNow.AddSeconds(ControlSeconds));
                await close.ResponseAsync.ConfigureAwait(false);
            }
        }
    }
}

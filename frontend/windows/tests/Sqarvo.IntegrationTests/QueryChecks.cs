using System;
using System.Diagnostics;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using Grpc.Core;
using Grpc.Core.Interceptors;
using Sqarvo.Common.V1;
using Sqarvo.Services.V1;

using Sqarvo.Infrastructure.Rpc;

internal static class QueryChecks
{
    // Inject a terminal status at the client call boundary. Do not send or retry a statement.
    private sealed class FailedExecute(RpcException failure) : Interceptor
    {
        internal int Attempts { get; private set; }

        public override AsyncUnaryCall<TResponse> AsyncUnaryCall<TRequest, TResponse>(TRequest request,
            ClientInterceptorContext<TRequest, TResponse> context,
            AsyncUnaryCallContinuation<TRequest, TResponse> continuation)
        {
            Require(request is ExecuteQueryRequest && ++Attempts == 1, "unexpected_dispatch");
            return new(Task.FromException<TResponse>(failure), Task.FromResult(new Metadata()),
                () => failure.Status, () => failure.Trailers, () => { });
        }
    }

    private static async Task CheckFailurePathsAsync(CallInvoker calls, string sessionId)
    {
        var confirmed = new RpcException(new Status(StatusCode.Unavailable, ""), new Metadata
        {
            { "sqarvo-error-code", "connection.busy" },
            { "sqarvo-completed-statements", "1" },
            { "sqarvo-failed-statement", "1" }
        });
        foreach (var failure in new[] { confirmed, new RpcException(new Status(StatusCode.Internal, "")) })
        {
            var interceptor = new FailedExecute(failure);
            await using var run = new QueryRun(calls.Intercept(interceptor), sessionId);
            try
            {
                await run.ExecuteAsync("SELECT 1", 1, default);
                throw new InvalidOperationException("missing_failure");
            }
            catch (RpcException error) when (ReferenceEquals(error, confirmed)) { }
            catch (ExecutionUnknownException) when (!ReferenceEquals(failure, confirmed)) { }
            Require(interceptor.Attempts == 1 && !run.HasMore, "terminal_failure");
        }
        Console.WriteLine("PASS ExecuteAsync preserves receipts, classifies missing receipts and never retries");
    }

    internal static void CheckReceipts()
    {
        var busy = new RpcException(new Status(StatusCode.Unavailable, ""), new Metadata
        {
            { "sqarvo-error-code", "connection.busy" },
            { "sqarvo-failed-statement", "2" },
            { "sqarvo-completed-statements", "2" }
        });
        Require(QueryRun.HasFailureReceipt(busy), "partial_script");
        Require(!QueryRun.HasFailureReceipt(new RpcException(new Status(StatusCode.Internal, ""))),
            "internal_without_receipt");
        Require(QueryRun.HasFailureReceipt(new RpcException(new Status(StatusCode.Internal, ""),
            new Metadata { { "sqarvo-error-code", "io.error" } })), "driver_failure");
        Require(!QueryRun.HasFailureReceipt(new OperationCanceledException()), "unconfirmed_stop");
    }

    internal static async Task StopExecuteAsync(CallInvoker calls, string sessionId, CancellationToken ct)
    {
        const string sql = "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<100000000) SELECT sum(x) FROM n";
        await using var run = new QueryRun(calls, sessionId);
        var execution = run.ExecuteAsync(sql, 1, ct);
        var sessions = new ConnectionService.ConnectionServiceClient(calls);
        await Task.Delay(100, ct);
        using var context = sessions.GetSessionContextAsync(new GetSessionContextRequest { SessionId = sessionId },
            deadline: DateTime.UtcNow.AddSeconds(8), cancellationToken: ct);
        await Task.Delay(100, ct);
        var live = await sessions.ListSessionsAsync(new Empty(), deadline: DateTime.UtcNow.AddSeconds(2), cancellationToken: ct);
        Require(live.Sessions.Any(s => s.SessionId == sessionId) && !context.ResponseAsync.IsCompleted &&
            !execution.IsCompleted, "execute_not_in_flight");
        await run.CancelAsync().WaitAsync(TimeSpan.FromSeconds(3), ct);
        try
        {
            await execution;
            throw new InvalidOperationException("expected_unknown_receipt");
        }
        catch (ExecutionUnknownException) { }
        // Verify the service execution lock was released. The caller retires the session.
        Require((await context.ResponseAsync).SessionId == sessionId, "execute_lock_release");
        Console.WriteLine("PASS first-batch cancellation, unknown receipt and execution lock release");
    }

    // Same correlated workload as grpc_sqlite_e2e::cancel_interrupts_running_fetch_within_deadline.
    internal const string SlowSql = """
        SELECT i, (SELECT sum(x) FROM (WITH RECURSIVE c(x) AS
          (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 2000 + i) SELECT x FROM c)) AS total
        FROM (WITH RECURSIVE r(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM r WHERE i < 5000)
          SELECT i FROM r)
        """;

    // Only for a dedicated, isolated SQLite session supplied by the test host.
    internal static async Task ProbeAsync(CallInvoker calls, string sessionId, CancellationToken ct)
    {
        await CheckFailurePathsAsync(calls, sessionId);
        await using (var partial = new QueryRun(calls, sessionId))
        {
            try
            {
                await partial.ExecuteAsync("CREATE TEMP TABLE receipt(n); INSERT INTO receipt VALUES (7); SELECT * FROM missing_receipt", 1, ct);
                throw new InvalidOperationException("expected_partial_script");
            }
            catch (RpcException error) when (QueryRun.HasFailureReceipt(error))
            {
                Require(error.Trailers.GetValue("sqarvo-failed-statement") == "2" &&
                    error.Trailers.GetValue("sqarvo-completed-statements") == "2", "partial_receipt");
            }
        }
        await using (var verify = new QueryRun(calls, sessionId))
        {
            var receipt = await verify.ExecuteAsync("SELECT n FROM receipt", 1, ct);
            Require(SingleValue(receipt.Rows, 7) &&
                CellReader.Read(receipt.Rows[0].Values[0]).Data is Sqarvo.Core.Data.CellData.Signed(7),
                "confirmed_write");
        }
        Console.WriteLine("PASS partial statement receipts and confirmed write");
        await InterruptAsync(closing: false).ConfigureAwait(false);
        await RecoverAsync().ConfigureAwait(false);

        await using (var broken = new QueryRun(calls, sessionId))
        {
            try
            {
                await broken.ExecuteAsync("SELECT FROM", 1, ct).ConfigureAwait(false);
                throw new InvalidOperationException("query_expected_sql_error");
            }
            catch (RpcException e) when (e.StatusCode == StatusCode.Internal &&
                e.Trailers.GetValue("sqarvo-error-code") == "io.error")
            {
                Require(!broken.HasMore, "query_error_cursor");
            }
        }
        await RecoverAsync().ConfigureAwait(false);
        await InterruptAsync(closing: true).ConfigureAwait(false);
        await RecoverAsync().ConfigureAwait(false);

        async Task RecoverAsync()
        {
            await using var run = new QueryRun(calls, sessionId);
            var start = await run.ExecuteAsync("SELECT 41 UNION ALL SELECT 42", 1, ct).ConfigureAwait(false);
            Require(run.HasMore && SingleValue(start.Rows, 41), "query_recovery_first");
            var last = await run.NextAsync(1, ct).ConfigureAwait(false);
            Require(!run.HasMore && last.Complete && SingleValue(last.Rows, 42), "query_recovery_last");
        }

        async Task InterruptAsync(bool closing)
        {
            await using var run = new QueryRun(calls, sessionId);
            var first = await run.ExecuteAsync(SlowSql, 1, ct).ConfigureAwait(false);
            Require(run.HasMore && first.Rows.Count == 1 && first.Rows[0].Values.Count == 2 &&
                first.Rows[0].Values[0].Int64Value == 1, "query_slow_first");
            var delivered = first.Clone();
            Task fetch = run.NextAsync(5000, ct);
            try
            {
                await CheckInterruptAsync(run, fetch, closing).ConfigureAwait(false);
                Require(!run.HasMore && first.Equals(delivered), "query_cancel_settlement");
            }
            catch
            {
                // A failed precondition can leave Fetch pending. Drain it and
                // observe its terminal status without masking the failed check.
                try { await run.DisposeAsync().ConfigureAwait(false); }
                finally { await fetch.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing); }
                throw;
            }
        }

        async Task CheckInterruptAsync(QueryRun run, Task fetch, bool closing)
        {
            // GetSessionContext shares Fetch's execution lock. ListSessions bypasses it.
            // Check that the same backend is responsive while the context read queues.
            var sessions = new ConnectionService.ConnectionServiceClient(calls);
            await Task.Delay(50, ct).ConfigureAwait(false);
            using var context = sessions.GetSessionContextAsync(new GetSessionContextRequest
            {
                SessionId = sessionId
            }, deadline: DateTime.UtcNow.AddSeconds(5), cancellationToken: ct);
            await Task.Delay(50, ct).ConfigureAwait(false);
            using var list = sessions.ListSessionsAsync(new Empty(),
                deadline: DateTime.UtcNow.AddSeconds(2), cancellationToken: ct);
            var live = await list.ResponseAsync.ConfigureAwait(false);
            Require(live.Sessions.Any(s => s.SessionId == sessionId) &&
                !context.ResponseAsync.IsCompleted && !fetch.IsCompleted, "query_fetch_not_in_flight");

            var timer = Stopwatch.StartNew();
            if (closing)
            {
                var drain = run.DisposeAsync();
                try
                {
                    await run.NextAsync(1, ct).ConfigureAwait(false);
                    throw new InvalidOperationException("query_admitted_after_close");
                }
                catch (ObjectDisposedException) { }
                await drain.ConfigureAwait(false);
            }
            else
            {
                await run.CancelAsync().ConfigureAwait(false);
                await run.CancelAsync().ConfigureAwait(false);
            }

            try
            {
                await fetch.ConfigureAwait(false);
                throw new InvalidOperationException("query_expected_interrupt");
            }
            catch (RpcException e) when (e.StatusCode == StatusCode.Cancelled &&
                e.Trailers.GetValue("sqarvo-error-code") == "query.cancelled")
            {
                Require(timer.Elapsed < TimeSpan.FromSeconds(2), "query_cancel_deadline");
            }
            var released = await context.ResponseAsync.ConfigureAwait(false);
            Require(released.SessionId == sessionId, "query_context_release");
        }
    }

    private static bool SingleValue(Google.Protobuf.Collections.RepeatedField<Row> rows, long value) =>
        rows.Count == 1 && rows[0].Values.Count == 1 && rows[0].Values[0].Kind == ValueKind.Int64 &&
        rows[0].Values[0].Int64Value == value;

    private static void Require(bool condition, string code)
    {
        if (!condition) throw new InvalidOperationException(code);
    }
}

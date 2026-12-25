using Grpc.Core;
using Sqarvo.Core.Editor;
using Sqarvo.Core.Workspace;
using Sqarvo.Infrastructure.Rpc;
using Sqarvo.Infrastructure.Sql;

internal static class QueryScopeChecks
{
    public static async Task RunAsync(CallInvoker calls, string connectionId, string sessionId, CancellationToken token)
    {
        var workspace = new TabWorkspace();
        workspace.Online(Guid.NewGuid());
        var target = new ConnectionTarget("synthetic", 1, "sqlite");
        Require(workspace.NewQuery(workspace.CaptureTarget()) == CommandStatus.Allowed);
        var page = workspace.Active;
        Require(workspace.Bind(page, target) == CommandStatus.Allowed);
        Require(workspace.Connected(page.Lease!, new(connectionId, sessionId), target));
        var lease = page.Lease!;

        const string script = "SELECT 11 /* 春😀; */;\r\n SELECT 22 ;\nSELECT 33";
        const string middle = " SELECT 22 ";
        int offset = script.IndexOf(middle, StringComparison.Ordinal);
        var position = new EditorPosition(Guid.NewGuid(), 1, offset, middle.Length, offset + 5);
        var snapshot = new EditorSnapshot(position, script);
        var selection = QueryPreparation.Prepare(lease, snapshot, ExecutionScope.Selection, null, token);
        Require(selection.Begin(workspace, position with { Version = 2 }) == null);
        Require(selection.Begin(workspace, position) == null);
        Require(page.Execution == null);
        using var cancel = CancellationTokenSource.CreateLinkedTokenSource(token);
        var cancelled = QueryPreparation.Prepare(lease, snapshot, ExecutionScope.Document, null, cancel.Token);
        cancel.Cancel();
        Require(cancelled.Begin(workspace, position) == null);
        var switched = QueryPreparation.Prepare(lease, snapshot, ExecutionScope.Document, null, token);
        Require(workspace.Activate(workspace.Objects));
        Require(switched.Begin(workspace, position) == null);
        Require(workspace.Activate(page));
        var none = snapshot with { Position = position with { Start = position.Caret, Length = 0 } };
        Refuse(none, ExecutionScope.Selection);
        Refuse(snapshot with { Position = position with { Length = int.MaxValue } }, ExecutionScope.Selection);
        Refuse(snapshot with { Position = position with { Length = 1 } }, ExecutionScope.Smart);
        Refuse(snapshot with { Position = position with { Start = script.IndexOf("😀", StringComparison.Ordinal), Length = 1 } }, ExecutionScope.Selection);
        Refuse(none with { Raw = new string('x', 65537) }, ExecutionScope.Current);
        Refuse(none with { Position = none.Position with { Caret = script.IndexOf("😀", StringComparison.Ordinal) + 1 } }, ExecutionScope.Current);
        Require(page.Execution == null);
        await Check(snapshot, ExecutionScope.Selection, middle, 22);
        await Check(snapshot, ExecutionScope.Smart, middle, 22);
        await Check(none, ExecutionScope.Current, null, 22);
        await Check(snapshot, ExecutionScope.Document, script, 11, 22, 33);
        await Check(none, ExecutionScope.Smart, script, 11, 22, 33);
        var pending = QueryPreparation.Prepare(lease, snapshot, ExecutionScope.Selection, null, token);
        Require(workspace.Disconnect(lease));
        Require(pending.Begin(workspace, position) == null);
        Console.WriteLine("PASS SQLite frozen selection, smart, current, whole document, ordered results, refusals, cancellation and stale guards");

        void Refuse(EditorSnapshot document, ExecutionScope scope)
        {
            try { QueryPreparation.Prepare(lease, document, scope, null, token); }
            catch (Analysis.Refusal) { return; }
            catch (ArgumentException) { return; }
            throw new InvalidOperationException("Expected scope refusal");
        }

        async Task Check(EditorSnapshot document, ExecutionScope scope, string? original, params long[] expected)
        {
            var plan = QueryPreparation.Prepare(lease, document, scope, null, token);
            var execution = plan.Begin(workspace, document.Position) ?? throw new InvalidOperationException("No execution");
            Require(original == null || execution.Sql == original);
            Require(workspace.Dispatch(execution));
            await using (var run = new QueryRun(calls, execution.Lease.Identity!.SessionId))
            {
                var response = await run.ExecuteAsync(execution.Sql, 1, token);
                Require(response.Statements.Count == expected.Length && response.Rows.Count == 1 &&
                    response.Rows[0].Values.Single().Int64Value == expected[0]);
                for (int index = 1; index < expected.Length; index++)
                {
                    Require(run.HasMore && run.NextStatement == response.Statements[index].StatementIndex);
                    var batch = await run.NextAsync(1, token);
                    Require(batch.Rows.Count == 1 && batch.Rows[0].Values.Single().Int64Value == expected[index]);
                }
                Require(!run.HasMore);
            }
            Require(workspace.Settle(execution, QueryOutcome.Success));
        }
    }

    private static void Require(bool valid, [System.Runtime.CompilerServices.CallerLineNumber] int line = 0)
    {
        if (!valid) throw new InvalidOperationException($"Scope check failed at {line}");
    }
}

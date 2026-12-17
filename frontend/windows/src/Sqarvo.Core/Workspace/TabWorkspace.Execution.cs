namespace Sqarvo.Core.Workspace;

using static CommandStatus;

public sealed partial class TabWorkspace
{
    public CommandStatus CanExecute(WorkspaceTab tab, string sql)
    {
        if (!pages.Contains(tab)) return Stale;
        if (tab.Kind != TabKind.Query) return Unavailable;
        if (Backend == null) return Offline;
        if (tab.Prompt != null || tab.Execution != null ||
            tab.Lease is { Phase: not LeasePhase.Connected }) return Busy;
        if (tab.Session == null) return tab.Target == null ? SelectConnection : Disconnected;
        if (tab.Lease?.Backend != Backend) return Disconnected;
        return string.IsNullOrWhiteSpace(sql) ? EmptySql : CheckGuards(tab);
    }

    private static CommandStatus CheckGuards(WorkspaceTab tab)
    {
        if (tab.Guards.HasFlag(TabGuard.TransactionUnknown)) return TransactionUnknown;
        return (tab.Guards & ~(TabGuard.Sql | TabGuard.Transaction)) != 0 ? Protected : Allowed;
    }

    /// <summary>Capture input and own this session while preparing, including closing an old cursor.</summary>
    public QueryExecution? BeginExecution(WorkspaceTab tab, string sql)
    {
        if (CanExecute(tab, sql) != Allowed) return null;
        return tab.Execution = new(tab.Lease!, sql);
    }

    private bool Current(QueryExecution request) =>
        Backend == request.Lease.Backend &&
        request.Lease.Tab.Execution == request && request.Lease.Tab.Lease == request.Lease &&
        request.Lease.Phase == LeasePhase.Connected && leases.Contains(request.Lease);

    /// <summary>Check once immediately before sending. A stop during preparation prevents dispatch.</summary>
    public bool Dispatch(QueryExecution request)
    {
        var tab = request.Lease.Tab;
        if (!Current(request) || request.Dispatched || request.Cancellation.IsCancellationRequested ||
            tab.Prompt != null || CheckGuards(tab) != Allowed) return false;
        request.Dispatched = true;
        return true;
    }

    public bool CanStop(QueryExecution request) => Current(request) && !request.Cancellation.IsCancellationRequested;

    public bool Stop(QueryExecution request)
    {
        if (!CanStop(request)) return false;
        request.Stop();
        return true;
    }

    /// <summary>
    /// Call after cancellation has drained. A real receipt wins over Stop.
    /// Publish results only when true, to the captured page even if another page is active.
    /// </summary>
    public bool Settle(QueryExecution request, QueryOutcome outcome)
    {
        if (!Current(request) || request.Dispatched == (outcome == QueryOutcome.NotSent)) return false;
        var tab = request.Lease.Tab;
        tab.Execution = null;
        // Aborted preparation must not erase a previous receipt or unknown outcome.
        if (request.Dispatched) tab.Outcome = outcome;
        request.Finish();
        if (outcome == QueryOutcome.Unknown) Retire(tab);
        return true;
    }
}

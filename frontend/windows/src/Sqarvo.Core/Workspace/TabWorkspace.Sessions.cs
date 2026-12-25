namespace Sqarvo.Core.Workspace;

using static CommandStatus;

public sealed partial class TabWorkspace
{
    public const int SessionLimit = 8;
    private readonly List<SessionLease> leases = [];
    private readonly HashSet<Guid> exited = [];
    public int Occupied => leases.Count;
    public IReadOnlyList<SessionLease> Leases => leases.AsReadOnly();
    public Guid? Backend { get; private set; }
    private BrowseSessions Browsing => new(Navigation?.BrowseSessionId, ObjectsScope?.BrowseSessionId);

    /// <summary>Use a stable per-process identity across handshakes, never the IPC credential.</summary>
    public void Online(Guid instance)
    {
        if (instance == Guid.Empty) throw new ArgumentException(nameof(instance));
        if (Backend != instance && !exited.Contains(instance)) ChangeBackend(instance);
    }

    public void Lost(Guid instance)
    {
        if (Backend == instance) ChangeBackend(null);
    }

    private void ChangeBackend(Guid? next, bool confirmedExit = false)
    {
        var previous = Backend;
        Backend = next;
        if (previous == null) return;
        if (Navigation != null) Navigation = Navigation with { BrowseSessionId = null };
        if (ObjectsScope != null) ObjectsScope = ObjectsScope with { BrowseSessionId = null };
        // Cancel runs external callbacks synchronously. Detach every old request first,
        // then notify only the captured operations, even if a callback reconnects a tab.
        List<Action> callbacks = [];
        foreach (var lease in leases)
            if (lease.Backend == previous && Invalidate(lease.Tab) is { } cancel)
                callbacks.Add(cancel);
        if (confirmedExit) ReleaseExited(previous.Value);
        foreach (var cancel in callbacks) cancel();
    }

    /// <summary>Process exit is final. Unlike Lost, it forbids even a reentrant handshake.</summary>
    public void Exited(Guid instance)
    {
        if (!exited.Add(instance)) return;
        if (Backend == instance) ChangeBackend(null, confirmedExit: true);
        else ReleaseExited(instance);
    }

    private void ReleaseExited(Guid instance)
    {
        browseSessions.RemoveWhere(b => b.Backend == instance);
        foreach (var lease in leases.Where(l => l.Backend == instance).ToArray())
            Release(lease);
    }

    public CommandStatus Bind(WorkspaceTab tab, ConnectionTarget target)
    {
        if (!pages.Contains(tab)) return Stale;
        if (tab.Kind != TabKind.Query) return Unavailable;
        if (tab.Target?.ProfileId == target.ProfileId) return SameConnection;
        if (!target.Valid) return Unavailable;
        if (Backend == null) return Offline;
        if (tab.Prompt != null || tab.Execution != null ||
            tab.Lease is { Phase: not LeasePhase.Connected }) return Busy;
        if ((tab.Guards & ~TabGuard.Sql) != 0) return Protected;
        if (tab.Lease is { } current)
        {
            // Reserve the existing slot for the replacement, including at the limit.
            tab.NextBinding = (target, Browsing);
            tab.Binding = BindingState.Binding;
            current.Phase = LeasePhase.Releasing;
            return Allowed;
        }
        if (Occupied >= SessionLimit) return Limit;
        Reserve(tab, target);
        return Allowed;
    }

    /// <summary>Explicit retry, including restoration after a failed rebind. Never executes SQL.</summary>
    public CommandStatus Reconnect(WorkspaceTab tab)
    {
        if (!pages.Contains(tab)) return Stale;
        if (Backend == null) return Offline;
        if (tab.Lease != null || tab.Prompt != null) return Busy;
        if (tab.Guards.HasFlag(TabGuard.AwaitingReceipt)) return Protected;
        if ((tab.Target ?? tab.Data?.Target) is not { } target) return SelectConnection;
        if (Occupied >= SessionLimit) return Limit;
        Reserve(tab, target);
        return Allowed;
    }

    private void Reserve(WorkspaceTab tab, ConnectionTarget target, BrowseSessions deferred = default)
    {
        tab.Binding = BindingState.Binding;
        // A rebind can wait for Disconnect while navigation and the fixed Objects scope change.
        tab.Lease = new(Backend!.Value, tab, target, deferred, Browsing);
        leases.Add(tab.Lease);
    }

    public bool CancelBinding(WorkspaceTab tab)
    {
        if (!pages.Contains(tab)) return false;
        if (tab.NextBinding != null)
        {
            tab.NextBinding = null;
            tab.Binding = BindingState.Cancelled;
            return true;
        }
        if (tab.Lease is not { Phase: LeasePhase.Connecting } lease) return false;
        tab.Binding = BindingState.Cancelled;
        lease.Cancel();
        return true;
    }

    /// <summary>Connect timed out without an ID. Reject late success but retain its cleanup handle.</summary>
    public bool ConnectionUncertain(SessionLease lease)
    {
        if (!leases.Contains(lease) || lease.Phase != LeasePhase.Connecting) return false;
        lease.Tab.Binding = BindingState.Failed;
        lease.Cancel();
        return true;
    }

    /// <summary>
    /// Supply the verified physical context, preserving the requested schema as separate scope.
    /// A late or mismatched session enters Releasing. Never disconnect another page's session.
    /// </summary>
    public bool Connected(SessionLease lease, SessionIdentity identity, ConnectionTarget? actual)
    {
        if (!leases.Contains(lease) || lease.Phase is not (LeasePhase.Connecting or LeasePhase.Cancelling))
            return false;
        if (string.IsNullOrWhiteSpace(identity.ConnectionId) || string.IsNullOrWhiteSpace(identity.SessionId) ||
            leases.Any(l => l.Backend == lease.Backend && (l.Identity?.ConnectionId == identity.ConnectionId ||
                l.Identity?.SessionId == identity.SessionId)) ||
            lease.Excludes(identity.SessionId) ||
            browseSessions.Any(b => b.Backend == lease.Backend &&
                (b.SessionId == identity.SessionId || b.ConnectionId == identity.ConnectionId)))
        {
            // No safe disconnect handle. Keep the reservation until release is proven.
            if (lease.Phase == LeasePhase.Connecting) lease.Tab.Binding = BindingState.Failed;
            lease.Phase = LeasePhase.Releasing;
            return false;
        }

        lease.Identity = identity;
        if (lease.Phase != LeasePhase.Connecting || lease.Backend != Backend ||
            actual == null || !lease.Requested.Matches(actual))
        {
            if (lease.Phase == LeasePhase.Connecting) lease.Tab.Binding = BindingState.Failed;
            lease.Phase = LeasePhase.Releasing;
            return false;
        }
        lease.Phase = LeasePhase.Connected;
        lease.Tab.Binding = BindingState.Ready;
        lease.Tab.Target = actual;
        return true;
    }

    /// <summary>Only for a definitive failure with no session. A timeout is not evidence of release.</summary>
    public bool ConnectionFailed(SessionLease lease)
    {
        if (!leases.Contains(lease) || lease.Phase is not (LeasePhase.Connecting or LeasePhase.Cancelling))
            return false;
        if (lease.Phase == LeasePhase.Connecting) lease.Tab.Binding = BindingState.Failed;
        Release(lease);
        return true;
    }

    /// <summary>Invalidate only this binding. A worker must still drain it before ConfirmReleased.</summary>
    public bool Disconnect(SessionLease lease)
    {
        if (!leases.Contains(lease) || lease.Phase != LeasePhase.Connected) return false;
        Retire(lease.Tab);
        return true;
    }

    private static void Retire(WorkspaceTab tab) => Invalidate(tab)?.Invoke();

    private static Action? Invalidate(WorkspaceTab tab)
    {
        tab.NextBinding = null;
        if (tab.Binding is BindingState.Ready or BindingState.Binding)
            tab.Binding = BindingState.Disconnected;
        var lease = tab.Lease;
        if (lease?.Phase == LeasePhase.Connected)
        {
            if (lease.TransactionGuards != TabGuard.None) tab.HasUnconfirmedPreviousTransaction = true;
            lease.Phase = LeasePhase.Releasing;
        }
        if (tab.Execution is { } run)
        {
            tab.Execution = null;
            if (run.Dispatched) tab.Outcome = QueryOutcome.Unknown;
            return run.CancelAndFinish;
        }
        return lease?.Phase == LeasePhase.Connecting ? lease.PrepareCancel() : null;
    }

    /// <summary>After Cancel, cursor Close and confirmed Disconnect. Duplicate receipts are inert.</summary>
    public bool ConfirmReleased(SessionLease lease)
    {
        if (!leases.Contains(lease) || lease.Phase != LeasePhase.Releasing) return false;
        Release(lease);
        return true;
    }

    private void Release(SessionLease lease)
    {
        leases.Remove(lease);
        lease.Phase = LeasePhase.Released;
        lease.Finish();
        var tab = lease.Tab;
        tab.Lease = null;
        if (tab.NextBinding is { } next)
        {
            tab.NextBinding = null;
            Reserve(tab, next.Target, next.Excluded);
        }
    }
}

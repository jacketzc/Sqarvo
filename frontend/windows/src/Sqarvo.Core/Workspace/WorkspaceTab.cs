namespace Sqarvo.Core.Workspace;

/// <summary>Non-secret profile identity and exact namespace. A schema is never a database.</summary>
public sealed record ConnectionTarget(string ProfileId, ulong Revision, string DriverId,
    string? Database = null, string? Schema = null)
{
    internal bool Valid => !string.IsNullOrWhiteSpace(ProfileId) && Revision != 0 &&
        !string.IsNullOrWhiteSpace(DriverId) && Database != "" && Schema != "";

    internal bool Matches(ConnectionTarget actual) =>
        actual.Valid && actual == (this with { Database = Database ?? actual.Database });
}

public sealed record DataObject(ConnectionTarget Target, string Kind, string Name);

/// <summary>Null selection clears navigation. A selected but lost session blocks fallback.</summary>
public sealed record NavigationTarget(ConnectionTarget Target, string? BrowseSessionId);

/// <summary>
/// One live browse session. Retain this instance through Disconnect so a stale receipt cannot
/// remove a later registration that reused the same IDs. Navigation alone supplies only SessionId.
/// </summary>
public sealed class BrowseRegistration
{
    internal BrowseRegistration(Guid backend, string sessionId) => (Backend, SessionId) = (backend, sessionId);

    public Guid Backend { get; }
    public string SessionId { get; }
    public string? ConnectionId { get; internal set; }
}

internal readonly record struct BrowseSessions(string? Navigation, string? Objects)
{
    public bool Contains(string sessionId) => sessionId == Navigation || sessionId == Objects;
}

public enum CommandStatus
{
    Allowed, Offline, FixedPage, SelectConnection, Unavailable, Stale, Limit, Busy,
    SameConnection, Protected, EmptySql, Disconnected, TransactionUnknown
}

public enum CloseScope { This, Others, Left, Right, All }

[Flags]
public enum TabGuard
{
    None = 0, Sql = 1, Rows = 2, Structure = 4, Transaction = 8, UnconfirmedInput = 16,
    AwaitingReceipt = 32, UnknownResult = 64, TransactionUnknown = 128
}

public enum TabKind { Objects, Query, Data }
public enum BindingState { Unbound, Binding, Ready, Failed, Cancelled, Disconnected }
public enum QueryOutcome { NotSent, Success, Empty, Error, Cancelled, Unknown }

/// <summary>Identity is the page instance, never a position, caption, or connection name.</summary>
public sealed class WorkspaceTab
{
    private const TabGuard TransactionFlags = TabGuard.Transaction | TabGuard.TransactionUnknown;
    private TabGuard pageGuards;

    internal WorkspaceTab(TabKind kind, int queryNumber = 0, DataObject? data = null) =>
        (Kind, QueryNumber, Data) = (kind, queryNumber, data);

    public TabKind Kind { get; }
    public int QueryNumber { get; }
    public DataObject? Data { get; }
    public BindingState Binding { get; internal set; }
    public ConnectionTarget? Target { get; internal set; }
    public ConnectionTarget? PendingTarget => NextBinding?.Target ??
        (Lease?.Phase == LeasePhase.Connecting ? Lease.Requested : null);
    public SessionLease? Lease { get; internal set; }
    public SessionIdentity? Session => Lease is { Phase: LeasePhase.Connected } ? Lease.Identity : null;
    public QueryExecution? Execution { get; internal set; }
    public QueryOutcome Outcome { get; internal set; }
    public ClosePrompt? Prompt { get; internal set; }
    /// <summary>Historical warning only. It cannot cause a rollback or protect a new transaction.</summary>
    public bool HasUnconfirmedPreviousTransaction { get; internal set; }

    /// <summary>Drafts belong to the page. Only a live lease can own current transaction state.</summary>
    public TabGuard Guards
    {
        get => pageGuards | (Lease is { Phase: LeasePhase.Connected } current
            ? current.TransactionGuards : TabGuard.None);
        set
        {
            pageGuards = value & ~TransactionFlags;
            if (Lease is { Phase: LeasePhase.Connected } current)
                current.TransactionGuards = value & TransactionFlags;
        }
    }

    internal (ConnectionTarget Target, BrowseSessions Excluded)? NextBinding { get; set; }

    internal bool NeedsPrompt => Guards != TabGuard.None || Execution != null || Outcome == QueryOutcome.Unknown;
}

/// <summary>One prompt for one set of impacts. Never apply a response to a replacement prompt.</summary>
public sealed class ClosePrompt
{
    internal ClosePrompt(WorkspaceTab tab) =>
        (Tab, Guards, Execution, Outcome) = (tab, tab.Guards, tab.Execution, tab.Outcome);

    public WorkspaceTab Tab { get; }
    public TabGuard Guards { get; }
    public QueryExecution? Execution { get; }
    public QueryOutcome Outcome { get; }
}

public sealed record SessionIdentity(string ConnectionId, string SessionId);

public enum LeasePhase { Connecting, Connected, Cancelling, Releasing, Released }

/// <summary>
/// One Connect attempt, including its eventual Disconnect. Keep the instance across awaits.
/// A cancelled attempt still owns its slot until positive evidence of release.
/// </summary>
public sealed class SessionLease
{
    private readonly CancellationTokenSource cancellation = new();
    private bool pendingCancellation;
    internal TabGuard TransactionGuards { get; set; }

    internal SessionLease(Guid backend, WorkspaceTab tab, ConnectionTarget requested,
        BrowseSessions atRequest, BrowseSessions atReservation)
    {
        Backend = backend;
        Tab = tab;
        Requested = requested;
        this.atRequest = atRequest;
        this.atReservation = atReservation;
        Cancellation = cancellation.Token;
    }

    private readonly BrowseSessions atRequest, atReservation;
    internal bool Excludes(string sessionId) => atRequest.Contains(sessionId) || atReservation.Contains(sessionId);
    public Guid Backend { get; }
    public WorkspaceTab Tab { get; }
    public ConnectionTarget Requested { get; }
    public CancellationToken Cancellation { get; }
    public SessionIdentity? Identity { get; internal set; }
    public LeasePhase Phase { get; internal set; }
    public bool CancellationFailed { get; private set; }

    internal void Cancel() => PrepareCancel().Invoke();

    internal Action PrepareCancel()
    {
        Phase = LeasePhase.Cancelling;
        pendingCancellation = true;
        return NotifyCancellation;
    }

    private void NotifyCancellation()
    {
        Signal(cancellation);
        pendingCancellation = false;
        if (Phase == LeasePhase.Released) cancellation.Dispose();
    }

    internal void Signal(CancellationTokenSource source)
    {
        try { source.Cancel(); }
        catch (AggregateException)
        {
            // A callback failure is not a release receipt. Keep the failure local to its lease.
            CancellationFailed = true;
        }
    }

    internal void Finish()
    {
        // A different page's callback can confirm process exit before this notification runs.
        if (!pendingCancellation) cancellation.Dispose();
    }
}

/// <summary>Immutable dispatch input. No SQL is queued for retry or included in ToString().</summary>
public sealed class QueryExecution
{
    private readonly CancellationTokenSource cancellation = new();

    internal QueryExecution(SessionLease lease, string sql) =>
        (Lease, Sql, Cancellation) = (lease, sql, cancellation.Token);

    public SessionLease Lease { get; }
    public string Sql { get; }
    public CancellationToken Cancellation { get; }
    public bool Dispatched { get; internal set; }

    internal void Stop() => Lease.Signal(cancellation);
    internal void CancelAndFinish()
    {
        Stop();
        Finish();
    }
    internal void Finish() => cancellation.Dispose();
}

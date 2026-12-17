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
    internal WorkspaceTab(TabKind kind, int queryNumber = 0, DataObject? data = null) =>
        (Kind, QueryNumber, Data) = (kind, queryNumber, data);

    public TabKind Kind { get; }
    public int QueryNumber { get; }
    public DataObject? Data { get; }
    public BindingState Binding { get; internal set; }
    public ConnectionTarget? Target { get; internal set; }
    public ConnectionTarget? PendingTarget => NextBinding ??
        (Lease?.Phase == LeasePhase.Connecting ? Lease.Requested : null);
    public SessionLease? Lease { get; internal set; }
    public SessionIdentity? Session => Lease is { Phase: LeasePhase.Connected } ? Lease.Identity : null;
    public QueryExecution? Execution { get; internal set; }
    public QueryOutcome Outcome { get; internal set; }
    public ClosePrompt? Prompt { get; internal set; }
    public TabGuard Guards { get; set; }
    internal ConnectionTarget? NextBinding { get; set; }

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

    internal SessionLease(Guid backend, WorkspaceTab tab, ConnectionTarget requested, string? browseSessionId)
    {
        Backend = backend;
        Tab = tab;
        Requested = requested;
        BrowseSessionId = browseSessionId;
        Cancellation = cancellation.Token;
    }

    internal string? BrowseSessionId { get; }
    public Guid Backend { get; }
    public WorkspaceTab Tab { get; }
    public ConnectionTarget Requested { get; }
    public CancellationToken Cancellation { get; }
    public SessionIdentity? Identity { get; internal set; }
    public LeasePhase Phase { get; internal set; }

    internal void Cancel()
    {
        Phase = LeasePhase.Cancelling;
        cancellation.Cancel();
    }

    internal void Finish() => cancellation.Dispose();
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

    internal void Stop() => cancellation.Cancel();
    internal void Finish() => cancellation.Dispose();
}

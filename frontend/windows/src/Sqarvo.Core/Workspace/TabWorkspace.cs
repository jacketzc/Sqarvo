namespace Sqarvo.Core.Workspace;

using static CommandStatus;

/// <summary>Capture at menu/confirmation time. Revalidate before applying the command.</summary>
public sealed record CommandTarget(CommandStatus Status, ConnectionTarget? Target, Guid? Backend,
    string? BrowseSessionId, WorkspaceTab? Page, SessionLease? Lease)
{
    // Include the confirmation context in record equality without changing the command source.
    // Session IDs can be reused after a browse registration is released.
    internal (WorkspaceTab Page, SessionLease? Lease, BrowseRegistration? Registration)? BrowseContext { get; init; }
}

/// <summary>
/// One window, serialized on its owning dispatcher. Marshal RPC receipts back before calling.
/// Callers supply a new navigation snapshot whenever the profile revision or browse session changes.
/// </summary>
public sealed partial class TabWorkspace
{
    private readonly List<WorkspaceTab> pages = [];
    private readonly List<WorkspaceTab> history = [];
    private readonly HashSet<BrowseRegistration> browseSessions = [];
    private NavigationTarget? navigation, objectsScope;
    private int queryNumber;

    public TabWorkspace()
    {
        pages.Add(Objects);
        Pages = pages.AsReadOnly();
        Active = Objects;
        history.Add(Objects);
    }

    public IReadOnlyList<WorkspaceTab> Pages { get; }
    public WorkspaceTab Objects { get; } = new(TabKind.Objects);
    public WorkspaceTab Active { get; private set; }
    public NavigationTarget? Navigation
    {
        get => navigation;
        set => navigation = ObserveBrowse(value);
    }

    public NavigationTarget? ObjectsScope
    {
        get => objectsScope;
        set => objectsScope = ObserveBrowse(value);
    }

    private NavigationTarget? ObserveBrowse(NavigationTarget? selection)
    {
        if (selection?.BrowseSessionId is not { } id) return selection;
        if (Backend is { } backend && TrackBrowse(backend, id, null) != null) return selection;
        return selection with { BrowseSessionId = null };
    }

    /// <summary>Capture an automatically observed registration before requesting its release.</summary>
    public BrowseRegistration? FindBrowseSession(Guid instance, string sessionId) =>
        browseSessions.FirstOrDefault(b => b.Backend == instance && b.SessionId == sessionId);

    /// <summary>
    /// Register both IDs on browse Connect before publishing the session. Returns null on stale
    /// backend or ownership conflict. Clearing navigation or losing transport never frees the IDs.
    /// </summary>
    public BrowseRegistration? RegisterBrowseSession(Guid instance, SessionIdentity identity) =>
        instance == Backend && !string.IsNullOrWhiteSpace(identity.ConnectionId)
            ? TrackBrowse(instance, identity.SessionId, identity.ConnectionId) : null;

    private BrowseRegistration? TrackBrowse(Guid instance, string sessionId, string? connectionId)
    {
        if (string.IsNullOrWhiteSpace(sessionId) ||
            leases.Any(l => l.Backend == instance && l.Identity is { } owned &&
                (owned.SessionId == sessionId || owned.ConnectionId == connectionId))) return null;

        var registration = FindBrowseSession(instance, sessionId);
        if (connectionId != null &&
            (registration?.ConnectionId is { } existing && existing != connectionId ||
             browseSessions.Any(b => b.Backend == instance && b != registration && b.ConnectionId == connectionId)))
            return null;

        if (registration == null)
        {
            registration = new(instance, sessionId);
            browseSessions.Add(registration);
        }
        registration.ConnectionId ??= connectionId;
        return registration;
    }

    /// <summary>Only after confirmed release. Preserve logical selection as unavailable.</summary>
    public bool ConfirmBrowseReleased(BrowseRegistration registration)
    {
        if (!browseSessions.Remove(registration)) return false;
        if (Backend == registration.Backend)
        {
            if (Navigation?.BrowseSessionId == registration.SessionId)
                Navigation = Navigation with { BrowseSessionId = null };
            if (ObjectsScope?.BrowseSessionId == registration.SessionId)
                ObjectsScope = ObjectsScope with { BrowseSessionId = null };
        }
        return true;
    }

    public bool Activate(WorkspaceTab tab)
    {
        if (!pages.Contains(tab)) return false;
        Active = tab;
        history.Remove(tab);
        history.Add(tab);
        return true;
    }

    public bool Move(WorkspaceTab tab, int index)
    {
        if (tab == Objects || index < 1 || index >= pages.Count || !pages.Remove(tab)) return false;
        pages.Insert(index, tab);
        return true;
    }

    public CommandTarget CaptureTarget()
    {
        if (Backend is not { } backend) return new(Offline, null, null, null, null, null);
        if ((Navigation ?? (Active == Objects ? ObjectsScope : null)) is { } selection)
        {
            var registration = selection.BrowseSessionId is { } id ? FindBrowseSession(backend, id) : null;
            bool usable = selection.Target.Valid && registration != null;
            return new(usable ? Allowed : Unavailable, selection.Target, backend,
                selection.BrowseSessionId, Navigation == null ? Objects : null, null)
            {
                BrowseContext = (Active, Active.Lease, registration)
            };
        }

        var status = Active.Lease is { Phase: not LeasePhase.Connected } ? Busy :
            Active.Session == null && (Active.Target != null || Active.Data != null) ? Disconnected : Allowed;
        return new(status, Active.Target, Backend, null, Active, Active.Lease);
    }

    /// <summary>Single entry for toolbar, keyboard, menu and plus. No target means a local draft.</summary>
    public CommandStatus NewQuery(CommandTarget captured)
    {
        if (captured != CaptureTarget()) return Stale;
        if (captured.Status != Allowed) return captured.Status;
        if (captured.Target != null && Occupied >= SessionLimit) return Limit;
        Append(new(TabKind.Query, ++queryNumber), captured.Target);
        return Allowed;
    }

    public CommandStatus OpenData(DataObject data)
    {
        if (!data.Target.Valid || string.IsNullOrEmpty(data.Name) || string.IsNullOrWhiteSpace(data.Kind))
            return Unavailable;
        var existing = pages.Find(p => p.Data == data);
        if (existing != null)
        {
            Activate(existing);
            return Allowed;
        }
        if (Backend == null) return Offline;
        if (Occupied >= SessionLimit) return Limit;
        Append(new(TabKind.Data, data: data), data.Target);
        return Allowed;
    }

    private void Append(WorkspaceTab page, ConnectionTarget? target)
    {
        pages.Add(page);
        if (target != null) Reserve(page, target);
        Activate(page);
    }

    /// <summary>Freeze visual order without activating the context-menu page.</summary>
    public IReadOnlyList<WorkspaceTab> CloseTargets(WorkspaceTab anchor, CloseScope scope)
    {
        int index = pages.IndexOf(anchor);
        if (index < 0) return [];
        return pages.Where((page, i) => i != 0 && (scope switch
        {
            CloseScope.This => page == anchor,
            CloseScope.Others => page != anchor,
            CloseScope.Left => i < index,
            CloseScope.Right => i > index,
            CloseScope.All => true,
            _ => false
        })).ToArray();
    }

    /// <summary>Process a batch sequentially. Pause on Protected and abort on rejection/cancel.</summary>
    public CommandStatus RequestClose(WorkspaceTab tab)
    {
        if (!pages.Contains(tab)) return Stale;
        if (tab == Objects) return FixedPage;
        if (tab.Prompt != null || tab.Guards.HasFlag(TabGuard.AwaitingReceipt)) return Busy;
        if (tab.NeedsPrompt)
        {
            tab.Prompt = new(tab);
            return Protected;
        }
        Remove(tab);
        return Allowed;
    }

    public bool ResolveClose(ClosePrompt prompt, bool discard = false)
    {
        var tab = prompt.Tab;
        if (!pages.Contains(tab) || tab.Prompt != prompt) return false;
        tab.Prompt = null;
        if (!discard || tab.Guards != prompt.Guards || tab.Execution != prompt.Execution ||
            tab.Outcome != prompt.Outcome) return false;
        Remove(tab);
        return true;
    }

    private void Remove(WorkspaceTab tab)
    {
        pages.Remove(tab);
        history.Remove(tab);
        Active = history[^1];
        Retire(tab);
    }
}

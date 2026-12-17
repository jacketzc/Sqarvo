namespace Sqarvo.Core.Workspace;

using static CommandStatus;

/// <summary>Capture at menu/confirmation time. Revalidate before applying the command.</summary>
public sealed record CommandTarget(CommandStatus Status, ConnectionTarget? Target, Guid? Backend,
    string? BrowseSessionId, WorkspaceTab? Page, SessionLease? Lease);

/// <summary>
/// One window, serialized on its owning dispatcher. Marshal RPC receipts back before calling.
/// Callers supply a new navigation snapshot whenever the profile revision or browse session changes.
/// </summary>
public sealed partial class TabWorkspace
{
    private readonly List<WorkspaceTab> pages = [];
    private readonly List<WorkspaceTab> history = [];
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
    public NavigationTarget? Navigation { get; set; }
    public NavigationTarget? ObjectsScope { get; set; }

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
        if (Backend == null) return new(Offline, null, null, null, null, null);
        if ((Navigation ?? (Active == Objects ? ObjectsScope : null)) is { } selection)
        {
            bool usable = selection.Target.Valid && !string.IsNullOrWhiteSpace(selection.BrowseSessionId);
            return new(usable ? Allowed : Unavailable, selection.Target, Backend,
                selection.BrowseSessionId, Navigation == null ? Objects : null, null);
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
        Append(new(TabKind.Query, ++queryNumber), captured.Target, captured.BrowseSessionId);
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
        Append(new(TabKind.Data, data: data), data.Target, Navigation?.BrowseSessionId ?? ObjectsScope?.BrowseSessionId);
        return Allowed;
    }

    private void Append(WorkspaceTab page, ConnectionTarget? target, string? browseSessionId)
    {
        pages.Add(page);
        if (target != null) Reserve(page, target, browseSessionId);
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

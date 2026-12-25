using Sqarvo.Core.Workspace;
using static Sqarvo.Core.Workspace.CommandStatus;

internal static class WorkspaceChecks
{
    private static readonly ConnectionTarget A = new("a", 1, "postgresql", " Db", "Orders");
    private static readonly ConnectionTarget B = new("b", 2, "mysql");

    public static void Run()
    {
        Commands();
        ConfirmationAfterTabSwitch();
        NavigationConfirmation();
        ObjectsConfirmation();
        Ownership();
        Rebinding();
        Capacity();
        FailureIsolation();
        ReentrantLoss();
        ThrowingCancellation();
        BrowseBinding();
        BrowseRebinding();
        BrowseReconnect();
        InheritedBrowseAfterClear();
        ReconnectAfterClear();
        BrowseLifecycle();
        BrowseBackendIsolation();
        LateBrowseReceipt();
        ExitReentry();
        ReplacementDuringExit();
        QueryTransaction();
        DataTransaction();
        UnknownTransaction();
        ReconnectDuringLoss();
        Closing();
        Console.WriteLine("PASS workspace targets, tabs, session ownership, cancellation, receipts and guards");
    }

    private static void Check(bool condition, [System.Runtime.CompilerServices.CallerLineNumber] int line = 0)
    {
        if (!condition) throw new InvalidOperationException($"Workspace check failed at line {line}");
    }

    private static TabWorkspace Ready()
    {
        var w = new TabWorkspace();
        w.Online(Guid.NewGuid());
        return w;
    }

    private static WorkspaceTab Open(TabWorkspace w)
    {
        Check(w.NewQuery(w.CaptureTarget()) == Allowed);
        return w.Active;
    }

    private static void Connect(TabWorkspace w, WorkspaceTab tab, string id, ConnectionTarget actual)
    {
        Check(w.Connected(tab.Lease!, new("c-" + id, id), actual));
        Check(tab.Target == actual && tab.Session?.SessionId == id);
    }

    private static void Commands()
    {
        var w = new TabWorkspace();
        Check(w.Pages.Single() == w.Objects && w.Active == w.Objects);
        Check(w.RequestClose(w.Objects) == FixedPage && !w.Move(w.Objects, 1));
        Check(w.NewQuery(w.CaptureTarget()) == Offline);
        w.Online(Guid.NewGuid());
        var draft = Open(w);
        Check(draft.QueryNumber == 1 && w.Occupied == 0 && w.CanExecute(draft, "x") == SelectConnection);
        w.Navigation = new(A, "browse");
        var captured = w.CaptureTarget();
        w.Navigation = new(A with { Revision = 2 }, "browse");
        Check(w.NewQuery(captured) == Stale);
        captured = w.CaptureTarget();
        w.Navigation = new(w.Navigation.Target, "replacement");
        Check(w.NewQuery(captured) == Stale);
        Check(w.Bind(draft, A) == Allowed && w.CanExecute(draft, "x") == Busy);
        Connect(w, draft, "one", A);
        w.Navigation = new(B, null);
        Check(w.NewQuery(w.CaptureTarget()) == Unavailable && w.Active == draft);
        w.Navigation = new(B, "browse-b");
        Check(w.CaptureTarget().Target == B && draft.Target == A);
        w.Navigation = null;
        var second = Open(w);
        Check(second.Lease!.Requested == A && second.Session == null && w.Occupied == 2);
        Check(w.Activate(draft));
        Connect(w, second, "two", A);
        Check(w.Active == draft && draft.Session != second.Session);
        Check(w.CanExecute(draft, " \t") == EmptySql);
        w.Navigation = new(A with { Database = "other" }, "pg2");
        Check(w.Bind(draft, w.Navigation.Target) == SameConnection && draft.Target == A);
        Check(Open(w).Lease!.Requested.Database == "other" && draft.Session!.SessionId == "one");
    }

    private static void ConfirmationAfterTabSwitch()
    {
        var w = OpenDraftWithSession();
        var first = w.Active;
        w.Navigation = new(B, "browse-b");
        var second = Open(w);
        Connect(w, second, "b", B);
        w.Navigation = new(A, "browse-a");
        Check(w.Activate(first));
        var captured = w.CaptureTarget();
        Check(w.Activate(second));
        Check(w.NewQuery(captured) == Stale);
        Check(w.Active == second && w.Pages.Count == 3 && w.Occupied == 2);
        Check(captured != w.CaptureTarget() && Open(w).PendingTarget == A);
    }

    private static void NavigationConfirmation() => ReplacedBrowseConfirmation(true);
    private static void ObjectsConfirmation() => ReplacedBrowseConfirmation(false);

    private static void ReplacedBrowseConfirmation(bool navigation)
    {
        var w = Ready();
        var backend = w.Backend!.Value;
        void SelectTarget()
        {
            if (navigation) w.Navigation = new(A, "shared");
            else w.ObjectsScope = new(A, "shared");
        }

        var old = w.RegisterBrowseSession(backend, new("old", "shared"))!;
        SelectTarget();
        var captured = w.CaptureTarget();
        Check(captured.Status == Allowed && w.ConfirmBrowseReleased(old));
        Check(w.RegisterBrowseSession(backend, new("new", "shared")) != null);
        SelectTarget();
        Check(w.NewQuery(captured) == Stale);
        Check(w.Active == w.Objects && w.Pages.Count == 1 && w.Occupied == 0);
        var current = w.CaptureTarget();
        SelectTarget();
        Check(current != captured && w.NewQuery(current) == Allowed && w.Occupied == 1);
    }

    private static void Ownership()
    {
        var w = Ready();
        w.Navigation = new(A, "browse");
        var first = Open(w);
        Connect(w, first, "one", A);
        var other = Open(w);
        Connect(w, other, "two", A);
        var a = w.BeginExecution(first, "alpha")!;
        var b = w.BeginExecution(other, "beta")!;
        Check(w.Dispatch(a) && w.Dispatch(b) && !w.Dispatch(a));
        Check(w.CanStop(a) && w.Stop(a) && a.Cancellation.IsCancellationRequested && !w.Stop(a));
        Check(!w.CanStop(a) && w.CanStop(b));
        Check(w.Bind(first, B) == Busy && w.BeginExecution(first, "again") == null);
        Check(w.Settle(a, QueryOutcome.Success) && first.Outcome == QueryOutcome.Success);
        var next = w.BeginExecution(first, "other")!;
        Check(!w.Settle(a, QueryOutcome.Error) && !w.Stop(a) && first.Execution == next);
        Check(w.Stop(next) && !w.Dispatch(next));
        Check(w.Settle(next, QueryOutcome.NotSent));
        var stopped = w.BeginExecution(first, "stop")!;
        Check(w.Dispatch(stopped) && w.Stop(stopped));
        Check(!w.Settle(stopped, QueryOutcome.NotSent) && w.Settle(stopped, QueryOutcome.Cancelled));
        Check(first.Outcome == QueryOutcome.Cancelled && w.CanExecute(first, "retry") == Allowed);
        Check(w.Settle(b, QueryOutcome.Unknown) && other.Session == null && w.Occupied == 2);
        Check(w.CanExecute(other, "beta") != Allowed && w.Reconnect(other) == Busy);
        Check(w.ConfirmReleased(other.Lease!) && w.Reconnect(other) == Allowed);
        Connect(w, other, "three", A);
        Check(other.Execution == null && other.Outcome == QueryOutcome.Unknown);
        Check(!w.Settle(b, QueryOutcome.Success) && other.Session!.SessionId == "three");
        Check(w.RequestClose(other) == Protected && !w.ResolveClose(other.Prompt!));
        var retry = w.BeginExecution(other, "retry")!;
        other.Guards = TabGuard.TransactionUnknown;
        Check(!w.Dispatch(retry) && w.Settle(retry, QueryOutcome.NotSent));
        Check(other.Outcome == QueryOutcome.Unknown);
        Check(first.Session!.SessionId == "one");
    }

    private static void Rebinding()
    {
        var w = Ready();
        w.Navigation = new(A, "browse");
        var tab = Open(w);
        Connect(w, tab, "a1", A);
        tab.Guards = TabGuard.Sql | TabGuard.Transaction;
        Check(w.Bind(tab, B) == Protected);
        tab.Guards = TabGuard.Rows;
        Check(w.Bind(tab, B) == Protected);
        tab.Guards = TabGuard.Sql;
        var old = tab.Lease!;
        Check(w.Bind(tab, B) == Allowed && tab.Session == null && old.Phase == LeasePhase.Releasing);
        Check(tab.PendingTarget == B);
        Check(tab.Target == A && w.Bind(tab, B) == Busy && w.Occupied == 1);
        Check(w.ConfirmReleased(old) && tab.Lease!.Requested == B && !w.ConfirmReleased(old));
        Check(w.ConnectionFailed(tab.Lease!) && tab.Target == A && tab.Session == null);
        Check(w.CanExecute(tab, "x") == Disconnected && tab.Guards == TabGuard.Sql);
        Check(tab.Binding == BindingState.Failed);
        Check(w.Reconnect(tab) == Allowed && tab.Lease!.Requested == A);
        var wrong = tab.Lease!;
        Check(!w.Connected(wrong, new("bad", "bad"), A with { Database = "Db" }));
        Check(wrong.Phase == LeasePhase.Releasing && tab.Session == null && w.ConfirmReleased(wrong));
        Check(w.Reconnect(tab) == Allowed);
        var cancelled = tab.Lease!;
        Check(w.CancelBinding(tab) && cancelled.Cancellation.IsCancellationRequested);
        Check(!w.Connected(cancelled, new("late", "late"), A) && w.Occupied == 1);
        Check(cancelled.Phase == LeasePhase.Releasing && w.ConfirmReleased(cancelled));
        Check(tab.Binding == BindingState.Cancelled);
        Check(w.Reconnect(tab) == Allowed);
        Connect(w, tab, "a2", A);
        Check(!w.ConnectionFailed(cancelled) && tab.Session!.SessionId == "a2");
        Check(w.Bind(tab, B) == Allowed && w.ConfirmReleased(tab.Lease!));
        Connect(w, tab, "b1", B with { Database = "actual" });
        Check(tab.Guards == TabGuard.Sql && tab.Execution == null);
    }

    private static void FailureIsolation()
    {
        var w = Ready();
        var backend = w.Backend!.Value;
        w.ObjectsScope = new(A, "scope");
        Check(w.CaptureTarget().Target == A);
        w.Navigation = new(B, "browse");
        var original = Open(w);
        Connect(w, original, "one", B);
        var duplicate = Open(w).Lease!;
        Check(!w.Connected(duplicate, new("c-one", "other"), B));
        Check(duplicate.Identity == null && original.Session!.SessionId == "one");
        var invalid = Open(w).Lease!;
        w.Navigation = null;
        Check(!w.Connected(invalid, new("c-browse", "browse"), B) && invalid.Identity == null);
        Check(w.Activate(original));
        var captured = w.CaptureTarget();
        var uncertain = Open(w).Lease!;
        Check(w.ConnectionUncertain(uncertain) && w.Occupied == 4);
        Check(!w.Connected(uncertain, new("c-uncertain", "late"), B));
        Check(uncertain.Identity?.SessionId == "late" && w.ConfirmReleased(uncertain));
        Check(w.Activate(original));
        original.Guards = TabGuard.TransactionUnknown;
        Check(w.CanExecute(original, "x") == TransactionUnknown && w.Bind(original, A) == Protected);
        original.Guards = TabGuard.None;
        var run = w.BeginExecution(original, "x")!;
        Check(w.Dispatch(run));
        w.Lost(backend);
        Check(run.Cancellation.IsCancellationRequested && original.Outcome == QueryOutcome.Unknown);
        Check(!w.Settle(run, QueryOutcome.Success) && original.Target == B);
        w.Online(backend);
        Check(w.NewQuery(captured) == Stale && w.Occupied == 3 && w.Reconnect(original) == Busy);
        Check(w.ConfirmReleased(original.Lease!) && w.Reconnect(original) == Allowed);
        Connect(w, original, "new", B);
        Check(w.NewQuery(captured) == Stale && original.Execution == null);
        Check(w.Bind(original, A) == Allowed && w.CancelBinding(original));
        Check(w.ConfirmReleased(original.Lease!) && original.Lease == null && original.Target == B);
        var closing = OpenDraftWithSession();
        var old = closing.Active.Lease!;
        Check(closing.Bind(closing.Active, B) == Allowed && closing.RequestClose(closing.Active) == Allowed);
        Check(closing.ConfirmReleased(old) && closing.Occupied == 0 && closing.Active == closing.Objects);
    }

    private static TabWorkspace OpenDraftWithSession()
    {
        var w = Ready();
        var tab = Open(w);
        Check(w.Bind(tab, A) == Allowed);
        Connect(w, tab, "a", A);
        return w;
    }

    private static void ReentrantLoss()
    {
        var w = OpenDraftWithSession();
        var backend = w.Backend!.Value;
        var first = w.BeginExecution(w.Active, "first")!;
        var second = Open(w);
        Connect(w, second, "second", A);
        var prepared = w.BeginExecution(second, "prepared")!;
        var third = Open(w);
        Connect(w, third, "third", A);
        var sent = w.BeginExecution(third, "sent")!;
        Check(w.Dispatch(sent));
        var connecting = Open(w).Lease!;
        bool called = false, dispatched = false, settled = false, late = false, invalidated = false;
        using var registration = first.Cancellation.Register(() =>
        {
            called = true;
            invalidated = w.Backend == null && second.Session == null && third.Session == null &&
                connecting.Phase == LeasePhase.Cancelling;
            dispatched = w.Dispatch(prepared);
            settled = w.Settle(prepared, QueryOutcome.Success);
            late = w.Settle(sent, QueryOutcome.Success);
            w.Online(backend);
        });
        w.Lost(backend);
        Check(called && !dispatched && !settled && !late && invalidated);
        Check(second.Outcome == QueryOutcome.NotSent && third.Outcome == QueryOutcome.Unknown);
        Check(prepared.Cancellation.IsCancellationRequested && sent.Cancellation.IsCancellationRequested);
        Check(connecting.Cancellation.IsCancellationRequested && !w.Dispatch(prepared));
        Check(!w.Connected(connecting, new("late", "late"), A) && w.Occupied == 4);
    }

    private static void ThrowingCancellation()
    {
        var w = OpenDraftWithSession();
        var backend = w.Backend!.Value;
        var first = w.BeginExecution(w.Active, "first")!;
        var other = Open(w);
        Connect(w, other, "other", A);
        var last = w.BeginExecution(other, "last")!;
        var pending = Open(w).Lease!;
        Check(w.Dispatch(last));
        using var one = first.Cancellation.Register(() => throw new InvalidOperationException());
        using var two = pending.Cancellation.Register(() => throw new InvalidOperationException());
        w.Lost(backend);
        w.Online(Guid.NewGuid());
        Check(first.Lease.CancellationFailed && pending.CancellationFailed && !last.Lease.CancellationFailed);
        Check(pending.Cancellation.IsCancellationRequested && last.Cancellation.IsCancellationRequested);
        Check(!w.Settle(last, QueryOutcome.Success) && other.Outcome == QueryOutcome.Unknown);
        Check(w.CanExecute(other, "again") != Allowed && w.Occupied == 3);
        w.Exited(backend);
        Check(w.Occupied == 0 && w.Reconnect(other) == Allowed);
    }

    private static void RejectBrowse(TabWorkspace w, WorkspaceTab tab, ConnectionTarget target, string id)
    {
        var lease = tab.Lease!;
        Check(!w.Connected(lease, new("c-" + id, id), target));
        Check(lease.Identity == null && tab.Session == null && w.CanExecute(tab, "x") != Allowed);
        Check(w.RequestClose(tab) == Allowed && lease.Identity == null && w.Occupied == 1);
    }

    private static void BrowseBinding()
    {
        var w = Ready();
        var tab = Open(w);
        w.Navigation = new(B, "browse-b");
        Check(w.Bind(tab, B) == Allowed);
        w.Navigation = null;
        RejectBrowse(w, tab, B, "browse-b");
    }

    private static void BrowseRebinding()
    {
        var w = OpenDraftWithSession();
        var tab = w.Active;
        w.Navigation = new(B, "browse-b");
        Check(w.Bind(tab, B) == Allowed);
        w.Navigation = null;
        Check(w.ConfirmReleased(tab.Lease!));
        RejectBrowse(w, tab, B, "browse-b");
    }

    private static void BrowseReconnect()
    {
        var w = OpenDraftWithSession();
        var tab = w.Active;
        Check(w.Disconnect(tab.Lease!) && w.ConfirmReleased(tab.Lease!));
        w.Navigation = new(B, "browse-b");
        w.ObjectsScope = new(A, "scope-a");
        Check(w.Reconnect(tab) == Allowed);
        w.Navigation = w.ObjectsScope = null;
        RejectBrowse(w, tab, A, "scope-a");
    }

    private static void InheritedBrowseAfterClear()
    {
        var w = Ready();
        w.Navigation = new(A, "browse-a");
        var source = Open(w);
        Connect(w, source, "x", A);
        w.Navigation = null;
        var inherited = Open(w);
        var lease = inherited.Lease!;
        Check(!w.Connected(lease, new("browse-connection", "browse-a"), A));
        Check(w.CanExecute(inherited, "x") != Allowed && w.RequestClose(inherited) == Allowed);
        Check(lease.Identity == null && source.Session?.SessionId == "x" && w.Occupied == 2);
    }

    private static void ReconnectAfterClear()
    {
        var w = Ready();
        w.Navigation = new(A, "browse-a");
        var tab = Open(w);
        Connect(w, tab, "x", A);
        w.Navigation = null;
        Check(w.Disconnect(tab.Lease!) && w.ConfirmReleased(tab.Lease!));
        Check(w.Reconnect(tab) == Allowed);
        RejectBrowse(w, tab, A, "browse-a");
    }

    private static void BrowseLifecycle()
    {
        var w = Ready();
        var backend = w.Backend!.Value;
        var identity = new SessionIdentity("browse-connection", "browse-a");
        w.ObjectsScope = new(A, identity.SessionId);
        w.ObjectsScope = null;
        var observed = w.FindBrowseSession(backend, identity.SessionId);
        Check(observed != null && observed.ConnectionId == null);
        var registration = w.RegisterBrowseSession(backend, identity)!;
        Check(registration == observed && registration.ConnectionId == identity.ConnectionId);
        Check(w.RegisterBrowseSession(backend, identity) == registration && w.Occupied == 0);
        Check(w.RegisterBrowseSession(backend, new("other", identity.SessionId)) == null);
        Check(w.RegisterBrowseSession(backend, new(identity.ConnectionId, "other")) == null);

        var tab = Open(w);
        Check(w.Bind(tab, A) == Allowed);
        var lease = tab.Lease!;
        Check(!w.Connected(lease, new(identity.ConnectionId, "different"), A));
        Check(lease.Identity == null && w.ConfirmReleased(lease));
        w.Navigation = new(A, identity.SessionId);
        var captured = w.CaptureTarget();
        Check(w.ConfirmBrowseReleased(registration));
        Check(w.CaptureTarget().Status == Unavailable && w.NewQuery(captured) == Stale);
        var replacement = w.RegisterBrowseSession(backend, identity)!;
        Check(replacement != registration && !w.ConfirmBrowseReleased(registration));
        Check(w.FindBrowseSession(backend, identity.SessionId) == replacement);
        Check(w.ConfirmBrowseReleased(replacement));
        Check(w.Bind(tab, A) == Allowed && w.Connected(tab.Lease!, identity, A));
        Check(w.RegisterBrowseSession(backend, identity) == null && w.CanExecute(tab, "x") == Allowed);
    }

    private static void BrowseBackendIsolation()
    {
        var w = Ready();
        var old = w.Backend!.Value;
        var identity = new SessionIdentity("c", "s");
        var registered = w.RegisterBrowseSession(old, identity)!;
        w.Lost(old);
        w.Online(old);
        var tab = Open(w);
        Check(w.Bind(tab, A) == Allowed);
        Check(!w.Connected(tab.Lease!, new("other", "s"), A) && tab.Lease!.Identity == null);
        var next = Guid.NewGuid();
        w.Online(next);
        Check(w.RegisterBrowseSession(old, identity) == null);
        var current = w.RegisterBrowseSession(next, identity)!;
        w.Navigation = new(A, "s");
        w.Exited(old);
        Check(!w.ConfirmBrowseReleased(registered) && w.FindBrowseSession(old, "s") == null);
        Check(w.FindBrowseSession(next, "s") == current && w.CaptureTarget().Status == Allowed);
        Check(w.ConfirmBrowseReleased(current) && w.CaptureTarget().Status == Unavailable);
    }

    private static void LateBrowseReceipt()
    {
        var w = Ready();
        var old = w.Backend!.Value;
        var identity = new SessionIdentity("browse", "catalog");
        var oldBrowse = w.RegisterBrowseSession(old, identity)!;
        var tab = Open(w);
        Check(w.Bind(tab, A) == Allowed);
        var pending = tab.Lease!;
        var next = Guid.NewGuid();
        w.Online(next);
        var newBrowse = w.RegisterBrowseSession(next, identity)!;
        w.ObjectsScope = new(A, identity.SessionId);
        Check(!w.Connected(pending, new(identity.ConnectionId, "late"), A));
        Check(pending.Identity == null && pending.Phase == LeasePhase.Releasing);
        Check(w.ConfirmBrowseReleased(oldBrowse) && w.FindBrowseSession(next, "catalog") == newBrowse);
        Check(w.ObjectsScope?.BrowseSessionId == "catalog" && w.ConfirmBrowseReleased(newBrowse));
        Check(w.ObjectsScope?.BrowseSessionId == null);
    }

    private static void ExitReentry()
    {
        var w = Ready();
        var old = w.Backend!.Value;
        var draft = Open(w);
        var running = Open(w);
        Check(w.Bind(running, A) == Allowed);
        Connect(w, running, "x", A);
        var run = w.BeginExecution(running, "sent")!;
        Check(w.Dispatch(run));
        CommandStatus? bind = null;
        using var callback = run.Cancellation.Register(() =>
        {
            w.Online(old);
            bind = w.Bind(draft, B);
        });
        w.Exited(old);
        Check(bind == Offline && w.Backend == null && w.CaptureTarget().Status == Offline);
        Check(draft.Binding == BindingState.Unbound && draft.Lease == null && draft.PendingTarget == null);
        Check(w.Occupied == 0 && running.Binding == BindingState.Disconnected);
        Check(run.Cancellation.IsCancellationRequested && !run.Lease.CancellationFailed);
        w.Online(old);
        Check(w.Backend == null);
    }

    private static void ReplacementDuringExit()
    {
        var w = OpenDraftWithSession();
        var old = w.Backend!.Value;
        var next = Guid.NewGuid();
        var tab = w.Active;
        var run = w.BeginExecution(tab, "x")!;
        var pending = Open(w).Lease!;
        using var callback = run.Cancellation.Register(() =>
        {
            w.Exited(old);
            w.Online(next);
            w.Online(old);
            if (w.Reconnect(tab) == Allowed) Connect(w, tab, "new", A);
        });
        w.Exited(old);
        Check(!run.Lease.CancellationFailed && pending.Cancellation.IsCancellationRequested);
        Check(w.Backend == next && w.Occupied == 1 && tab.Session?.SessionId == "new");
        Check(tab.Lease?.Backend == next && w.CanExecute(tab, "x") == Allowed);
    }

    private static void QueryTransaction()
    {
        var w = OpenDraftWithSession();
        var tab = w.Active;
        tab.Guards = TabGuard.Sql | TabGuard.Transaction;
        Check(w.Disconnect(tab.Lease!) && w.ConfirmReleased(tab.Lease!) && w.Reconnect(tab) == Allowed);
        Check(tab.HasUnconfirmedPreviousTransaction && tab.Guards == TabGuard.Sql);
        Connect(w, tab, "new", A);
        Check(tab.Guards == TabGuard.Sql && tab.HasUnconfirmedPreviousTransaction);
        Check(w.CanExecute(tab, "x") == Allowed && w.Bind(tab, B) == Allowed);
    }

    private static void DataTransaction()
    {
        var w = Ready();
        Check(w.OpenData(new(A, "table", "Orders")) == Allowed);
        var tab = w.Active;
        Connect(w, tab, "old", A);
        tab.Guards = TabGuard.Rows | TabGuard.Transaction;
        Check(w.Disconnect(tab.Lease!) && w.ConfirmReleased(tab.Lease!) && w.Reconnect(tab) == Allowed);
        Connect(w, tab, "new", A);
        Check(tab.HasUnconfirmedPreviousTransaction);
        Check(w.RequestClose(tab) == Protected && tab.Prompt!.Guards == TabGuard.Rows);
        Check(!w.ResolveClose(tab.Prompt!));
        tab.Guards = TabGuard.Transaction;
        Check(w.RequestClose(tab) == Protected && tab.Prompt!.Guards == TabGuard.Transaction);
    }

    private static void UnknownTransaction()
    {
        var w = OpenDraftWithSession();
        var tab = w.Active;
        var other = Open(w);
        Connect(w, other, "other", A);
        tab.Guards = TabGuard.TransactionUnknown;
        Check(w.RequestClose(tab) == Protected);
        var prompt = tab.Prompt!;
        w.Exited(w.Backend!.Value);
        Check(!w.ResolveClose(prompt, discard: true));
        Check(tab.HasUnconfirmedPreviousTransaction && !other.HasUnconfirmedPreviousTransaction);
        w.Online(Guid.NewGuid());
        Check(w.Reconnect(tab) == Allowed);
        Connect(w, tab, "new", A);
        Check(tab.HasUnconfirmedPreviousTransaction && tab.Guards == TabGuard.None);
        Check(w.CanExecute(tab, "x") == Allowed && w.RequestClose(tab) == Allowed);
    }

    private static void ReconnectDuringLoss()
    {
        var w = OpenDraftWithSession();
        var old = w.Backend!.Value;
        var first = w.BeginExecution(w.Active, "first")!;
        var other = Open(w);
        Connect(w, other, "other", A);
        var sent = w.BeginExecution(other, "sent")!;
        Check(w.Dispatch(sent));
        var pending = Open(w).Lease!;
        using var callback = first.Cancellation.Register(() =>
        {
            w.Exited(old);
            w.Online(Guid.NewGuid());
            if (w.Reconnect(other) == Allowed) Connect(w, other, "new", A);
        });
        w.Lost(old);
        Check(!first.Lease.CancellationFailed && pending.Cancellation.IsCancellationRequested);
        Check(sent.Cancellation.IsCancellationRequested && !w.Settle(sent, QueryOutcome.Success));
        Check(other.Session?.SessionId == "new" && w.CanExecute(other, "again") == Allowed);
    }

    private static void Capacity()
    {
        var w = Ready();
        var backend = w.Backend!.Value;
        var table = new DataObject(A, "table", "Sales");
        Check(w.OpenData(table) == Allowed);
        var original = w.Active;
        Check(w.OpenData(table with { Target = A with { Schema = "orders" } }) == Allowed);
        Check(w.Active != original);
        w.Navigation = new(A, "browse");
        for (int i = 2; i < 8; i++) Open(w);
        Check(w.Occupied == 8 && w.NewQuery(w.CaptureTarget()) == Limit);
        Check(w.OpenData(table) == Allowed && w.Active == original && w.Pages.Count == 9);
        var pending = original.Lease!;
        Check(w.RequestClose(original) == Allowed && pending.Cancellation.IsCancellationRequested);
        Check(!w.Connected(pending, new("late", "late"), A) && w.Occupied == 8);
        Check(w.ConfirmReleased(pending) && !w.ConfirmReleased(pending));
        w.Navigation = null;
        w.Activate(w.Objects);
        var draft = Open(w);
        Check(w.Bind(draft, A) == Allowed && w.Occupied == 8);
        Connect(w, draft, "last", A);
        Check(w.Bind(draft, B) == Allowed && w.ConfirmReleased(draft.Lease!) && w.Occupied == 8);
        w.Activate(w.Objects);
        Check(Open(w).Lease == null && w.Occupied == 8);
        w.Lost(backend);
        w.Online(Guid.NewGuid());
        Check(w.Occupied == 8 && w.Bind(w.Active, A) == Limit);
        w.Exited(backend);
        Check(w.Bind(w.Active, A) == Allowed && w.Occupied == 1);
        w.Exited(backend);
        Check(w.Occupied == 1);
    }

    private static void Closing()
    {
        var w = Ready();
        var a = Open(w);
        var b = Open(w);
        var c = Open(w);
        Check(w.Move(c, 1) && w.Active == c);
        var batch = w.CloseTargets(a, CloseScope.Others);
        Check(batch.SequenceEqual([c, b]) && w.Active == c);
        Check(w.RequestClose(b) == Allowed && w.Active == c && !w.Activate(b));
        Check(w.RequestClose(c) == Allowed && w.Active == a);
        a.Guards = TabGuard.AwaitingReceipt;
        Check(w.RequestClose(a) == Busy);
        a.Guards = TabGuard.Sql;
        Check(w.RequestClose(a) == Protected && w.RequestClose(a) == Busy);
        var first = a.Prompt!;
        Check(!w.ResolveClose(first) && a.Prompt == null && w.Active == a);
        Check(w.RequestClose(a) == Protected && !w.ResolveClose(first, discard: true));
        a.Guards |= TabGuard.Rows;
        Check(!w.ResolveClose(a.Prompt!, discard: true) && w.Active == a);
        Check(w.RequestClose(a) == Protected);
        Check(w.ResolveClose(a.Prompt!, discard: true) && w.Active == w.Objects);
        w.Navigation = new(A, "browse");
        var running = Open(w);
        Check(running.QueryNumber == 4);
        Connect(w, running, "running", A);
        var run = w.BeginExecution(running, "x")!;
        Check(w.Dispatch(run) && w.RequestClose(running) == Protected);
        Check(w.ResolveClose(running.Prompt!, discard: true) && run.Cancellation.IsCancellationRequested);
        Check(!w.Settle(run, QueryOutcome.Success) && w.Occupied == 1 && w.Active == w.Objects);
        Check(w.ConfirmReleased(running.Lease!) && w.Occupied == 0);
    }
}

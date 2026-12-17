using Sqarvo.Core.Workspace;
using static Sqarvo.Core.Workspace.CommandStatus;

internal static class WorkspaceChecks
{
    private static readonly ConnectionTarget A = new("a", 1, "postgresql", " Db", "Orders");
    private static readonly ConnectionTarget B = new("b", 2, "mysql");

    public static void Run()
    {
        Commands();
        Ownership();
        Rebinding();
        Capacity();
        FailureIsolation();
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

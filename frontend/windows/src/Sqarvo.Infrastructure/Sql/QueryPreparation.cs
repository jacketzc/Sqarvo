using System.Text;
using Sqarvo.Core.Editor;
using Sqarvo.Core.Workspace;

namespace Sqarvo.Infrastructure.Sql;

internal enum ExecutionScope { Smart, Document, Selection, Current }

/// <summary>
/// Prepare from the frozen editor buffer off the UI thread. Pass a SQL mode observed for
/// this lease only. The owner must recheck IME state before Begin on its dispatcher,
/// then use TabWorkspace.Dispatch immediately before the single RPC.
/// </summary>
internal sealed class QueryPreparation
{
    private static readonly UTF8Encoding Strict = new(false, true);
    private readonly SessionLease lease;
    private readonly EditorPosition position;
    private readonly string sql;
    private readonly CancellationToken cancellation;
    private int consumed;

    private QueryPreparation(SessionLease lease, EditorPosition position, string sql, CancellationToken cancellation) =>
        (this.lease, this.position, this.sql, this.cancellation) = (lease, position, sql, cancellation);

    internal static QueryPreparation Prepare(SessionLease lease, EditorSnapshot snapshot,
        ExecutionScope scope, string? observedMode, CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        var (cursor, raw) = snapshot;
        if (cursor.Id == Guid.Empty || (uint)cursor.Start > raw.Length ||
            (uint)cursor.Length > raw.Length - cursor.Start || (uint)cursor.Caret > raw.Length)
            throw new ArgumentException("query.invalid_position");
        if (scope == ExecutionScope.Smart)
            scope = cursor.Length == 0 ? ExecutionScope.Document : ExecutionScope.Selection;

        string sql = scope switch
        {
            ExecutionScope.Document => raw,
            ExecutionScope.Selection => raw.Substring(cursor.Start, cursor.Length),
            ExecutionScope.Current => raw[Analysis.CurrentStatement(raw, lease.Requested.DriverId,
                observedMode, cursor.Caret)],
            _ => throw new ArgumentOutOfRangeException(nameof(scope))
        };
        if (string.IsNullOrWhiteSpace(sql)) throw new ArgumentException("query.empty_scope");
        // A UTF-16 selection can split a surrogate pair. Never transmit replacement text.
        try { _ = Strict.GetByteCount(sql); }
        catch (EncoderFallbackException) { throw new ArgumentException("query.invalid_unicode"); }
        ct.ThrowIfCancellationRequested();
        return new(lease, cursor, sql, ct);
    }

    internal QueryExecution? Begin(TabWorkspace workspace, EditorPosition current)
    {
        if (Interlocked.Exchange(ref consumed, 1) != 0 || cancellation.IsCancellationRequested || current != position ||
            workspace.Active != lease.Tab || lease.Tab.Lease != lease ||
            lease.Phase != LeasePhase.Connected) return null;
        return workspace.BeginExecution(lease.Tab, sql);
    }
}

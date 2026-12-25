using System.Collections.Generic;
using System.Collections.ObjectModel;
using System.IO;
using Sqarvo.Infrastructure.Sql;
using Sqarvo.Infrastructure.Metadata;

namespace Sqarvo.Desktop.Inspection;

/// <summary>Immutable, independent of a reader or a live view. Only Display goes to the editor.</summary>
internal sealed record DefinitionSnapshot(MetadataDdl Source, string? Formatted)
{
    internal string Display => Formatted ?? Source.Raw;
    public override string ToString() => nameof(DefinitionSnapshot);

    internal static DefinitionSnapshot Create(MetadataDdl source, string driver)
    {
        try { return new(source, Analysis.FormatDdl(source.Raw, driver, null)); }
        catch (Exception e) when (e is DllNotFoundException or BadImageFormatException or
            EntryPointNotFoundException or NotSupportedException)
        {
            return new(source, null);
        }
    }
}

/// <summary>One browsing session. All transitions run on the caller's UI context.</summary>
internal sealed class InspectionSession(MetadataReader reader, string driver) : IDisposable
{
    // Match the browser's object budget and also bound sparse pages and retained text.
    private const int MaxChildren = 10_000, MaxPages = 1_000, MaxTokenLength = 4096, MaxCharacters = 4_000_000;
    private MetadataObject? current;
    private bool currentDdl;
    private bool visible;
    private bool disposed;
    private bool lost;
    private CancellationTokenSource? active;
    private readonly HashSet<string> cursors = new(StringComparer.Ordinal);
    // All nodes belong to the same validated parent. Do not retain repeated namespace strings.
    private readonly HashSet<(MetadataKind Kind, string Name)> seen = [];
    private string next = "";
    private ulong? expectedChildren;
    private int characters;
    private bool restart;

    internal sealed class ReadState
    {
        internal bool Loading { get; private set; }
        internal string? Status { get; private set; }
        internal string? Code { get; private set; }
        internal bool Unsupported => Status is "data_page.err_kind_unsupported_head" or "data_page.err_unsupported_head";
        internal bool CanRetry => !Loading && !Unsupported && Status != null;

        internal void Begin(string status)
        {
            Loading = true;
            Status = status;
            Code = null;
        }

        internal void Finish(string? status = null, string? code = null)
        {
            Loading = false;
            Status = status;
            Code = code;
        }
    }

    internal MetadataObject? Target { get; private set; }
    internal bool Preview { get; private set; }
    internal bool CanRestore => Preview && current != null;
    internal bool Ddl { get; private set; }
    internal bool IsCatalog => !lost && Target is { Kind: MetadataKind.Catalog or MetadataKind.Schema } scope &&
        scope.SessionId == reader.CatalogRoot.SessionId;
    internal bool HasColumns => Target?.Kind is MetadataKind.Table or MetadataKind.View or MetadataKind.MaterializedView;
    internal bool CanRead => !lost && Target?.SessionId == reader.CatalogRoot.SessionId && (HasColumns || Ddl);
    internal bool ShowingInfo => active != null && !Ddl;
    internal MetadataColumns? Columns { get; private set; }
    internal DefinitionSnapshot? Definition { get; private set; }
    internal ReadState Page { get; } = new();
    internal ReadState Key { get; } = new();
    internal ReadState Children { get; } = new();
    internal string? Status => Page.Status;
    internal string? ErrorCode => Page.Code;
    internal Dictionary<string, int>? Positions { get; private set; }
    internal string[]? KeyNames { get; private set; }
    internal ChildNames Indexes { get; private set; } = new();
    internal ChildNames Triggers { get; private set; } = new();
    internal bool ChildrenRead { get; private set; }
    internal bool Complete { get; private set; }
    internal bool HasMore => next.Length != 0 && (Children.Loading || Children.Status == null);
    internal event Action? Changed;
    internal event Action? SessionLost;

    internal Task SelectAsync(MetadataObject? target, bool preview = false)
    {
        if (disposed) return Task.CompletedTask;
        if (target?.Name.Length == 0) target = null;
        preview &= target != null;
        if (Target == target && preview == Preview) return Task.CompletedTask;
        var ddlOnly = target?.Kind is MetadataKind.Trigger or MetadataKind.Function or MetadataKind.Procedure;
        if (!preview)
        {
            if (current != target) currentDdl = ddlOnly;
            current = target;
        }
        Target = target;
        Preview = preview;
        Ddl = preview ? ddlOnly : currentDdl;
        return ReloadAsync();
    }

    internal Task RestoreAsync() => CanRestore ? SelectAsync(current) : Task.CompletedTask;

    internal Task SetVisibleAsync(bool value)
    {
        if (disposed || visible == value) return Task.CompletedTask;
        visible = value;
        return ReloadAsync();
    }

    internal Task SetPageAsync(bool ddl)
    {
        if (disposed || !HasColumns || Ddl == ddl || lost) return Task.CompletedTask;
        Ddl = ddl;
        if (!Preview) currentDdl = ddl;
        return ReloadAsync();
    }

    private void ResetPaging(bool discardRows = false)
    {
        if (discardRows)
        {
            if (Indexes.Count != 0) Indexes.Clear();
            if (Triggers.Count != 0) Triggers.Clear();
            ChildrenRead = false;
        }
        seen.Clear();
        cursors.Clear();
        characters = 0;
        next = "";
        expectedChildren = null;
        Complete = restart = false;
    }

    private void Reset(bool keepSnapshot = false)
    {
        var previous = active;
        active = null;
        previous?.Cancel();
        previous?.Dispose();
        if (!keepSnapshot)
        {
            Columns = null;
            Positions = null;
            KeyNames = null;
        }
        Definition = null;
        Page.Finish();
        Key.Finish();
        Children.Finish();
        ResetPaging(discardRows: !keepSnapshot);
    }

    // Only the explicit refresh command may reuse the current info snapshot. Every target,
    // visibility or page transition starts empty, even when returning to the same object.
    internal Task RefreshAsync() => ReloadAsync(keepSnapshot: ShowingInfo);

    private Task ReloadAsync(bool keepSnapshot = false)
    {
        if (disposed) return Task.CompletedTask;
        Reset(keepSnapshot);
        if (!visible || Target is not { } target || !CanRead)
        {
            if (visible && Target != null)
            {
                if (lost) Page.Finish("data_page.err_session_lost_head", "session.not_found");
                else if (Target.SessionId != reader.CatalogRoot.SessionId) Page.Finish("inspector.state_no_session_head");
                else if (Target.Kind == MetadataKind.Column) Page.Finish("inspector.state_column_needs_table_head");
            }
            Changed?.Invoke();
            return Task.CompletedTask;
        }

        // Each generation owns all reads, including user-requested continuations and retries.
        active = new();
        var token = active.Token;
        if (Ddl)
        {
            Page.Begin("data_page.ddl_loading_title");
            Changed?.Invoke();
            return ReadAsync(Page, token, async () =>
            {
                var source = await reader.GetDdlAsync(target, token).ConfigureAwait(false);
                token.ThrowIfCancellationRequested();
                return string.IsNullOrWhiteSpace(source.Raw) ? null : DefinitionSnapshot.Create(source, driver);
            }, snapshot =>
            {
                Definition = snapshot;
                if (snapshot == null) Page.Finish("data_page.ddl_empty_title");
            });
        }
        Page.Begin("inspector.info_loading");
        bool table = target.Kind == MetadataKind.Table;
        if (table)
        {
            Key.Begin("inspector.info_loading");
            Children.Begin("inspector.loading_children");
        }
        Changed?.Invoke();
        var columns = ReadColumns(target, token, Columns);
        return table ? Task.WhenAll(columns, ReadKey(target, token), ReadChildren(target, token)) : columns;
    }

    internal Task RetryColumnsAsync()
    {
        if (!ShowingInfo || !Page.CanRetry) return Task.CompletedTask;
        Page.Begin("inspector.info_loading");
        var task = ReadColumns(Target!, active!.Token);
        Changed?.Invoke();
        return task;
    }

    internal Task RetryKeyAsync()
    {
        if (!ShowingInfo || !Key.CanRetry) return Task.CompletedTask;
        Key.Begin("inspector.info_loading");
        var task = ReadKey(Target!, active!.Token);
        Changed?.Invoke();
        return task;
    }

    internal Task ContinueChildrenAsync(bool retry)
    {
        if (!ShowingInfo || Children.Loading || !(retry ? Children.CanRetry : HasMore)) return Task.CompletedTask;
        Children.Begin("inspector.loading_children");
        var task = ReadChildren(Target!, active!.Token);
        Changed?.Invoke();
        return task;
    }

    private Task ReadColumns(MetadataObject target, CancellationToken token, MetadataColumns? previous = null) =>
        ReadAsync(Page, token, async () =>
        {
            var result = await reader.GetColumnsAsync(target, token).ConfigureAwait(false);
            // Preserve row identity on an unchanged refresh. Compare off the dispatcher.
            return previous?.Target == target && previous.Columns.SequenceEqual(result.Columns) ? previous : result;
        }, result => Columns = result);

    private Task ReadKey(MetadataObject target, CancellationToken token)
    {
        var previous = Positions;
        var previousLabels = KeyNames;
        return ReadAsync(Key, token, async () =>
        {
            var names = await reader.GetPrimaryKeyAsync(target, token).ConfigureAwait(false);
            if (previous != null && previousLabels != null && previous.Count == names.Length &&
                Enumerable.Range(0, names.Length).All(i =>
                    previous.TryGetValue(names[i], out int position) && position == i + 1))
                return (previous, previousLabels);
            var positions = new Dictionary<string, int>(names.Length, StringComparer.Ordinal);
            var labels = new string[names.Length];
            for (int i = 0; i < names.Length; i++)
            {
                positions.Add(names[i], i + 1);
                labels[i] = $"{names[i]}（{i + 1}）";
            }
            return (positions, labels);
        }, result => (Positions, KeyNames) = result);
    }

    private Task ReadChildren(MetadataObject target, CancellationToken token)
    {
        string cursor = restart ? "" : next;
        var query = new NodeQuery(target, PageToken: cursor, Kinds: [MetadataKind.Index, MetadataKind.Trigger]);
        return ReadAsync(Children, token, () => reader.ListNodesAsync(query, token),
            page => Append(page, cursor.Length == 0));
    }

    private void Append(MetadataPage page, bool first)
    {
        // Validate the entire page before touching either group. A failed restart retains old rows.
        string after = page.NextPageToken;
        if (page.Parent != Target || page.SessionId != reader.CatalogRoot.SessionId ||
            (after.Length != 0 && (after.Length > MaxTokenLength || string.IsNullOrWhiteSpace(after) ||
                after.Contains('\0') || (!first && cursors.Contains(after)))))
            throw new InvalidDataException();
        var unique = new HashSet<(MetadataKind, string)>();
        foreach (var node in page.Nodes)
        {
            var identity = (node.Reference.Kind, node.Reference.Name);
            if ((!first && seen.Contains(identity)) || !unique.Add(identity))
                throw new InvalidDataException();
        }

        var total = first ? page.TotalSize : expectedChildren ?? page.TotalSize;
        ulong received = (ulong)((first ? 0 : seen.Count) + page.Nodes.Length);
        if (total is ulong expected && (received > expected ||
            (page.TotalSize.HasValue && expected != page.TotalSize) ||
            (after.Length == 0 && !page.Truncated && received != expected)))
            throw new InvalidDataException();

        if (first) ResetPaging();
        expectedChildren = total;
        ChildrenRead = true;
        var indexPage = new List<(string Name, string Label)>();
        var triggerPage = new List<(string Name, string Label)>();
        bool limited = false;
        foreach (var node in page.Nodes)
        {
            string label = string.IsNullOrWhiteSpace(node.DisplayName) ? node.Reference.Name : node.DisplayName;
            characters += label.Length + node.Reference.Name.Length;
            if (seen.Count == MaxChildren || characters > MaxCharacters)
            {
                limited = true;
                break;
            }
            seen.Add((node.Reference.Kind, node.Reference.Name));
            (node.Reference.Kind == MetadataKind.Index ? indexPage : triggerPage).Add((node.Reference.Name, label));
        }
        Indexes = Indexes.Apply(indexPage, first);
        Triggers = Triggers.Apply(triggerPage, first);
        Complete = !limited && after.Length == 0 && !page.Truncated;
        next = limited || seen.Count >= MaxChildren || cursors.Count >= MaxPages - 1 ? "" : after;
        if (next.Length != 0) cursors.Add(next);
    }

    // One validated parent and kind per collection. Keep exact reference names separate
    // from display labels, which can change or coincide for distinct children.
    internal sealed class ChildNames : ReadOnlyObservableCollection<string>
    {
        private readonly List<string> names = [];

        internal ChildNames() : base(new ObservableCollection<string>()) { }

        internal void Clear()
        {
            names.Clear();
            Items.Clear();
        }

        internal int ConfirmedIndex(ChildNames previous, int index) =>
            index >= 0 && index < previous.names.Count ? names.IndexOf(previous.names[index]) : -1;

        internal ChildNames Apply(List<(string Name, string Label)> page, bool first)
        {
            // Trim a matching prefix in place, but never send more than a page of removal
            // notifications to WPF. For a larger tail or a changed page, rebind by identity.
            if (first && Count - page.Count <= page.Count && page.SequenceEqual(names.Zip(this).Take(page.Count)))
            {
                while (Count > page.Count)
                {
                    names.RemoveAt(Count - 1);
                    Items.RemoveAt(Count - 1);
                }
                return this;
            }
            ChildNames rows = first ? new() : this;
            foreach (var (name, label) in page)
            {
                rows.names.Add(name);
                rows.Items.Add(label);
            }
            return rows;
        }
    }

    // Browser and inspector share a physical session. A terminal error from either
    // side invalidates all pages, including reads still awaiting UI dispatch.
    internal bool InvalidateSession()
    {
        if (disposed || lost) return false;
        lost = true;
        Reset();
        if (Target != null) Page.Finish("data_page.err_session_lost_head", "session.not_found");
        Changed?.Invoke();
        return true;
    }

    private async Task ReadAsync<T>(ReadState state, CancellationToken token, Func<Task<T>> read, Action<T> apply)
    {
        try
        {
            var result = await Task.Run(read, token);
            if (token.IsCancellationRequested) return;
            state.Finish();
            apply(result);
        }
        catch (MetadataException e) when (e.Code == "session.not_found")
        {
            // The physical session belongs to the browser, even if a different object is selected.
            if (InvalidateSession()) SessionLost?.Invoke();
            return;
        }
        catch (Exception error)
        {
            if (token.IsCancellationRequested) return;
            var rpc = error as MetadataException;
            bool continuing = state == Children && !restart && next.Length != 0;
            if (state == Page) Columns = null;
            if (state == Key)
            {
                KeyNames = null;
                Positions = null;
            }
            if (state == Children)
            {
                // The reader exposes snapshot/token failures as transport statuses or config.invalid.
                restart |= error is InvalidDataException || rpc?.Code is "config.invalid" or "metadata.filter_invalid" ||
                    rpc?.Status is "InvalidArgument" or "FailedPrecondition" or "Aborted" or "OutOfRange";
            }
            state.Finish(error switch
            {
                OperationCanceledException => "tabs.results_ph_cancelled_title",
                MetadataException { Code: "metadata.object_not_found" } => "data_page.err_not_found_head",
                MetadataException { Code: "metadata.permission_denied" } => "data_page.err_permission_denied_head",
                MetadataException { Code: "metadata.object_kind_unsupported" } => "data_page.err_kind_unsupported_head",
                MetadataException { Code: "metadata.filter_invalid" } => "data_page.err_filter_invalid_head",
                MetadataException { Code: "config.invalid" } when continuing =>
                    "data_page.err_page_token_invalid_head",
                MetadataException { Code: "capability.unsupported" } or
                    MetadataException { Status: "Unimplemented" } => "data_page.err_unsupported_head",
                MetadataException { Status: "Unavailable" } => "data_page.err_unavailable_head",
                MetadataException { Status: "PermissionDenied" } => "data_page.err_permission_denied_head",
                _ => "data_page.err_other_head"
            }, rpc?.Code);
            // Only a retryable child failure may retain the previously displayed page.
            if (state == Children && state.Unsupported) ResetPaging(discardRows: true);
        }
        Changed?.Invoke();
    }

    public void Dispose()
    {
        disposed = true;
        Changed = null;
        SessionLost = null;
        Reset();
        current = Target = null;
        Ddl = Preview = false;
    }
}

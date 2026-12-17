using System.Reflection;
using Sqarvo.Infrastructure.Metadata;

namespace Sqarvo.Desktop.Inspection;

/// <summary>Immutable, independent of a reader or a live view. Only Display goes to the editor.</summary>
internal sealed record DefinitionSnapshot(MetadataDdl Source, string? Formatted)
{
    internal string Display => Formatted ?? Source.Raw;
    public override string ToString() => nameof(DefinitionSnapshot);

    // Infrastructure currently exposes Analysis only internally. Bind the existing implementation
    // once, with its exact signature. This adapter can go away when FormatDdl is public.
    private static readonly Func<string, string, string?, string?>? Format =
        typeof(MetadataReader).Assembly.GetType("Sqarvo.Infrastructure.Sql.Analysis")?
            .GetMethod("FormatDdl", BindingFlags.Static | BindingFlags.NonPublic | BindingFlags.Public,
                [typeof(string), typeof(string), typeof(string)])?
            .CreateDelegate<Func<string, string, string?, string?>>();

    internal static DefinitionSnapshot Create(MetadataDdl source, string driver)
    {
        try { return new(source, Format?.Invoke(source.Raw, driver, null)); }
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
    private MetadataObject? current;
    private bool currentDdl;
    private bool visible;
    private bool disposed;
    private CancellationTokenSource? active;

    internal MetadataObject? Target { get; private set; }
    internal bool Preview { get; private set; }
    internal bool CanRestore => Preview && current != null;
    internal bool Ddl { get; private set; }
    internal bool HasColumns => Target?.Kind is MetadataKind.Table or MetadataKind.View or MetadataKind.MaterializedView;
    internal bool CanRead => HasColumns || Ddl;
    internal MetadataColumns? Columns { get; private set; }
    internal DefinitionSnapshot? Definition { get; private set; }
    internal string? Status { get; private set; }
    internal event Action? Changed;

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
        return RefreshAsync();
    }

    internal Task RestoreAsync() => CanRestore ? SelectAsync(current) : Task.CompletedTask;

    internal Task SetVisibleAsync(bool value)
    {
        if (disposed || visible == value) return Task.CompletedTask;
        visible = value;
        return RefreshAsync();
    }

    internal Task SetPageAsync(bool ddl)
    {
        if (disposed || !HasColumns || Ddl == ddl) return Task.CompletedTask;
        Ddl = ddl;
        if (!Preview) currentDdl = ddl;
        return RefreshAsync();
    }

    internal async Task RefreshAsync()
    {
        if (disposed) return;
        var previous = active;
        active = null;
        previous?.Cancel();
        Columns = null;
        Definition = null;
        Status = null;
        if (!visible || Target is not { } target || !CanRead || target.SessionId != reader.CatalogRoot.SessionId)
        {
            if (visible && Target != null)
                Status = Target.SessionId != reader.CatalogRoot.SessionId ? "inspector.state_no_session_head" :
                    Target.Kind == MetadataKind.Column ? "inspector.state_column_needs_table_head" : null;
            Changed?.Invoke();
            return;
        }

        // Object equality alone cannot reject an old A after A -> B -> A or refresh.
        using var operation = active = new CancellationTokenSource();
        var token = operation.Token;
        var ddl = Ddl;
        Status = ddl ? "data_page.ddl_loading_title" : "inspector.info_loading";
        Changed?.Invoke();
        MetadataColumns? columns = null;
        DefinitionSnapshot? definition = null;
        string? status = null;
        try
        {
            if (ddl)
            {
                definition = await Task.Run(async () =>
                {
                    var source = await reader.GetDdlAsync(target, token).ConfigureAwait(false);
                    token.ThrowIfCancellationRequested();
                    return string.IsNullOrWhiteSpace(source.Raw) ? null : DefinitionSnapshot.Create(source, driver);
                }, token);
                if (definition == null) status = "data_page.ddl_empty_title";
            }
            else
            {
                columns = await Task.Run(() => reader.GetColumnsAsync(target, token), token);
                if (columns.Columns.IsEmpty) status = "inspector.note_empty_columns";
            }
        }
        catch (OperationCanceledException) { status = "tabs.results_ph_cancelled_title"; }
        catch (MetadataException e)
        {
            status = e.Code switch
            {
                "session.not_found" => "data_page.err_session_lost_head",
                "metadata.object_not_found" => "data_page.err_not_found_head",
                "metadata.permission_denied" => "data_page.err_permission_denied_head",
                "metadata.object_kind_unsupported" => "data_page.err_kind_unsupported_head",
                "capability.unsupported" => "data_page.err_unsupported_head",
                _ when e.Status == "Unavailable" => "data_page.err_unavailable_head",
                _ when e.Status == "PermissionDenied" => "data_page.err_permission_denied_head",
                _ => "data_page.err_other_head"
            };
        }
        catch (Exception) { status = "data_page.err_other_head"; }

        if (active != operation || disposed || Target != target || ddl != Ddl) return;
        active = null;
        Columns = columns;
        Definition = definition;
        Status = status;
        Changed?.Invoke();
    }

    public void Dispose()
    {
        disposed = true;
        Changed = null;
        active?.Cancel();
        active = null;
        current = Target = null;
        Columns = null;
        Definition = null;
    }
}

using System.Collections.Immutable;
using Grpc.Core;
using Sqarvo.Common.V1;
using Sqarvo.Services.V1;

namespace Sqarvo.Infrastructure.Metadata;

/// <summary>Stable failure information without transport details, headers or database messages.</summary>
public sealed class MetadataException : Exception
{
    internal MetadataException(StatusCode status, string? code = null)
        : base(code ?? $"metadata.rpc.{status}")
    {
        Status = status.ToString();
    }

    public string Code => Message;
    public string Status { get; }
}

/// <summary>
/// Share one reader per session. The owner supplies the authenticated invoker, chooses the physical
/// session and cancels outstanding reads on disconnect. No routing or context changes occur here.
/// </summary>
public sealed class MetadataReader
{
    private const int MaxColumns = 65536;
    private readonly MetadataService.MetadataServiceClient client;
    private readonly string sessionId;
    // The server serializes metadata on the session execution lock. Allow eight queued reads.
    private readonly SemaphoreSlim admission = new(9, 9);
    private readonly SemaphoreSlim dispatch = new(1, 1);

    internal MetadataReader(CallInvoker calls, string sessionId)
    {
        ArgumentNullException.ThrowIfNull(calls);
        ArgumentException.ThrowIfNullOrWhiteSpace(sessionId);
        this.sessionId = sessionId;
        client = new(calls);
        CatalogRoot = new(sessionId, "", "", "", MetadataKind.Catalog);
    }

    /// <summary>List databases using this parent. Expand each returned catalog or schema by reference.</summary>
    public MetadataObject CatalogRoot { get; }

    public Task<MetadataPage> ListNodesAsync(NodeQuery query, CancellationToken ct)
    {
        ArgumentNullException.ThrowIfNull(query);
        ArgumentOutOfRangeException.ThrowIfGreaterThan(query.PageSize, 500u);
        var request = new ListNodesRequest
        {
            Parent = query.Parent is null ? new() { SessionId = sessionId } : Reference(query.Parent, listing: true),
            Page = new() { PageSize = query.PageSize, PageToken = query.PageToken },
            Filter = Filter(query),
            IncludeListMetadata = query.IncludeListMetadata,
            RequireNoTransaction = query.RequireNoTransaction
        };
        return ReadAsync(options => client.ListNodesAsync(request, options), response =>
        {
            if (response.Page is not { } page || response.Nodes.Count > (query.PageSize == 0 ? 500 : query.PageSize))
                throw new InvalidDataException("metadata.page");
            var capabilities = response.ListCapabilities;
            var nodes = response.Nodes.Select(node => Node(node, query)).ToImmutableArray();
            return new MetadataPage(sessionId, query.Parent, nodes,
                page.NextPageToken, page.TotalSize == 0 ? null : page.TotalSize, page.Truncated,
                capabilities is null ? null : new(capabilities.TableProperties, capabilities.TableStatistics));
        }, ct);
    }

    public Task<MetadataColumns> GetColumnsAsync(MetadataObject target, CancellationToken ct,
        bool requireNoTransaction = false)
    {
        var request = new GetColumnsRequest { Object = Reference(target), RequireNoTransaction = requireNoTransaction };
        return ReadAsync(options => client.GetColumnsAsync(request, options), response =>
        {
            if (response.Columns.Count > MaxColumns) throw new InvalidDataException("metadata.columns_limit");
            return new MetadataColumns(target, response.Columns.Select(Column).ToImmutableArray());
        }, ct);
    }

    /// <summary>Exact table column names in key order. Only a successful empty response means no key.</summary>
    public Task<ImmutableArray<string>> GetPrimaryKeyAsync(MetadataObject table, CancellationToken ct)
    {
        var request = new GetPrimaryKeyRequest { Object = Reference(table) };
        if (table.Kind != MetadataKind.Table)
            throw new ArgumentException("metadata.reference", nameof(table));
        return ReadAsync(options => client.GetPrimaryKeyAsync(request, options), response =>
        {
            int count = response.Columns.Count;
            if (count > MaxColumns) throw new InvalidDataException("metadata.columns_limit");
            var names = new HashSet<string>(StringComparer.Ordinal);
            var ordered = ImmutableArray.CreateBuilder<string>(count);
            ordered.Count = count;
            // Unique positions in 1..count fill every slot, even for out-of-order replies.
            foreach (var column in response.Columns)
            {
                if (column.Position == 0 || column.Position > count ||
                    string.IsNullOrWhiteSpace(column.Name) || column.Name.Contains('\0') || !names.Add(column.Name))
                    throw new InvalidDataException("metadata.primary_key");
                int index = (int)column.Position - 1;
                if (ordered[index] is not null) throw new InvalidDataException("metadata.primary_key");
                ordered[index] = column.Name;
            }
            return ordered.MoveToImmutable();
        }, ct);
    }

    public Task<MetadataDdl> GetDdlAsync(MetadataObject target, CancellationToken ct)
    {
        var request = new GetDdlRequest { Object = Reference(target) };
        return ReadAsync(options => client.GetDdlAsync(request, options), response =>
        {
            // Legacy responses may omit source. Keep their exact flag without inventing a source.
            if (!Enum.IsDefined(response.Source) ||
                (response.Source == DdlSource.Database && !response.Exact) ||
                (response.Source == DdlSource.Synthesized && (response.Exact ||
                    string.IsNullOrWhiteSpace(response.SourceDetail) ||
                    string.IsNullOrWhiteSpace(response.GeneratorVersion))))
                throw new InvalidDataException("metadata.ddl_source");
            return new MetadataDdl(target, response.Ddl, response.Exact, (MetadataDdlSource)response.Source,
                response.SourceDetail, response.GeneratorVersion);
        }, ct);
    }

    private async Task<TResult> ReadAsync<TResponse, TResult>(
        Func<CallOptions, AsyncUnaryCall<TResponse>> start, Func<TResponse, TResult> convert, CancellationToken ct)
    {
        if (!admission.Wait(0, ct)) throw new MetadataException(StatusCode.ResourceExhausted, "metadata.busy");
        try
        {
            var timeout = TimeSpan.FromSeconds(30);
            var deadline = DateTime.UtcNow.Add(timeout);
            if (!await dispatch.WaitAsync(timeout, ct).ConfigureAwait(false))
                throw new MetadataException(StatusCode.DeadlineExceeded);
            try
            {
                ct.ThrowIfCancellationRequested();
                using var call = start(new(deadline: deadline, cancellationToken: ct));
                var response = await call.ResponseAsync.ConfigureAwait(false);
                ct.ThrowIfCancellationRequested();
                var result = convert(response);
                ct.ThrowIfCancellationRequested();
                return result;
            }
            finally { dispatch.Release(); }
        }
        catch (RpcException error) when (ct.IsCancellationRequested || error.StatusCode == StatusCode.Cancelled)
        {
            throw new OperationCanceledException(ct);
        }
        catch (RpcException error)
        {
            var code = error.Trailers.GetValue("sqarvo-error-code");
            throw new MetadataException(error.StatusCode, code switch
            {
                "transaction.already_active" or "session.not_found" or "capability.unsupported" or
                "config.invalid" or "metadata.object_not_found" or "metadata.object_kind_unsupported" or
                "metadata.filter_invalid" or "metadata.permission_denied" => code,
                _ => null
            });
        }
        finally { admission.Release(); }
    }

    private ObjectRef Reference(MetadataObject target, bool listing = false)
    {
        ArgumentNullException.ThrowIfNull(target);
        if (target.SessionId != sessionId || !Enum.IsDefined(target.Kind) ||
            (string.IsNullOrEmpty(target.Name) && !(listing && target == CatalogRoot)))
            throw new ArgumentException("metadata.reference", nameof(target));
        return new()
        {
            SessionId = sessionId,
            Catalog = target.Catalog,
            Schema = target.Schema,
            Name = target.Name,
            Kind = (ObjectKind)target.Kind
        };
    }

    private static NodeFilter? Filter(NodeQuery query)
    {
        if (query.Name is null && query.Kinds.IsDefaultOrEmpty) return null;
        var filter = new NodeFilter();
        if (query.Name is { } name)
        {
            ArgumentException.ThrowIfNullOrEmpty(name);
            filter.Name = query.ExactName ? new() { Exact = name } : new() { Contains = name };
        }
        if (!query.Kinds.IsDefaultOrEmpty)
        {
            foreach (var kind in query.Kinds)
            {
                if (!Enum.IsDefined(kind) || filter.Kinds.Contains((ObjectKind)kind))
                    throw new ArgumentException("metadata.filter_invalid", nameof(query));
                filter.Kinds.Add((ObjectKind)kind);
            }
        }
        return filter;
    }

    private MetadataNode Node(ObjectNode node, NodeQuery query)
    {
        if (node.Reference is not { } id || id.SessionId != sessionId || id.Name.Length == 0 ||
            !Enum.IsDefined((MetadataKind)id.Kind))
            throw new InvalidDataException("metadata.node_reference");
        if (query.Parent is { Kind: MetadataKind.Table } table &&
            (id.Catalog != table.Catalog || id.Schema != table.Schema ||
                (!query.Kinds.IsDefaultOrEmpty && !query.Kinds.Contains((MetadataKind)id.Kind))))
            throw new InvalidDataException("metadata.node_reference");
        var properties = node.ListMetadata;
        return new(new(sessionId, id.Catalog, id.Schema, id.Name, (MetadataKind)id.Kind),
            node.DisplayName, node.HasChildren, node.Comment, properties is null ? null : new(
                properties.HasRowCount ? properties.RowCount : null, properties.RowCountExact,
                properties.HasSizeBytes ? properties.SizeBytes : null,
                properties.HasCreatedAt ? properties.CreatedAt : null,
                properties.HasModifiedAt ? properties.ModifiedAt : null,
                properties.HasComment ? properties.Comment : null));
    }

    private static MetadataColumn Column(ColumnMeta column)
    {
        var kind = (MetadataDefault)(column.DefaultValue?.Kind ?? ColumnDefaultKind.ColumnDefaultUnspecified);
        return new(column.Name, column.Ordinal, ReadType(column.Type, 0), column.Nullable,
            Enum.IsDefined(kind) ? kind : MetadataDefault.Unknown,
            kind == MetadataDefault.Expression ? column.DefaultValue!.Expression : null,
            column.HasCharacterSet ? column.CharacterSet : null, column.HasCollation ? column.Collation : null);
    }

    private static MetadataType ReadType(ColumnType type, int depth)
    {
        if (type is null || depth > 32) throw new InvalidDataException("metadata.column_type");
        return new(Enum.IsDefined(type.Kind) ? (MetadataTypeKind)type.Kind : MetadataTypeKind.Unknown,
            type.OriginalTypeName, type.HasPrecision ? type.Precision : null, type.HasScale ? type.Scale : null,
            type.HasLength ? type.Length : null, type.HasUnsigned ? type.Unsigned : null,
            type.HasBits ? type.Bits : null, type.HasWithTimeZone ? type.WithTimeZone : null,
            type.ElementType is null ? null : ReadType(type.ElementType, depth + 1));
    }
}

using System.Collections.Immutable;
using Sqarvo.Common.V1;
using Sqarvo.Services.V1;

namespace Sqarvo.Infrastructure.Metadata;

// Use the generated values for round trips without exposing mutable RPC messages.
public enum MetadataKind
{
    Catalog = ObjectKind.Catalog,
    Schema = ObjectKind.Schema,
    Table = ObjectKind.Table,
    View = ObjectKind.View,
    MaterializedView = ObjectKind.MaterializedView,
    Column = ObjectKind.Column,
    Index = ObjectKind.Index,
    Sequence = ObjectKind.Sequence,
    Function = ObjectKind.Function,
    Procedure = ObjectKind.Procedure,
    Trigger = ObjectKind.Trigger,
    Type = ObjectKind.Type,
    Other = ObjectKind.Other
}

/// <summary>Exact service identity. An absent level stays empty even for a named schema node.</summary>
public sealed record MetadataObject(string SessionId, string Catalog, string Schema, string Name, MetadataKind Kind)
{
    public override string ToString() => nameof(MetadataObject);
}

/// <summary>
/// One level, one page. Null parent selects the session root. Reuse the same query with only
/// PageToken changed for continuation. Null Name omits filtering. Name is always literal.
/// Background completion must check local transaction state before dispatch and request the guard.
/// </summary>
public sealed record NodeQuery(MetadataObject? Parent = null, uint PageSize = 100, string PageToken = "",
    string? Name = null, bool ExactName = false, ImmutableArray<MetadataKind> Kinds = default,
    bool IncludeListMetadata = false, bool RequireNoTransaction = false)
{
    public override string ToString() => nameof(NodeQuery);
}

public sealed record MetadataPage(string SessionId, MetadataObject? Parent, ImmutableArray<MetadataNode> Nodes,
    string NextPageToken, ulong? TotalSize, bool Truncated, MetadataCapabilities? Capabilities)
{
    public override string ToString() => nameof(MetadataPage);
}

public sealed record MetadataCapabilities(bool TableProperties, bool TableStatistics);

public sealed record MetadataNode(MetadataObject Reference, string DisplayName, bool HasChildren,
    string Comment, MetadataProperties? ListMetadata)
{
    public override string ToString() => nameof(MetadataNode);
}

public sealed record MetadataProperties(ulong? RowCount, bool RowCountExact, ulong? SizeBytes,
    string? CreatedAt, string? ModifiedAt, string? Comment)
{
    public override string ToString() => nameof(MetadataProperties);
}

public enum MetadataTypeKind
{
    Unknown = ColumnTypeKind.ColumnTypeUnspecified,
    Boolean = ColumnTypeKind.ColumnTypeBoolean,
    Integer = ColumnTypeKind.ColumnTypeInteger,
    Float = ColumnTypeKind.ColumnTypeFloat,
    Decimal = ColumnTypeKind.ColumnTypeDecimal,
    Text = ColumnTypeKind.ColumnTypeText,
    Binary = ColumnTypeKind.ColumnTypeBinary,
    Date = ColumnTypeKind.ColumnTypeDate,
    Time = ColumnTypeKind.ColumnTypeTime,
    DateTime = ColumnTypeKind.ColumnTypeDatetime,
    Timestamp = ColumnTypeKind.ColumnTypeTimestamp,
    Json = ColumnTypeKind.ColumnTypeJson,
    Uuid = ColumnTypeKind.ColumnTypeUuid,
    Array = ColumnTypeKind.ColumnTypeArray,
    Unsupported = ColumnTypeKind.ColumnTypeUnsupported
}

public enum MetadataDefault
{
    Unknown = ColumnDefaultKind.ColumnDefaultUnspecified,
    None = ColumnDefaultKind.ColumnDefaultNone,
    Null = ColumnDefaultKind.ColumnDefaultNull,
    Expression = ColumnDefaultKind.ColumnDefaultExpression
}

public sealed record MetadataType(MetadataTypeKind Kind, string OriginalTypeName, uint? Precision,
    int? Scale, uint? Length, bool? Unsigned, uint? Bits, bool? WithTimeZone, MetadataType? ElementType)
{
    public override string ToString() => nameof(MetadataType);
}

public sealed record MetadataColumn(string Name, uint Ordinal, MetadataType Type, bool Nullable,
    MetadataDefault DefaultKind, string? DefaultExpression, string? CharacterSet, string? Collation)
{
    public override string ToString() => nameof(MetadataColumn);
}

public sealed record MetadataColumns(MetadataObject Target, ImmutableArray<MetadataColumn> Columns);

public enum MetadataDdlSource
{
    Unspecified = DdlSource.Unspecified,
    Database = DdlSource.Database,
    Synthesized = DdlSource.Synthesized
}

/// <summary>Unformatted response text and provenance, detached from the live session.</summary>
public sealed record MetadataDdl(MetadataObject Target, string Raw, bool Exact, MetadataDdlSource Source,
    string SourceDetail, string GeneratorVersion)
{
    public override string ToString() => nameof(MetadataDdl);
}

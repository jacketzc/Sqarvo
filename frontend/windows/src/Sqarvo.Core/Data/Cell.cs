using System.Collections.Immutable;

namespace Sqarvo.Core.Data;

/// <summary>A detached SQL value. Presentation and edit eligibility are separate decisions.</summary>
public sealed record Cell(string OriginalTypeName, bool Truncated, CellData Data)
{
    public override string ToString() => nameof(Cell);
}

/// <summary>Preserve exact database representations, including offsets and fractional precision.</summary>
public abstract record CellData
{
    private CellData() { }
    public sealed override string ToString() => GetType().Name;
    public sealed record Null : CellData;
    public sealed record Boolean(bool Value) : CellData;
    public sealed record Signed(long Value) : CellData;
    public sealed record Unsigned(ulong Value) : CellData;
    public sealed record Floating(double Value) : CellData;
    public sealed record Decimal(string Unscaled, int Scale) : CellData;
    public sealed record Text(string Value) : CellData;
    public sealed record Binary(ImmutableArray<byte> Bytes) : CellData;
    public sealed record Date(int Year, uint Month, uint Day) : CellData;
    public sealed record Time(uint Hour, uint Minute, uint Second, uint Nanosecond) : CellData;
    public sealed record Local(Date DatePart, Time TimePart) : CellData;
    public sealed record Timestamp(long UnixNanos, int OffsetSeconds) : CellData;
    public sealed record Json(string Value) : CellData;
    public sealed record Uuid(string Value) : CellData;
    public sealed record Array(ImmutableArray<Cell> Elements) : CellData;
    public sealed record Unsupported(string Representation) : CellData;
}

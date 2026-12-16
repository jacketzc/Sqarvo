using System.Collections.Immutable;
using System.IO;
using Sqarvo.Common.V1;
using Sqarvo.Core.Data;
using Case = Sqarvo.Common.V1.ColumnValue.ValueOneofCase;

namespace Sqarvo.Infrastructure.Rpc;

internal static class CellReader
{
    // Bound expansion independently of the transport's message limit.
    private const int MaxDepth = 32;
    private const int MaxElements = 65536;

    internal static Cell Read(ColumnValue source)
    {
        int remaining = MaxElements;
        return Convert(source, 0, ref remaining);
    }

    private static Cell Convert(ColumnValue source, int depth, ref int remaining)
    {
        if (depth > MaxDepth || --remaining < 0) throw new InvalidDataException("cell.limit");
        CellData data = (source.Kind, source.ValueCase) switch
        {
            (ValueKind.Null, Case.None) => new CellData.Null(),
            (ValueKind.Bool, Case.BoolValue) => new CellData.Boolean(source.BoolValue),
            (ValueKind.Int64, Case.Int64Value) => new CellData.Signed(source.Int64Value),
            (ValueKind.Uint64, Case.Uint64Value) => new CellData.Unsigned(source.Uint64Value),
            (ValueKind.Float64, Case.Float64Value) => new CellData.Floating(source.Float64Value),
            (ValueKind.Decimal, Case.DecimalValue) =>
                new CellData.Decimal(source.DecimalValue.UnscaledValue, source.DecimalValue.Scale),
            (ValueKind.Text, Case.TextValue) => new CellData.Text(source.TextValue),
            (ValueKind.Bytes, Case.BytesValue) =>
                new CellData.Binary(ImmutableArray.Create(source.BytesValue.Span)),
            (ValueKind.Date, Case.DateValue) => Date(source.DateValue),
            (ValueKind.Time, Case.TimeValue) => Time(source.TimeValue),
            (ValueKind.Datetime, Case.DatetimeValue) =>
                new CellData.Local(Date(source.DatetimeValue), Time(source.DatetimeValue)),
            (ValueKind.Timestamp, Case.TimestampValue) =>
                new CellData.Timestamp(source.TimestampValue.UnixNanos, source.TimestampValue.OffsetSeconds),
            (ValueKind.Json, Case.JsonValue) => new CellData.Json(source.JsonValue),
            (ValueKind.Uuid, Case.UuidValue) => new CellData.Uuid(source.UuidValue),
            (ValueKind.Array, Case.ArrayValue) => ReadArray(source.ArrayValue, depth, ref remaining),
            (ValueKind.Unsupported, Case.UnsupportedValue) => new CellData.Unsupported(source.UnsupportedValue),
            _ => throw new InvalidDataException("cell.kind_mismatch")
        };
        return new(source.OriginalTypeName, source.Truncated, data);
    }

    private static CellData.Array ReadArray(ArrayValue array, int depth, ref int remaining)
    {
        if (array.Elements.Count > remaining) throw new InvalidDataException("cell.limit");
        var items = ImmutableArray.CreateBuilder<Cell>(array.Elements.Count);
        foreach (var item in array.Elements) items.Add(Convert(item, depth + 1, ref remaining));
        return new(items.MoveToImmutable());
    }

    private static CellData.Date Date(DateTimeValue value) => new(value.Year, value.Month, value.Day);

    private static CellData.Time Time(DateTimeValue value) =>
        new(value.Hour, value.Minute, value.Second, value.Nanosecond);
}

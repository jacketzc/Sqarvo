using Google.Protobuf;
using Sqarvo.Common.V1;
using Sqarvo.Core.Data;
using Sqarvo.Infrastructure.Rpc;

internal static class CellChecks
{
    internal static void Run()
    {
        var raw = new ColumnValue { Kind = ValueKind.Array, ArrayValue = new() };
        var items = raw.ArrayValue.Elements;
        items.Add(new ColumnValue { Kind = ValueKind.Null });
        items.Add(new ColumnValue { Kind = ValueKind.Text, TextValue = "" });
        items.Add(new ColumnValue { Kind = ValueKind.Uint64, Uint64Value = ulong.MaxValue });
        items.Add(new ColumnValue { Kind = ValueKind.Decimal, DecimalValue = new()
            { UnscaledValue = "-123456789012345678901234567890", Scale = -8 } });
        items.Add(new ColumnValue { Kind = ValueKind.Bytes, BytesValue = ByteString.CopyFrom(0, 255),
            Truncated = true, OriginalTypeName = "bytea" });
        items.Add(new ColumnValue { Kind = ValueKind.Timestamp, TimestampValue = new()
            { UnixNanos = -1, OffsetSeconds = -12600 } });
        items.Add(new ColumnValue { Kind = ValueKind.Datetime, DatetimeValue = new()
            { Year = 2000, Month = 2, Day = 29, Nanosecond = 999999999 } });
        items.Add(new ColumnValue { Kind = ValueKind.Unsupported, UnsupportedValue = "synthetic" });
        var decoded = ColumnValue.Parser.ParseFrom(raw.ToByteArray());
        var values = ((CellData.Array)CellReader.Read(decoded).Data).Elements;
        decoded.ArrayValue.Elements.Clear();
        if (values[0].Data is not CellData.Null || values[1].Data is not CellData.Text("") ||
            values[2].Data is not CellData.Unsigned(ulong.MaxValue) ||
            values[3].Data is not CellData.Decimal("-123456789012345678901234567890", -8) ||
            values[4] is not { Truncated: true, OriginalTypeName: "bytea", Data: CellData.Binary([0, 255]) } ||
            values[5].Data is not CellData.Timestamp(-1, -12600) ||
            values[6].Data is not CellData.Local(CellData.Date(2000, 2, 29), CellData.Time(0, 0, 0, 999999999)) ||
            values[7].Data is not CellData.Unsupported("synthetic") ||
            values[7].Data.ToString().Contains("synthetic", StringComparison.Ordinal))
            throw new InvalidOperationException("Typed cell mapping");
        Reject(new ColumnValue { Kind = ValueKind.Null, TextValue = "" });
        Reject(new ColumnValue { Kind = ValueKind.Bool, Int64Value = 1 });
        Reject(new ColumnValue());
        for (int i = 0; i < 33; i++)
            raw = new ColumnValue { Kind = ValueKind.Array, ArrayValue = new() { Elements = { raw } } };
        Reject(raw);
        Console.WriteLine("PASS typed cells, immutable snapshots, malformed values and nesting limit");
    }

    private static void Reject(ColumnValue value)
    {
        try { CellReader.Read(value); }
        catch (InvalidDataException) { return; }
        throw new InvalidOperationException("Unexpected cell acceptance");
    }
}

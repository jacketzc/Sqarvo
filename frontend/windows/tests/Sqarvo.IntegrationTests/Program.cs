using Google.Protobuf;
using Sqarvo.Services.V1;

foreach (bool guarded in new[] { false, true })
{
    var nodes = new ListNodesRequest { RequireNoTransaction = guarded };
    var columns = new GetColumnsRequest { RequireNoTransaction = guarded };
    if (ListNodesRequest.RequireNoTransactionFieldNumber != 5 ||
        GetColumnsRequest.RequireNoTransactionFieldNumber != 2 ||
        ListNodesRequest.Parser.ParseFrom(nodes.ToByteArray()).RequireNoTransaction != guarded ||
        GetColumnsRequest.Parser.ParseFrom(columns.ToByteArray()).RequireNoTransaction != guarded ||
        (!guarded && (nodes.CalculateSize() != 0 || columns.CalculateSize() != 0)))
        throw new InvalidOperationException("Metadata guard wire compatibility");
}
Console.WriteLine("PASS metadata guards: field numbers, default omission and round trips");

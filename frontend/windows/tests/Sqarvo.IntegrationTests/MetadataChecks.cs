using Google.Protobuf;
using Grpc.Core;
using Sqarvo.Common.V1;
using Sqarvo.Infrastructure.Metadata;
using Sqarvo.Services.V1;

internal static class MetadataChecks
{
    private const string Session = "synthetic-session";
    private static readonly MetadataObject Target = new(Session, "Db", "Sales", " %_表 ", MetadataKind.Table);

    internal static void Run()
    {
        CheckAsync().WaitAsync(TimeSpan.FromSeconds(10)).GetAwaiter().GetResult();
        Console.WriteLine("PASS offline metadata RPC: identity, guards, columns, primary keys, index/trigger paging, raw DDL, errors and cancellation");
    }

    private static async Task CheckAsync()
    {
        // This entry point can run independently of the integration test executable's Main.
        Require(ListNodesRequest.Descriptor.FindFieldByNumber(5)?.Name == "require_no_transaction" &&
            GetColumnsRequest.Descriptor.FindFieldByNumber(2)?.Name == "require_no_transaction" &&
            new ListNodesRequest { RequireNoTransaction = false }.CalculateSize() == 0 &&
            new GetColumnsRequest { RequireNoTransaction = false }.CalculateSize() == 0, "wire_defaults");
        var calls = new OfflineCalls();
        var reader = new MetadataReader(calls, Session);
        var catalog = new ObjectRef { SessionId = Session, Name = "Db", Kind = ObjectKind.Catalog };
        var schema = new ObjectRef { SessionId = Session, Catalog = "Db", Name = "Sales", Kind = ObjectKind.Schema };
        var table = new ObjectRef
        {
            SessionId = Session,
            Catalog = "Db",
            Schema = "Sales",
            Name = " %_表 ",
            Kind = ObjectKind.Table
        };

        calls.Reply = new ListNodesResponse { Page = new() };
        var empty = await reader.ListNodesAsync(new(), default);
        Require(calls.Request is ListNodesRequest
        {
            Parent: { SessionId: Session, Name: "", Schema: "", Catalog: "", Kind: ObjectKind.Unspecified },
            RequireNoTransaction: false, Filter: null, IncludeListMetadata: false
        } && empty.Nodes.IsEmpty && empty.Capabilities is null && empty.TotalSize is null, "root");

        calls.Reply = Page(catalog);
        var databases = await reader.ListNodesAsync(new(reader.CatalogRoot), default);
        Require(calls.Request is ListNodesRequest
        {
            Parent: { SessionId: Session, Name: "", Schema: "", Catalog: "", Kind: ObjectKind.Catalog }
        }, "catalog_root");
        calls.Reply = Page(schema);
        var schemas = await reader.ListNodesAsync(new(databases.Nodes.Single().Reference), default);
        Require(((ListNodesRequest)calls.Request).Parent.Equals(catalog), "catalog");
        var parent = schemas.Nodes.Single().Reference;
        Require(parent == new MetadataObject(Session, "Db", "", "Sales", MetadataKind.Schema), "schema");

        var reply = Page(table);
        reply.Nodes[0].ListMetadata = new() { RowCount = 0, RowCountExact = true, Comment = "" };
        reply.Nodes.Add(new ObjectNode { Reference = table.Clone(), DisplayName = "alias" });
        reply.Nodes[1].Reference.Kind = ObjectKind.MaterializedView;
        reply.Page = new() { NextPageToken = "opaque +/=", Truncated = true, TotalSize = 12 };
        reply.ListCapabilities = new() { TableStatistics = true };
        calls.Reply = reply;
        var query = new NodeQuery(parent, PageSize: 2, Name: "%_", Kinds: [MetadataKind.Table,
            MetadataKind.MaterializedView], IncludeListMetadata: true, RequireNoTransaction: true);
        var first = await reader.ListNodesAsync(query, default);
        var sent = (ListNodesRequest)calls.Request;
        Require(sent.Parent.Equals(schema) && sent.Filter.Name.Contains == "%_" &&
            sent.Filter.Kinds.SequenceEqual([ObjectKind.Table, ObjectKind.MaterializedView]) &&
            sent.Page is { PageSize: 2, PageToken: "" } && sent.IncludeListMetadata &&
            ListNodesRequest.Parser.ParseFrom(sent.ToByteArray()).RequireNoTransaction, "list_request");
        Require(first.Nodes[0] is
        {
            DisplayName: "alias", HasChildren: true, Comment: "node",
            ListMetadata: { RowCount: 0, RowCountExact: true, SizeBytes: null, Comment: "" }
        } &&
            first.Nodes[0].Reference == Target && first.Nodes[1].Reference != Target &&
            first.Capabilities is { TableStatistics: true, TableProperties: false } &&
            first is { Truncated: true, TotalSize: 12, NextPageToken: "opaque +/=" } && calls.Count == 4, "page");
        calls.Reply = new ListNodesResponse { Page = new() };
        await reader.ListNodesAsync(query with { PageToken = first.NextPageToken }, default);
        sent.Page.PageToken = "opaque +/=";
        Require(sent.Equals(calls.Request), "continuation");
        await reader.ListNodesAsync(new(parent, Name: " %_表 ", ExactName: true), default);
        Require(calls.Request is ListNodesRequest { Filter.Name.Exact: " %_表 " }, "literal_exact");
        await CheckTableChildrenAsync(calls, reader, table);
        await CheckPrimaryKeyAsync(calls, reader, table);

        calls.Reply = new GetColumnsResponse
        {
            Columns =
            {
                new ColumnMeta
                {
                    Name = "列", Ordinal = 3, Nullable = true, CharacterSet = "utf8", Collation = "C",
                    Type = new() { Kind = ColumnTypeKind.ColumnTypeArray, OriginalTypeName = "numeric[]",
                        ElementType = new() { Kind = ColumnTypeKind.ColumnTypeDecimal,
                            OriginalTypeName = "numeric(30,0)", Precision = 30, Scale = 0, Unsigned = false } },
                    DefaultValue = new() { Kind = ColumnDefaultKind.ColumnDefaultExpression, Expression = "''" }
                },
                new ColumnMeta { Name = "x", Type = new() { OriginalTypeName = "text" } },
                new ColumnMeta { Name = "y", Type = new(), DefaultValue = new() { Kind = ColumnDefaultKind.ColumnDefaultNone } },
                new ColumnMeta { Name = "z", Type = new(), DefaultValue = new() { Kind = ColumnDefaultKind.ColumnDefaultNull } }
            }
        };
        var columns = await reader.GetColumnsAsync(Target, default);
        Require(calls.Request is GetColumnsRequest { RequireNoTransaction: false } ordinary &&
            ordinary.Object.Equals(table) && columns.Target == Target && columns.Columns[0] is
            {
                Name: "列", Ordinal: 3, Nullable: true, CharacterSet: "utf8", Collation: "C",
                Type:
                {
                    OriginalTypeName: "numeric[]", ElementType:
                    {
                        Kind: MetadataTypeKind.Decimal,
                        Precision: 30, Scale: 0, Unsigned: false, WithTimeZone: null
                    }
                },
                DefaultExpression: "''"
            } && columns.Columns.Select(c => c.DefaultKind).SequenceEqual(
                [MetadataDefault.Expression, MetadataDefault.Unknown, MetadataDefault.None, MetadataDefault.Null]), "columns");
        await reader.GetColumnsAsync(Target, default, requireNoTransaction: true);
        var guarded = (GetColumnsRequest)calls.Request;
        Require(guarded.Object.Equals(table) &&
            GetColumnsRequest.Parser.ParseFrom(guarded.ToByteArray()).RequireNoTransaction, "column_guard");

        const string raw = "  CREATE TABLE \"表\" (\r\n  a TEXT DEFAULT '  ' -- 字\n);  \n";
        var ddl = new GetDdlResponse
        {
            Ddl = raw,
            Source = DdlSource.Synthesized,
            SourceDetail = "partial",
            GeneratorVersion = "test"
        };
        calls.Reply = ddl;
        var snapshot = await reader.GetDdlAsync(Target, default);
        ddl.Ddl = "";
        Require(((GetDdlRequest)calls.Request).Object.Equals(table) && snapshot.Target == Target &&
            snapshot is
            {
                Raw: raw, Exact: false, Source: MetadataDdlSource.Synthesized,
                SourceDetail: "partial", GeneratorVersion: "test"
            } && !snapshot.ToString().Contains(raw), "ddl");
        calls.Reply = new GetDdlResponse
        {
            Ddl = raw,
            Exact = true,
            Source = DdlSource.Database,
            SourceDetail = "sqlite_master.sql"
        };
        var otherSchema = Target with { Schema = "sales" };
        Require((await reader.GetDdlAsync(otherSchema, default)) is
        { Exact: true, Target.Schema: "sales", Source: MetadataDdlSource.Database } &&
            calls.Request is GetDdlRequest { Object.Schema: "sales" } && snapshot.Target != otherSchema, "exact");
        calls.Reply = new GetDdlResponse { Ddl = raw };
        Require((await reader.GetDdlAsync(Target, default)) is
        { Exact: false, Source: MetadataDdlSource.Unspecified }, "legacy_ddl");
        calls.Reply = new GetDdlResponse { Ddl = raw, Source = DdlSource.Database };
        await Reject<InvalidDataException>(() => reader.GetDdlAsync(Target, default));
        calls.Reply = new GetDdlResponse { Ddl = raw, Source = DdlSource.Synthesized, SourceDetail = "partial" };
        await Reject<InvalidDataException>(() => reader.GetDdlAsync(Target, default));

        int before = calls.Count;
        var foreign = Target with { SessionId = "foreign" };
        await Reject<ArgumentException>(() => reader.GetDdlAsync(foreign, default));
        await Reject<ArgumentException>(() => reader.GetColumnsAsync(foreign, default));
        await Reject<ArgumentException>(() => reader.ListNodesAsync(new(foreign), default));
        await Reject<ArgumentException>(() => reader.ListNodesAsync(new(PageSize: 501), default));
        await Reject<ArgumentException>(() => reader.ListNodesAsync(new(Kinds: [MetadataKind.Table, MetadataKind.Table]), default));
        Require(calls.Count == before, "invalid_dispatch");
        calls.Reply = Page(new() { SessionId = "foreign", Name = "t", Kind = ObjectKind.Table });
        await Reject<InvalidDataException>(() => reader.ListNodesAsync(new(), default));

        calls.Reply = new RpcException(new Status(StatusCode.FailedPrecondition, "private detail"),
            new Grpc.Core.Metadata { { "sqarvo-error-code", "transaction.already_active" } });
        var failure = await Reject<MetadataException>(() => reader.GetColumnsAsync(Target, default, true));
        Require(failure is { Code: "transaction.already_active", Status: "FailedPrecondition" } &&
            !failure.ToString().Contains("private detail"),
            "guard_rejection");
        calls.Reply = new RpcException(new Status(StatusCode.Unimplemented, "private detail"),
            new Grpc.Core.Metadata { { "sqarvo-error-code", "capability.unsupported" } });
        var unsupported = await Reject<MetadataException>(() => reader.ListNodesAsync(new(), default));
        Require(unsupported.Code == "capability.unsupported", "unsupported_is_not_empty");
        calls.Reply = new RpcException(new Status(StatusCode.Cancelled, ""));
        await Reject<OperationCanceledException>(() => reader.GetColumnsAsync(Target, default));
        await CheckCancellationAsync(calls, reader);
        Require(calls.Disposed == calls.Count, "call_lifetime");
    }

    private static async Task CheckPrimaryKeyAsync(OfflineCalls calls, MetadataReader reader, ObjectRef table)
    {
        static GetPrimaryKeyResponse Key(params (uint Position, string Name)[] columns)
        {
            var response = new GetPrimaryKeyResponse();
            foreach (var (position, name) in columns)
                response.Columns.Add(new PrimaryKeyColumn { Position = position, Name = name });
            return response;
        }

        var reply = Key((2, "team_id"), (1, "role_id"));
        calls.Reply = reply;
        var key = await reader.GetPrimaryKeyAsync(Target, default);
        reply.Columns.Clear();
        Require(calls.Request is GetPrimaryKeyRequest request &&
            GetPrimaryKeyRequest.Parser.ParseFrom(request.ToByteArray()).Object.Equals(table) &&
            key.SequenceEqual(["role_id", "team_id"]), "primary_key_order");
        var other = Target with { Catalog = "temp", Schema = "" };
        Require((await reader.GetPrimaryKeyAsync(other, default)).IsEmpty &&
            calls.Request is GetPrimaryKeyRequest { Object: { Catalog: "temp", Schema: "" } }, "no_key");
        calls.Reply = Key((1, "ID"), (2, "id"), (3, " 列 "));
        Require((await reader.GetPrimaryKeyAsync(Target, default)).SequenceEqual(["ID", "id", " 列 "]),
            "primary_key_exact_names");
        calls.Reply = Key((2, "  "), (1, "k"));
        Require((await reader.GetPrimaryKeyAsync(Target, default)).SequenceEqual(["k", "  "]),
            "primary_key_whitespace_identifier");

        int before = calls.Count;
        await Reject<ArgumentNullException>(() => reader.GetPrimaryKeyAsync(null!, default));
        foreach (var invalid in new[] { Target with { SessionId = "other" }, Target with { Name = "" },
            Target with { Kind = MetadataKind.View }, Target with { Kind = MetadataKind.Index }, reader.CatalogRoot })
            await Reject<ArgumentException>(() => reader.GetPrimaryKeyAsync(invalid, default));
        await Reject<OperationCanceledException>(() => reader.GetPrimaryKeyAsync(Target, new(true)));
        Require(calls.Count == before, "primary_key_invalid_dispatch");

        var oversized = Key();
        for (uint i = 1; i <= 65537; i++)
            oversized.Columns.Add(new PrimaryKeyColumn { Position = i, Name = $"c{i}" });
        foreach (var malformed in new[] { oversized, Key((0, "x")), Key((uint.MaxValue, "x")),
            Key((1, "x"), (3, "y")), Key((1, "x"), (1, "y")), Key((1, "x"), (2, "x")),
            Key((1, "")), Key((1, "x\0y")) })
        {
            calls.Reply = malformed;
            await Reject<InvalidDataException>(() => reader.GetPrimaryKeyAsync(Target, default));
        }

        calls.Reply = new RpcException(new Status(StatusCode.Unimplemented, "private detail"),
            new Grpc.Core.Metadata { { "sqarvo-error-code", "capability.unsupported" } });
        var failure = await Reject<MetadataException>(() => reader.GetPrimaryKeyAsync(Target, default));
        Require(failure is { Code: "capability.unsupported", Status: "Unimplemented" } &&
            !failure.ToString().Contains("private detail"), "primary_key_failure");
        calls.Reply = new RpcException(new Status(StatusCode.Cancelled, ""));
        await Reject<OperationCanceledException>(() => reader.GetPrimaryKeyAsync(Target, default));

        using var active = new CancellationTokenSource();
        var delayed = new TaskCompletionSource<object>(TaskCreationOptions.RunContinuationsAsynchronously);
        calls.Reply = delayed.Task;
        var pending = reader.GetPrimaryKeyAsync(Target, active.Token);
        active.Cancel();
        Require(calls.Token == active.Token, "primary_key_cancel_forwarded");
        delayed.SetResult(Key((1, "late")));
        await Reject<OperationCanceledException>(() => pending);
        calls.Reply = Key((1, "id"));
        Require((await reader.GetPrimaryKeyAsync(Target, default)).Single() == "id", "primary_key_retry");
    }

    private static async Task CheckTableChildrenAsync(OfflineCalls calls, MetadataReader reader, ObjectRef table)
    {
        var query = new NodeQuery(Target, PageSize: 1, Kinds: [MetadataKind.Index, MetadataKind.Trigger]);
        var child = table.Clone();
        child.Name = "ix_region";
        child.Kind = ObjectKind.Index;
        var reply = Page(child);
        reply.Nodes[0].HasChildren = false;
        reply.Page.NextPageToken = "shared +/=";
        calls.Reply = reply;
        var first = await reader.ListNodesAsync(query, default);
        var sent = (ListNodesRequest)calls.Request;
        Require(sent.Parent.Equals(table) && sent.Page is { PageSize: 1, PageToken: "" } &&
            sent.Filter.Kinds.SequenceEqual([ObjectKind.Index, ObjectKind.Trigger]) &&
            first.Parent == Target && first.NextPageToken == "shared +/=" &&
            first.Nodes.Single().Reference == (Target with { Name = "ix_region", Kind = MetadataKind.Index }),
            "table_children");

        child.Name = "tr_insert";
        child.Kind = ObjectKind.Trigger;
        reply.Page = new() { Truncated = true };
        var second = await reader.ListNodesAsync(query with { PageToken = first.NextPageToken }, default);
        sent.Page.PageToken = first.NextPageToken;
        Require(sent.Equals(calls.Request) && second is { Truncated: true, NextPageToken: "" } &&
            second.Nodes.Single().Reference == (Target with { Name = "tr_insert", Kind = MetadataKind.Trigger }),
            "table_children_continuation");

        child.Catalog = "other";
        await Reject<InvalidDataException>(() => reader.ListNodesAsync(query, default));
        child.Catalog = table.Catalog;
        child.Schema = "sales";
        await Reject<InvalidDataException>(() => reader.ListNodesAsync(query, default));
        child.Schema = table.Schema;
        child.Kind = ObjectKind.Column;
        await Reject<InvalidDataException>(() => reader.ListNodesAsync(query, default));
    }

    private static async Task CheckCancellationAsync(OfflineCalls calls, MetadataReader reader)
    {
        int before = calls.Count;
        using var active = new CancellationTokenSource();
        using var waiting = new CancellationTokenSource();
        var delayed = new TaskCompletionSource<object>(TaskCreationOptions.RunContinuationsAsynchronously);
        calls.Reply = delayed.Task;
        var first = reader.GetDdlAsync(Target, active.Token);
        var queued = Enumerable.Range(0, 8).Select(_ => reader.ListNodesAsync(new(), waiting.Token)).ToArray();
        var busy = await Reject<MetadataException>(() => reader.GetColumnsAsync(Target, default));
        Require(busy.Code == "metadata.busy", "full_queue");
        waiting.Cancel();
        foreach (var read in queued) await Reject<OperationCanceledException>(() => read);
        await Reject<OperationCanceledException>(() => reader.GetColumnsAsync(Target, waiting.Token));
        Require(calls.Count == before + 1 && calls.Token == active.Token, "bounded_dispatch");
        active.Cancel();
        Require(calls.Token.IsCancellationRequested, "cancel_forwarded");
        delayed.SetResult(new GetDdlResponse { Ddl = "late", Exact = true, Source = DdlSource.Database });
        await Reject<OperationCanceledException>(() => first);
        calls.Reply = new ListNodesResponse { Page = new() };
        await reader.ListNodesAsync(new(), default);
        Require(calls.Count == before + 2, "recovery");
    }

    private static ListNodesResponse Page(ObjectRef reference) => new()
    {
        Nodes = { new ObjectNode { Reference = reference, DisplayName = "alias", HasChildren = true, Comment = "node" } },
        Page = new()
    };

    private static async Task<T> Reject<T>(Func<Task> action) where T : Exception
    {
        try { await action(); }
        catch (T error) { return error; }
        throw new InvalidOperationException("Expected " + typeof(T).Name);
    }

    private static void Require(bool condition, string code)
    {
        if (!condition) throw new InvalidOperationException("metadata." + code);
    }

    private sealed class OfflineCalls : CallInvoker
    {
        internal object Request { get; private set; } = null!;
        internal object Reply { get; set; } = null!;
        internal CancellationToken Token { get; private set; }
        internal int Count;
        internal int Disposed;

        public override AsyncUnaryCall<TResponse> AsyncUnaryCall<TRequest, TResponse>(
            Method<TRequest, TResponse> method, string? host, CallOptions options, TRequest request)
        {
            Require(method.ServiceName == "sqarvo.services.v1.MetadataService" &&
                method.Name is "ListNodes" or "GetColumns" or "GetPrimaryKey" or "GetDdl" && options.Deadline.HasValue, "rpc");
            Count++;
            Request = request;
            Token = options.CancellationToken;
            return new(Respond<TResponse>(Reply), Task.FromResult(new Grpc.Core.Metadata()),
                () => Status.DefaultSuccess, () => new(), () => Disposed++);
        }

        private static async Task<T> Respond<T>(object reply) => reply switch
        {
            Exception failure => throw failure,
            Task<object> pending => (T)await pending,
            _ => (T)reply
        };

        public override TResponse BlockingUnaryCall<TRequest, TResponse>(Method<TRequest, TResponse> method,
            string? host, CallOptions options, TRequest request) => throw new NotSupportedException();
        public override AsyncClientStreamingCall<TRequest, TResponse> AsyncClientStreamingCall<TRequest, TResponse>(
            Method<TRequest, TResponse> method, string? host, CallOptions options) => throw new NotSupportedException();
        public override AsyncServerStreamingCall<TResponse> AsyncServerStreamingCall<TRequest, TResponse>(
            Method<TRequest, TResponse> method, string? host, CallOptions options, TRequest request) => throw new NotSupportedException();
        public override AsyncDuplexStreamingCall<TRequest, TResponse> AsyncDuplexStreamingCall<TRequest, TResponse>(
            Method<TRequest, TResponse> method, string? host, CallOptions options) => throw new NotSupportedException();
    }
}

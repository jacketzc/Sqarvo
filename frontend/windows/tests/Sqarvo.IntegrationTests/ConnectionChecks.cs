using Google.Protobuf;
using Grpc.Core;
using Sqarvo.Common.V1;
using Sqarvo.Infrastructure.Connections;
using Sqarvo.Services.V1;
using Sqarvo.Services.V1.Profiles;

internal static class ConnectionChecks
{
    internal static void Run()
    {
        CheckAsync().GetAwaiter().GetResult();
        Console.WriteLine("PASS offline connection RPCs, five drivers, TLS trust and identity, aliases and driver receipts");
    }

    private static void Require(bool valid, string check)
    {
        if (!valid) throw new InvalidOperationException(check);
    }

    private static async Task ExpectAsync(string code, Func<Task> action, StatusCode? status = null)
    {
        try { await action(); }
        catch (ConnectionFailure error)
        {
            Require(error.Code == code && (status == null || error.Status == status) && error.InnerException == null &&
                !error.ToString().Contains(Marker), "safe_error");
            return;
        }
        throw new InvalidOperationException("expected_connection_failure");
    }

    private const string Marker = "synthetic-only-marker";
    private const string Id = "23d6db15-848e-48e0-93f3-6bf5a6e80236";
    private const string Reference = "sqarvo:conn/77fa74e1-99bd-4806-99ba-d4ec37629dba";

    private static async Task CheckAsync()
    {
        foreach (var (driver, port, tls) in new[]
        {
            ("mysql", 3306, TlsMode.Preferred), ("mariadb", 3306, TlsMode.Preferred),
            ("postgresql", 5432, TlsMode.VerifyFull), ("sqlserver", 1433, TlsMode.VerifyFull)
        })
        {
            var wire = new Wire();
            var client = new ConnectionClient(wire);
            var draft = ConnectionDraft.Create(driver) with { Host = "db.example.test", Username = "demo" };
            Require(draft.Port == port && draft.Tls == tls, "driver_defaults");
            await using var edit = client.BeginEdit();
            var report = await edit.TestAsync(draft, Marker, default);
            Require(report.Reachable && wire.Store is { Secret: "", CredentialRef: "" }, "secret_lifetime");
            Require(wire.Methods.SequenceEqual(["StoreCredential", "TestConnection", "DeleteCredential"]),
                "test_releases_temporary_reference");
            await ExpectAsync("credential.required", () => edit.SaveAsync(draft, "", default));
            var saved = await edit.SaveAsync(draft with { Name = "alias" }, Marker, default);
            Require(wire.Methods.SequenceEqual(["StoreCredential", "TestConnection", "DeleteCredential",
                    "StoreCredential", "SaveProfile"]) &&
                wire.Save is { AllowDuplicateTarget: true, HasExpectedRevision: false } &&
                wire.Save.Profile.ProfileId == "" && wire.Save.Profile.FilePath == "" &&
                wire.Save.Profile is { Name: "alias", DisplayName: "alias" } &&
                wire.Test is { Host: "db.example.test", Username: "demo", Database: "", CredentialRef: Reference } &&
                wire.Test.DriverId == driver && wire.Test.Port == port && wire.Test.TlsMode == tls, "server_create");
            var savedParams = wire.Save!.Profile.Params.Clone();
            Require(savedParams.CredentialRef == Replacement, "distinct_store");
            savedParams.CredentialRef = Reference;
            Require(savedParams.Equals(wire.Test), "same_target_test_save");
            await ExpectAsync("connection.closed", () => edit.SaveAsync(draft, Marker, default));
            await using var update = client.BeginEdit(saved);
            int before = wire.Methods.Count;
            foreach (var changed in new[] { draft with { Host = "other.test" }, draft with { Port = 1 },
                draft with { Username = "Demo" }, draft with { DriverId = driver == "mysql" ? "mariadb" : "mysql" } })
                await ExpectAsync("credential.required", () => update.TestAsync(changed, "", default));
            await ExpectAsync("credential.database_changed", () =>
                update.SaveAsync(draft with { Database = "other" }, "", default));
            Require(wire.Methods.Count == before, "target_guard");
            var revised = await update.SaveAsync(saved.Draft with { Name = "renamed" }, "", default);
            Require(wire.Save is { ExpectedRevision: 1, HasExpectedRevision: true } &&
                wire.Save.Profile.ProfileId == Id && wire.Save.Profile.Params.CredentialRef == Replacement &&
                wire.Methods.Count == before + 1 && revised.Revision == 2, "revision_guard");
            var first = await client.ConnectAsync(revised, default);
            var second = await first.ReconnectAsync(default);
            await second.DisconnectAsync(default);
            Require(wire.Connect?.SchemaBinding is
                { ProfileId: Id, ProfileRevision: 2, Purpose: SchemaSessionPurpose.Profile } &&
                wire.Connect.Params.Equals(wire.Save!.Profile.Params) && first.SessionId != second.SessionId &&
                wire.Disconnected.SequenceEqual([first.ConnectionId, second.ConnectionId]), "bound_reconnect");
            await client.DeleteAsync(revised, default);
            Require(wire.Delete is { ProfileId: Id, ExpectedRevision: 2 } &&
                wire.Methods.Skip(before).SequenceEqual(["SaveProfile", "Connect", "Disconnect", "Connect",
                    "Disconnect", "DeleteProfile"]), "profile_delete_keeps_credentials");
        }

        var file = ConnectionDraft.Create("sqlite") with { FilePath = @"C:\synthetic\sample.db", ReadOnly = true };
        var sqlite = new Wire();
        await using (var edit = new ConnectionClient(sqlite).BeginEdit())
        {
            foreach (var invalid in new[] { file with { FilePath = ":memory:" }, file with { FilePath = "" },
                file with { FilePath = "relative.db" }, file with { DriverId = "oracle" } })
                await ExpectAsync("config.invalid", () => edit.TestAsync(invalid, "", default));
            await edit.TestAsync(file, "", default);
            await edit.SaveAsync(file, "", default);
            Require(sqlite.Methods.SequenceEqual(["TestConnection", "SaveProfile"]) &&
                sqlite.Test is { DriverId: "sqlite", Port: 0, Database: "", Username: "", CredentialRef: "",
                    TlsMode: TlsMode.Disabled } && sqlite.Test.Properties["read_only"] == "true" &&
                sqlite.Test.Properties["existing_only"] == "true" &&
                sqlite.Test.Host == file.FilePath && sqlite.Save?.Profile.FilePath == file.FilePath, "sqlite_mapping");
        }
        await using (var memory = new ConnectionClient(sqlite).BeginEdit())
        {
            await memory.TestAsync(file with { FilePath = ":memory:", ReadOnly = false }, "", default);
            Require(!sqlite.Test!.Properties.ContainsKey("existing_only"), "memory_is_not_a_disk_file");
        }

        var server = ConnectionDraft.Create("sqlserver") with { Host = "db.test", Username = "demo" };
        var failure = new Wire();
        await using (var edit = new ConnectionClient(failure).BeginEdit())
        {
            foreach (var invalid in new[] { server with { Port = 0 }, server with { Port = 65536 },
                server with { Tls = TlsMode.Disabled }, server with { Host = "" }, server with { Username = "" },
                server with { DriverId = "postgresql", Tls = TlsMode.Required } })
                await ExpectAsync("config.invalid", () => edit.TestAsync(invalid, Marker, default));
            try { await edit.SaveAsync(server, Marker, new CancellationToken(true)); throw new InvalidOperationException(); }
            catch (OperationCanceledException) { }
            Require(failure.Methods.Count == 0, "invalid_or_cancelled_dispatch");
            failure.Fail("TestConnection", "sqlserver.odbc_missing");
            await ExpectAsync("sqlserver.odbc_missing", () => edit.TestAsync(server, Marker, default));
        }
        Require(failure.Methods.SequenceEqual(["StoreCredential", "TestConnection", "DeleteCredential"]),
            "temporary_only_cleanup");

        foreach (string? receipt in new string?[] { null, "profile.revision_conflict" })
        {
            var wire = new Wire();
            wire.Fail("SaveProfile", receipt);
            await using (var edit = new ConnectionClient(wire).BeginEdit())
            {
                await ExpectAsync(receipt ?? "connection.outcome_unknown", () => edit.SaveAsync(server, Marker, default));
                if (receipt == null)
                    await ExpectAsync("connection.closed", () => edit.SaveAsync(server, Marker, default));
            }
            Require(wire.Methods.SequenceEqual(receipt == null ? ["StoreCredential", "SaveProfile"] :
                new[] { "StoreCredential", "SaveProfile", "DeleteCredential" }), "unknown_save_no_replay");
        }

        var lost = new Wire();
        var rpc = new ConnectionClient(lost);
        await using var create = rpc.BeginEdit();
        var profile = await create.SaveAsync(server, Marker, default);
        var active = await rpc.ConnectAsync(profile, default);
        lost.Fail("Disconnect", null);
        await ExpectAsync("connection.outcome_unknown", () => active.ReconnectAsync(default));
        await ExpectAsync("connection.closed", () => active.ReconnectAsync(default));
        Require(lost.Methods.SequenceEqual(["StoreCredential", "SaveProfile", "Connect", "Disconnect"]),
            "lost_disconnect_no_reconnect");

        await ReadAndReplaceAsync();
        await CancellationAsync(server);
        await TlsScopeAsync();
        await MySqlTrustAsync();
        await DriverFailuresAsync();
        await AliasesAsync();
        await EmptyDisplayNamesAsync();
    }

    private const string Replacement = "sqarvo:conn/02143a03-62d7-4859-a321-49622f0eb0dc";

    private static async Task ReadAndReplaceAsync()
    {
        var wire = new Wire();
        var client = new ConnectionClient(wire);
        var drivers = await client.ListDriversAsync(default);
        Require(drivers.Count == 1 && drivers[0].DriverId == "mysql", "registered_drivers_only");
        var listed = (await client.ListAsync(default)).Single();
        var saved = await client.GetAsync(listed.Id, default);
        wire.Source.Params.Host = "changed.example.test";
        await using var edit = client.BeginEdit(saved);
        await edit.TestAsync(saved.Draft, "", default);
        Require(wire.Test is { Host: "db.test", CredentialRef: Reference }, "immutable_prefill");
        var next = await edit.SaveAsync(saved.Draft with { Database = "other" }, Marker, default);
        Require(wire.Save is { ExpectedRevision: 4 } && wire.Save.Profile.Params is
            { Database: "other", CredentialRef: Replacement, TlsServerName: "tls.test" } &&
            wire.Save.Profile.Params.Properties["connect_timeout_ms"] == "3000" &&
            wire.Save.Profile.HasLastUsed && wire.Save.Profile.DisplayName == "display" && next.Revision == 5 &&
            wire.Methods.SequenceEqual(["ListDrivers", "ListProfiles", "GetProfile", "TestConnection",
                "StoreCredential", "SaveProfile"]), "edit_preserves_profile_metadata");
        wire.Fail("Connect", Marker);
        await ExpectAsync("connection.outcome_unknown", () => client.ConnectAsync(next, default));
        Require(wire.Methods.Count(m => m == "Connect") == 1, "untrusted_trailer_no_replay");
    }

    private static async Task TlsScopeAsync()
    {
        foreach (string driver in new[] { "mysql", "mariadb", "postgresql", "sqlserver" })
        {
            var wire = new Wire();
            var client = new ConnectionClient(wire);
            var source = wire.Source.Params;
            source.DriverId = driver;
            source.Port = (uint)ConnectionDraft.Create(driver).Port;
            if (driver is "mysql" or "mariadb")
            {
                source.Properties["ssl_ca"] = "fixture-ca";
                source.Properties["ssl_cert"] = "fixture-cert";
                source.Properties["ssl_key"] = "fixture-key";
            }
            else
            {
                source.Properties.Clear();
                if (driver == "postgresql") source.Properties["tls_ca_pem"] = "fixture-ca";
            }

            var saved = await client.GetAsync(Id, default);
            var draft = saved.Draft;
            var incompatible = driver == "sqlserver" ? TlsMode.Required : TlsMode.Disabled;
            foreach (var changed in new[] { draft with { Host = "other.test" }, draft with { Port = 1234 },
                draft with { Username = "other" }, draft with { Database = "other" }, draft with { Tls = incompatible } })
            {
                await using var edit = client.BeginEdit(saved);
                string password = changed.Tls == incompatible ? "" : Marker;
                await edit.TestAsync(changed, password, default);
                await edit.SaveAsync(changed, password, default);
                foreach (var parameters in new[] { wire.Test!, wire.Save!.Profile.Params })
                {
                    bool retainTrust = changed.Host == draft.Host && changed.Port == draft.Port &&
                        changed.Tls == draft.Tls;
                    Require(parameters.TlsMode == changed.Tls &&
                        parameters.TlsServerName == (retainTrust ? source.TlsServerName : "") &&
                        !parameters.Properties.ContainsKey("ssl_cert") && !parameters.Properties.ContainsKey("ssl_key"),
                        "tls_identity_scope");
                    foreach (string key in new[] { "ssl_ca", "tls_ca_pem" })
                        Require(parameters.Properties.GetValueOrDefault(key) ==
                            (retainTrust ? source.Properties.GetValueOrDefault(key) : null), "tls_ca_scope");
                    if (driver is "mysql" or "mariadb")
                        Require(parameters.Properties["connect_timeout_ms"] == "3000", "retain_timeout");
                }
                Require(edit.CleanupFailureCode == null, "temporary_test_cleanup");
            }
            await using var keep = client.BeginEdit(saved);
            await keep.TestAsync(draft, "", default);
            await keep.SaveAsync(draft with { Name = "other alias" }, "", default);
            Require(source.Equals(wire.Test) && source.Equals(wire.Save!.Profile.Params), "retain_tls_settings");

            var compatible = driver == "postgresql" ? TlsMode.Unspecified : TlsMode.VerifyCa;
            await using var changeMode = client.BeginEdit(saved);
            await changeMode.SaveAsync(draft with { Tls = compatible }, "", default);
            var expected = source.Clone();
            expected.TlsMode = compatible;
            Require(expected.Equals(wire.Save!.Profile.Params), "retain_compatible_tls_settings");
        }
    }

    private static async Task MySqlTrustAsync()
    {
        foreach (var tls in new[] { TlsMode.Preferred, TlsMode.Required, TlsMode.Unspecified })
        {
            await CheckMySqlTrustAsync(tls);
            var wire = new Wire();
            wire.Source.Params.TlsMode = tls;
            wire.Source.Params.TlsServerName = "";
            wire.Source.Params.Properties["ssl_cert"] = "fixture-cert";
            wire.Source.Params.Properties["ssl_key"] = "fixture-key";
            var client = new ConnectionClient(wire);
            var saved = await client.GetAsync(Id, default);
            await using var edit = client.BeginEdit(saved);
            var changed = saved.Draft with { Host = "other.test" };
            await edit.TestAsync(changed, Marker, default);
            await edit.SaveAsync(changed, Marker, default);
            foreach (var p in new[] { wire.Test!, wire.Save!.Profile.Params })
                Require(p is { Host: "other.test", TlsServerName: "", CredentialRef: Replacement } &&
                    p.TlsMode == tls && p.Properties.Count == 1 && p.Properties["connect_timeout_ms"] == "3000",
                    "mysql_move_without_client_identity");
        }
    }

    private static async Task CheckMySqlTrustAsync(TlsMode tls)
    {
        foreach (var (ca, serverName) in new[] { (true, true), (true, false), (false, true) })
        {
            var wire = new Wire();
            var source = wire.Source.Params;
            source.TlsMode = tls;
            if (ca) source.Properties["ssl_ca"] = "fixture-ca";
            if (!serverName) source.TlsServerName = "";
            var client = new ConnectionClient(wire);
            var saved = await client.GetAsync(Id, default);
            foreach (var changed in new[] { saved.Draft with { Host = "other.test" }, saved.Draft with { Port = 3307 } })
            {
                await using var edit = client.BeginEdit(saved);
                await ExpectAsync("connection.tls_trust_requires_new_profile", () => edit.TestAsync(changed, Marker, default));
                await ExpectAsync("connection.tls_trust_requires_new_profile", () => edit.SaveAsync(changed, Marker, default));
                Require(wire.Methods.SequenceEqual(["GetProfile"]), "reject_before_credential_store");
            }
            foreach (var changed in new[] { saved.Draft with { Database = "other" }, saved.Draft with { Username = "other" } })
            {
                await using var edit = client.BeginEdit(saved);
                await edit.TestAsync(changed, Marker, default);
                await edit.SaveAsync(changed, Marker, default);
                var expected = source.Clone();
                expected.Database = changed.Database;
                expected.Username = changed.Username;
                expected.CredentialRef = Replacement;
                Require(expected.Equals(wire.Test) && expected.Equals(wire.Save!.Profile.Params), "mysql_preserve_trust");
            }
        }
    }

    private static async Task DriverFailuresAsync()
    {
        foreach (var (driver, code, status) in new[]
        {
            ("postgresql", "postgresql.database_not_found", StatusCode.NotFound),
            ("postgresql", "postgresql.permission_denied", StatusCode.PermissionDenied),
            ("postgresql", "postgresql.timeout", StatusCode.DeadlineExceeded),
            ("postgresql", "postgresql.protocol", StatusCode.Unavailable),
            ("mysql", "driver.server_mismatch", StatusCode.FailedPrecondition),
            ("mariadb", "driver.server_mismatch", StatusCode.FailedPrecondition),
            ("mysql", "mariadb.permission_denied", StatusCode.PermissionDenied),
            ("mariadb", "mariadb.permission_denied", StatusCode.PermissionDenied)
        })
        {
            var wire = new Wire();
            wire.Source.Params.DriverId = driver;
            wire.Source.Params.Port = (uint)ConnectionDraft.Create(driver).Port;
            wire.Source.Params.Properties.Clear();
            var client = new ConnectionClient(wire);
            var saved = await client.GetAsync(Id, default);
            await using var edit = client.BeginEdit(saved);
            wire.Fail("TestConnection", code, status);
            await ExpectAsync(code, () => edit.TestAsync(saved.Draft, "", default), status);
            wire.Fail("Connect", code, status);
            await ExpectAsync(code, () => client.ConnectAsync(saved, default), status);
            wire.Fail("Connect", null, status);
            await ExpectAsync("connection.outcome_unknown", () => client.ConnectAsync(saved, default), status);
            Require(wire.Methods.SequenceEqual(["GetProfile", "TestConnection", "Connect", "Connect"]),
                "driver_failure_no_replay");
        }
    }

    private static async Task EmptyDisplayNamesAsync()
    {
        foreach (var display in new[] { "", "   " })
        {
            var wire = new Wire();
            wire.Source.Name = "shared-mcp";
            wire.Source.DisplayName = display;
            var client = new ConnectionClient(wire);
            var saved = new SavedConnection(ConnectionProfile.Parser.ParseFrom(wire.Source.ToByteArray()));
            await using var edit = client.BeginEdit(saved);
            var updated = await edit.SaveAsync(saved.Draft, "", default);
            Require(wire.Save!.Profile is { Name: "shared-mcp", HasDisplayName: true } &&
                wire.Save.Profile.DisplayName == display, "preserve_mcp_name");
            var session = await client.ConnectAsync(updated, default);
            Require(wire.Connect!.DisplayName == "shared-mcp", "connect_mcp_name");
            await session.DisconnectAsync(default);
            await using var clear = client.BeginEdit(updated);
            await clear.SaveAsync(updated.Draft with { Name = "" }, "", default);
            Require(wire.Save.Profile is { Name: "demo@db.test/initial", HasDisplayName: false },
                "explicitly_clear_mcp_alias");
        }
    }

    private static async Task AliasesAsync()
    {
        var wire = new Wire();
        var client = new ConnectionClient(wire);
        var saved = await client.GetAsync(Id, default);
        Require(saved.Draft.Name == "display", "prefill_alias");
        foreach (string alias in new[] { "  new-alias  ", "  " })
        {
            await using var edit = client.BeginEdit(saved);
            saved = await edit.SaveAsync(saved.Draft with { Name = alias }, "", default);
            var profile = wire.Save!.Profile;
            string expected = alias.Trim() == "" ? "demo@db.test/initial" : "new-alias";
            Require(profile.ProfileId == Id && profile.Name == expected && saved.Draft.Name == alias.Trim() &&
                profile.HasDisplayName == (alias.Trim() != "") && profile.DisplayName == alias.Trim(),
                "saved_alias");
            var session = await client.ConnectAsync(saved, default);
            Require(wire.Connect!.DisplayName == expected, "connected_alias");
            var replacement = await session.ReconnectAsync(default);
            Require(wire.Connect.DisplayName == expected, "reconnected_alias");
            await replacement.DisconnectAsync(default);
        }
    }

    private static async Task CancellationAsync(ConnectionDraft draft)
    {
        using var stop = new CancellationTokenSource();
        var wire = new Wire { AfterStore = stop.Cancel };
        await using var edit = new ConnectionClient(wire).BeginEdit();
        try { await edit.SaveAsync(draft, Marker, stop.Token); throw new InvalidOperationException(); }
        catch (OperationCanceledException) { }
        Require(wire.Methods.SequenceEqual(["StoreCredential", "DeleteCredential"]) &&
            wire.Store is { Secret: "" }, "cancel_before_publish");

        using var late = new CancellationTokenSource();
        var racing = new Wire { AfterSave = late.Cancel };
        await using var publish = new ConnectionClient(racing).BeginEdit();
        racing.AfterStore = () =>
        {
            try { _ = publish.SaveAsync(draft, "", default); }
            catch (ConnectionFailure error) when (error.Code == "connection.busy") { return; }
            throw new InvalidOperationException("overlapping_dispatch");
        };
        var committed = await publish.SaveAsync(draft, Marker, late.Token);
        Require(late.IsCancellationRequested && committed.Id == Id &&
            racing.Methods.SequenceEqual(["StoreCredential", "SaveProfile"]), "late_cancel_preserves_receipt");
    }

    // Only the generated unary client can reach this boundary. No channel or local service.
    private sealed class Wire : CallInvoker
    {
        internal List<string> Methods { get; } = [];
        internal List<string> Disconnected { get; } = [];
        internal StoreCredentialRequest? Store;
        internal ConnectionParams? Test;
        internal SaveProfileRequest? Save;
        internal DeleteProfileRequest? Delete;
        internal ConnectRequest? Connect;
        internal Action? AfterStore;
        internal Action? AfterSave;
        internal ConnectionProfile Source { get; } = new()
        {
            Name = "example", ProfileId = Id, Revision = 4, DisplayName = "display",
            LastUsed = "2026-01-01T00:00:00Z", Params = new ConnectionParams
            {
                DriverId = "mysql", Host = "db.test", Port = 3306, Username = "demo", Database = "initial",
                TlsMode = TlsMode.VerifyFull, TlsServerName = "tls.test", CredentialRef = Reference,
                Properties = { ["connect_timeout_ms"] = "3000" }
            }
        };
        private string? fail;
        private string? code;
        private StatusCode status;

        internal void Fail(string method, string? receipt, StatusCode statusCode = StatusCode.Unavailable) =>
            (fail, code, status) = (method, receipt, statusCode);

        public override AsyncUnaryCall<TResponse> AsyncUnaryCall<TRequest, TResponse>(
            Method<TRequest, TResponse> method, string? host, CallOptions options, TRequest request)
        {
            Methods.Add(method.Name);
            Require(options.Deadline.HasValue && options.Headers == null, "bounded_authenticated_transport");
            if (request is StoreCredentialRequest store)
            {
                Require(store.Secret == Marker && store.CredentialRef == "", "only_new_references");
                Store = store;
            }
            else Require(!request.ToString()!.Contains(Marker), "secret_outside_store");

            if (fail == method.Name)
            {
                var trailers = new Metadata();
                if (code != null) trailers.Add("sqarvo-error-code", code);
                var error = new RpcException(new Status(status, Marker), trailers);
                return new(Task.FromException<TResponse>(error), Task.FromResult(new Metadata()),
                    () => error.Status, () => trailers, () => { });
            }

            object response;
            switch (request)
            {
                case Empty when method.Name == "ListDrivers":
                    response = new ListDriversResponse { Drivers =
                        { new DriverInfo { DriverId = "oracle" }, new DriverInfo { DriverId = "mysql" } } };
                    break;
                case Empty when method.Name == "ListProfiles":
                    response = new ListProfilesResponse { Profiles = { Source }, Revision = 37 };
                    break;
                case GetProfileRequest { ProfileId: Id }:
                    response = Source;
                    break;
                case StoreCredentialRequest:
                    AfterStore?.Invoke();
                    response = new StoreCredentialResponse
                    {
                        CredentialRef = Methods.Contains("GetProfile") || Methods.Contains("DeleteCredential")
                            ? Replacement : Reference
                    };
                    break;
                case DeleteCredentialRequest removal when removal.CredentialRef ==
                    (Methods.Contains("GetProfile") ? Replacement : Reference):
                    response = new Empty();
                    break;
                case TestConnectionRequest test:
                    Test = TestConnectionRequest.Parser.ParseFrom(test.ToByteArray()).Params;
                    response = new TestConnectionResponse { Reachable = true };
                    break;
                case SaveProfileRequest save:
                    Save = SaveProfileRequest.Parser.ParseFrom(save.ToByteArray());
                    var saved = save.Profile.Clone();
                    saved.ProfileId = Id;
                    saved.Revision = save.ExpectedRevision + 1;
                    AfterSave?.Invoke();
                    response = saved;
                    break;
                case ConnectRequest connect:
                    Connect = connect.Clone();
                    response = new ConnectResponse { DriverId = connect.Params.DriverId,
                        ConnectionId = Guid.NewGuid().ToString(), SessionId = Guid.NewGuid().ToString() };
                    break;
                case DisconnectRequest disconnect:
                    Disconnected.Add(disconnect.ConnectionId);
                    response = new Empty();
                    break;
                case DeleteProfileRequest delete:
                    Delete = delete.Clone();
                    response = new Empty();
                    break;
                default: throw new InvalidOperationException("unexpected_rpc");
            }
            return new(Task.FromResult((TResponse)response), Task.FromResult(new Metadata()),
                () => Status.DefaultSuccess, () => new Metadata(), () => { });
        }

        public override TResponse BlockingUnaryCall<TRequest, TResponse>(Method<TRequest, TResponse> method,
            string? host, CallOptions options, TRequest request) => throw new NotSupportedException();
        public override AsyncServerStreamingCall<TResponse> AsyncServerStreamingCall<TRequest, TResponse>(
            Method<TRequest, TResponse> method, string? host, CallOptions options, TRequest request) =>
            throw new NotSupportedException();
        public override AsyncClientStreamingCall<TRequest, TResponse> AsyncClientStreamingCall<TRequest, TResponse>(
            Method<TRequest, TResponse> method, string? host, CallOptions options) => throw new NotSupportedException();
        public override AsyncDuplexStreamingCall<TRequest, TResponse> AsyncDuplexStreamingCall<TRequest, TResponse>(
            Method<TRequest, TResponse> method, string? host, CallOptions options) => throw new NotSupportedException();
    }
}

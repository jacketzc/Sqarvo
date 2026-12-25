using Grpc.Core;
using Sqarvo.Common.V1;
using Sqarvo.Services.V1;
using Sqarvo.Services.V1.Profiles;

namespace Sqarvo.Infrastructure.Connections;

/// <summary>Only stable codes cross this boundary. Never attach RPC detail, trailers or inner exceptions.</summary>
internal sealed class ConnectionFailure(string code, StatusCode? status = null) : Exception(code)
{
    internal string Code => Message;
    internal StatusCode? Status => status;

    internal static string? Receipt(string? code) => code switch
    {
        "profile.not_found" or "profile.revision_conflict" or "profile.ambiguous_name" or "profile.locked" or
        "profile.invalid" or "config.invalid" or "credential.not_found" or "credential.unavailable" or
        "session.not_found" or "driver.not_found" or "driver.server_mismatch" or "capability.unsupported" or
        "schema.stale" or "transport.timeout" or "connection.busy" or "sqlite.file_changed" or
        "sqlite.invalid_file" or "sqlite.identity_unavailable" or "sqlite.open_failed" or
        "mariadb.auth_failed" or "mariadb.permission_denied" or
        "mariadb.connect_timeout" or "mariadb.connection_failed" or "mariadb.unknown_database" or
        "postgresql.authentication" or "postgresql.connection" or "postgresql.database_not_found" or
        "postgresql.permission_denied" or "postgresql.timeout" or "postgresql.protocol" or
        "sqlserver.odbc_missing" or "sqlserver.login_failed" or "sqlserver.tls_failed" or "sqlserver.connection_failed"
            => code,
        _ => null
    };
}

/// <summary>Pass Companion.Calls, as for QueryRun. Each operation dispatches at most once.</summary>
internal sealed class ConnectionClient(CallInvoker calls)
{
    private readonly ConnectionService.ConnectionServiceClient sessions = new(calls);
    private readonly ConnectionProfileService.ConnectionProfileServiceClient profiles = new(calls);
    private readonly CredentialService.CredentialServiceClient credentials = new(calls);

    internal ConnectionEdit BeginEdit(SavedConnection? original = null) => new(this, original);

    internal async Task<IReadOnlyList<DriverInfo>> ListDriversAsync(CancellationToken ct)
    {
        var system = new SystemService.SystemServiceClient(calls);
        var reply = await SendAsync(o => system.ListDriversAsync(new Empty(), o), ct).ConfigureAwait(false);
        return reply.Drivers.Where(d => d.DriverId is "sqlite" or "mysql" or "mariadb" or "postgresql" or "sqlserver")
            .ToArray();
    }

    internal async Task<IReadOnlyList<SavedConnection>> ListAsync(CancellationToken ct)
    {
        var reply = await SendAsync(o => profiles.ListProfilesAsync(new Empty(), o), ct).ConfigureAwait(false);
        return reply.Profiles.Select(p => new SavedConnection(p)).ToArray();
    }

    internal async Task<SavedConnection> GetAsync(string id, CancellationToken ct)
    {
        if (!SavedConnection.ValidId(id)) throw new ConnectionFailure("profile.invalid");
        var reply = await SendAsync(o => profiles.GetProfileAsync(new GetProfileRequest { ProfileId = id }, o), ct)
            .ConfigureAwait(false);
        if (reply.ProfileId != id) throw new ConnectionFailure("profile.invalid");
        return new SavedConnection(reply);
    }

    internal Task DeleteAsync(SavedConnection saved, CancellationToken ct) =>
        SendAsync(o => profiles.DeleteProfileAsync(new DeleteProfileRequest
        {
            ProfileId = saved.Id, ExpectedRevision = saved.Revision
        }, o), ct, mutation: true);

    internal Task<StoreCredentialResponse> StoreAsync(StoreCredentialRequest request, CancellationToken ct) =>
        SendAsync(o => credentials.StoreCredentialAsync(request, o), ct, mutation: true);

    internal Task RemoveTemporaryAsync(string reference) =>
        SendAsync(o => credentials.DeleteCredentialAsync(new DeleteCredentialRequest { CredentialRef = reference }, o),
            CancellationToken.None, mutation: true);

    internal Task<TestConnectionResponse> TestAsync(ConnectionParams parameters, CancellationToken ct) =>
        SendAsync(o => sessions.TestConnectionAsync(new TestConnectionRequest { Params = parameters }, o),
            ct, seconds: 30);

    internal Task<ConnectionProfile> SaveAsync(ConnectionProfile profile, CancellationToken ct)
    {
        var request = new SaveProfileRequest { Profile = profile, AllowDuplicateTarget = true };
        if (profile.ProfileId != "") request.ExpectedRevision = profile.Revision;
        return SendAsync(o => profiles.SaveProfileAsync(request, o), ct, mutation: true);
    }

    internal async Task<ConnectionSession> ConnectAsync(SavedConnection saved, CancellationToken ct)
    {
        saved.Draft.Validate();
        if (saved.Draft.DriverId != "sqlite" && !saved.HasCredential)
            throw new ConnectionFailure("credential.required");
        var profile = saved.Snapshot();
        var request = new ConnectRequest
        {
            Params = profile.Params,
            DisplayName = string.IsNullOrWhiteSpace(profile.DisplayName) ? profile.Name : profile.DisplayName,
            SchemaBinding = new SchemaSessionBinding
            {
                ProfileId = saved.Id, ProfileRevision = saved.Revision, Purpose = SchemaSessionPurpose.Profile
            }
        };
        var reply = await SendAsync(o => sessions.ConnectAsync(request, o), ct, mutation: true, seconds: 30)
            .ConfigureAwait(false);
        if (string.IsNullOrWhiteSpace(reply.SessionId) || string.IsNullOrWhiteSpace(reply.ConnectionId) ||
            reply.DriverId != profile.Params.DriverId)
            throw new ConnectionFailure("connection.outcome_unknown");
        return new ConnectionSession(this, saved, reply);
    }

    internal Task DisconnectAsync(string connectionId, CancellationToken ct) =>
        SendAsync(o => sessions.DisconnectAsync(new DisconnectRequest { ConnectionId = connectionId }, o),
            ct, mutation: true);

    private static async Task<T> SendAsync<T>(Func<CallOptions, AsyncUnaryCall<T>> send, CancellationToken ct,
        bool mutation = false, int seconds = 5)
    {
        ct.ThrowIfCancellationRequested();
        try
        {
            using var call = send(new CallOptions(deadline: DateTime.UtcNow.AddSeconds(seconds), cancellationToken: ct));
            // A receipt wins over a racing cancellation, especially for Save and Connect.
            return await call.ResponseAsync.ConfigureAwait(false);
        }
        catch (Exception error)
        {
            var rpc = error as RpcException;
            if (rpc != null && ConnectionFailure.Receipt(rpc.Trailers.GetValue("sqarvo-error-code")) is { } code)
                throw new ConnectionFailure(code, rpc.StatusCode);
            if (mutation) throw new ConnectionFailure("connection.outcome_unknown", rpc?.StatusCode);
            if (ct.IsCancellationRequested) throw new OperationCanceledException(ct);
            throw new ConnectionFailure(rpc?.StatusCode == StatusCode.DeadlineExceeded ?
                "transport.timeout" : "connection.failed", rpc?.StatusCode);
        }
    }
}

/// <summary>Drain queries before retiring this session. Reconnect never executes a statement.</summary>
internal sealed class ConnectionSession(ConnectionClient client, SavedConnection saved, ConnectResponse reply)
{
    private int retired;
    internal string ConnectionId { get; } = reply.ConnectionId;
    internal string SessionId { get; } = reply.SessionId;
    internal IReadOnlyList<string> Capabilities { get; } = reply.Capabilities.ToArray();

    internal async Task DisconnectAsync(CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        if (Interlocked.Exchange(ref retired, 1) != 0) throw new ConnectionFailure("connection.closed");
        try { await client.DisconnectAsync(ConnectionId, ct).ConfigureAwait(false); }
        catch (ConnectionFailure error) when (error.Code == "session.not_found") { }
        catch (OperationCanceledException)
        {
            // Only pre-dispatch cancellation reaches here. A lost receipt permanently retires the handle.
            Volatile.Write(ref retired, 0);
            throw;
        }
    }

    internal async Task<ConnectionSession> ReconnectAsync(CancellationToken ct)
    {
        await DisconnectAsync(ct).ConfigureAwait(false);
        return await client.ConnectAsync(saved, ct).ConfigureAwait(false);
    }
}

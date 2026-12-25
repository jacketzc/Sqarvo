using Sqarvo.Infrastructure.Connections;
using Sqarvo.Infrastructure.Metadata;
using Sqarvo.Services.V1;

namespace Sqarvo.Infrastructure.Rpc;

public sealed record DriverChoice(string Id, string Name);

/// <summary>Non-secret editable fields only. Credential reuse remains a service decision.</summary>
public sealed record ProfileFields(string Driver, string Alias, string Path, bool ReadOnly,
    string Host, int Port, string Username, string Database, string Tls)
{
    public override string ToString() => nameof(ProfileFields);

    internal static ProfileFields From(ConnectionDraft d) =>
        new(d.DriverId, d.Name, d.FilePath, d.ReadOnly, d.Host, d.Port, d.Username, d.Database, d.Tls.ToString());

    public static ProfileFields Defaults(string driver) => From(ConnectionDraft.Create(driver));

    internal ConnectionDraft Draft() => new(Driver, Port, Enum.Parse<TlsMode>(Tls))
    {
        Name = Alias, FilePath = Path, ReadOnly = ReadOnly, Host = Host,
        Username = Username, Database = Database
    };
}

public sealed class ProfileInfo
{
    internal SavedConnection Source { get; }
    internal ProfileInfo(SavedConnection source) => Source = source;
    public string Id => Source.Id;
    public ulong Revision => Source.Revision;
    public ProfileFields Fields => ProfileFields.From(Source.Draft);
    public string Name => string.IsNullOrWhiteSpace(Source.Draft.Name) ? Source.Draft.DefaultName : Source.Draft.Name;
    public bool HasCredential => Source.HasCredential;

    /// <summary>Match only the saved names and the label currently shown in navigation.</summary>
    public bool MatchesName(string term) =>
        Source.StoredName.Contains(term, StringComparison.OrdinalIgnoreCase) ||
        Source.Alias.Contains(term, StringComparison.OrdinalIgnoreCase) ||
        Name.Contains(term, StringComparison.OrdinalIgnoreCase);
}

public sealed class ProfileEditor : IAsyncDisposable
{
    private readonly ConnectionEdit edit;
    internal ProfileEditor(ConnectionEdit edit) => this.edit = edit;
    public string? CleanupError => edit.CleanupFailureCode;

    public async Task<(ulong Millis, string Version)> TestAsync(ProfileFields fields, string password, CancellationToken ct)
    {
        var response = await edit.TestAsync(fields.Draft(), password, ct).ConfigureAwait(false);
        if (!response.Reachable) throw new ConnectionFailure("connection.failed");
        return (response.LatencyMillis, response.ServerVersion);
    }

    public async Task<ProfileInfo> SaveAsync(ProfileFields fields, string password, CancellationToken ct) =>
        new(await edit.SaveAsync(fields.Draft(), password, ct).ConfigureAwait(false));

    public ValueTask DisposeAsync() => edit.DisposeAsync();
}

public sealed class WorkspaceConnection : IAsyncDisposable
{
    private readonly ConnectionSession session;
    public ProfileInfo Profile { get; }
    public MetadataReader Metadata { get; }
    public string SessionId => session.SessionId;
    public string ConnectionId => session.ConnectionId;
    internal WorkspaceConnection(ProfileInfo profile, ConnectionSession session, MetadataReader reader) =>
        (Profile, this.session, Metadata) = (profile, session, reader);
    public ValueTask DisposeAsync() => new(session.DisconnectAsync(CancellationToken.None));
}

public sealed partial class WorkspaceService
{
    private ConnectionClient Connections => new(companion.Calls);

    public static string FailureCode(Exception error) =>
        error is ConnectionFailure failure ? failure.Code : "connection.failed";

    public async Task<DriverChoice[]> DriversAsync(CancellationToken ct) =>
        (await Connections.ListDriversAsync(ct).ConfigureAwait(false))
            .Select(d => new DriverChoice(d.DriverId, d.DisplayName)).ToArray();

    public async Task<ProfileInfo[]> ProfilesAsync(CancellationToken ct) =>
        (await Connections.ListAsync(ct).ConfigureAwait(false)).Select(item => new ProfileInfo(item)).ToArray();

    public ProfileEditor Edit(ProfileInfo? profile) => new(Connections.BeginEdit(profile?.Source));
    public Task DeleteAsync(ProfileInfo profile, CancellationToken ct) => Connections.DeleteAsync(profile.Source, ct);

    public async Task<WorkspaceConnection> ConnectAsync(ProfileInfo profile, CancellationToken ct)
    {
        var client = Connections;
        var latest = await client.GetAsync(profile.Id, ct).ConfigureAwait(false);
        if (latest.Revision != profile.Revision) throw new ConnectionFailure("profile.revision_conflict");
        var session = await client.ConnectAsync(latest, ct).ConfigureAwait(false);
        return new(profile, session, new MetadataReader(companion.Calls, session.SessionId));
    }
}

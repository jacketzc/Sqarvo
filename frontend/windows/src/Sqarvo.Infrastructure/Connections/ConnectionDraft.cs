using Sqarvo.Services.V1;
using Sqarvo.Services.V1.Profiles;

namespace Sqarvo.Infrastructure.Connections;

/// <summary>Form values only. Neither a password nor a credential reference is editable.</summary>
internal sealed record ConnectionDraft(string DriverId, int Port, TlsMode Tls)
{
    internal string Name { get; init; } = "";
    internal string Host { get; init; } = "";
    internal string Username { get; init; } = "";
    internal string Database { get; init; } = "";
    internal string FilePath { get; init; } = "";
    internal bool ReadOnly { get; init; }

    public override string ToString() => nameof(ConnectionDraft);

    internal static ConnectionDraft Create(string driver) => driver switch
    {
        "mysql" or "mariadb" => new(driver, 3306, TlsMode.Preferred),
        "postgresql" => new(driver, 5432, TlsMode.VerifyFull),
        "sqlserver" => new(driver, 1433, TlsMode.VerifyFull),
        "sqlite" => new(driver, 0, TlsMode.Disabled),
        _ => throw new ConnectionFailure("config.invalid")
    };

    private bool SameEndpoint(ConnectionDraft other) => DriverId == other.DriverId &&
        Host == other.Host && Port == other.Port;

    internal bool SameServer(ConnectionDraft other) => SameEndpoint(other) && Username == other.Username;

    internal bool SameTarget(ConnectionDraft other) => SameServer(other) && Database == other.Database;

    internal string DefaultName => DriverId == "sqlite" ? Path.GetFileName(FilePath) :
        $"{Username}@{Host}" + (Database == "" ? "" : "/" + Database);

    internal void Validate()
    {
        bool tlsValid = DriverId switch
        {
            "sqlite" => Tls is TlsMode.Disabled or TlsMode.Unspecified,
            "mysql" or "mariadb" => Enum.IsDefined(Tls),
            "postgresql" => Tls is TlsMode.VerifyFull or TlsMode.Disabled or TlsMode.Unspecified,
            "sqlserver" => Tls is TlsMode.VerifyFull or TlsMode.Required or TlsMode.Unspecified or TlsMode.VerifyCa,
            _ => false
        };
        if (!tlsValid || Name.Any(char.IsControl) || FilePath.Contains('\0') ||
            Host.Any(char.IsControl) || Database.Contains('\0') || Username.Contains('\0'))
            throw new ConnectionFailure("config.invalid");
        if (DriverId == "sqlite")
        {
            if ((FilePath == ":memory:" ? ReadOnly : !Path.IsPathFullyQualified(FilePath)) ||
                Port != 0 || Host != "" || Username != "" || Database != "")
                throw new ConnectionFailure("config.invalid");
        }
        else if (Port is < 1 or > 65535 || string.IsNullOrWhiteSpace(Host) ||
                 string.IsNullOrWhiteSpace(Username) || FilePath != "" || ReadOnly)
            throw new ConnectionFailure("config.invalid");
    }

    private void ScopeTls(ConnectionParams parameters, ConnectionDraft previous)
    {
        bool sameEndpoint = SameEndpoint(previous);
        // MySQL verifies the peer in these modes only when a CA or verification name is set.
        // Neither can be transferred to a new endpoint. Reject before storing a replacement password.
        if (!sameEndpoint && previous.DriverId == "mysql" && DriverId is "mysql" or "mariadb" &&
            Tls is TlsMode.Preferred or TlsMode.Required or TlsMode.Unspecified &&
            (parameters.Properties.ContainsKey("ssl_ca") || parameters.TlsServerName.Length != 0))
            throw new ConnectionFailure("connection.tls_trust_requires_new_profile");

        bool incompatible = Tls == TlsMode.Disabled || (DriverId == "sqlserver" && Tls == TlsMode.Required);
        if (!sameEndpoint || incompatible)
        {
            parameters.TlsServerName = "";
            parameters.Properties.Remove("ssl_ca");
            parameters.Properties.Remove("tls_ca_pem");
        }
        // The client certificate authenticates the caller. Never carry it to another login or database.
        if (!SameTarget(previous) || incompatible)
        {
            parameters.Properties.Remove("ssl_cert");
            parameters.Properties.Remove("ssl_key");
        }
    }

    internal ConnectionProfile Build(SavedConnection? original)
    {
        Validate();
        var profile = original?.Snapshot() ?? new ConnectionProfile();
        bool file = DriverId == "sqlite";
        if (!file && original != null) ScopeTls(profile.Params, original.Draft);
        if (profile.Params?.DriverId != DriverId) profile.Params = new ConnectionParams { DriverId = DriverId };
        var p = profile.Params;
        if (file)
        {
            if (p.Host != FilePath) p.Properties.Remove("file_identity");
            p.Properties["read_only"] = ReadOnly ? "true" : "false";
            if (FilePath == ":memory:") p.Properties.Remove("existing_only");
            else p.Properties["existing_only"] = "true";
        }
        p.CredentialRef = "";
        p.Host = file ? FilePath : Host;
        p.Port = (uint)Port;
        p.Username = Username;
        p.Database = Database;
        p.TlsMode = Tls;
        profile.FilePath = FilePath;
        string alias = Name.Trim();
        if (alias.Length == 0)
        {
            profile.Name = DefaultName;
            profile.ClearDisplayName();
        }
        else if (alias != original?.Draft.Name.Trim())
        {
            profile.Name = alias;
            profile.DisplayName = alias;
        }
        if (string.IsNullOrWhiteSpace(profile.Name) || profile.Name.Any(char.IsControl))
            throw new ConnectionFailure("config.invalid");
        return profile;
    }
}

/// <summary>An immutable server snapshot. Updates use its per-profile revision, never the list revision.</summary>
internal sealed class SavedConnection
{
    private readonly ConnectionProfile profile;
    internal string Id => profile.ProfileId;
    internal string StoredName => profile.Name;
    internal string Alias => profile.DisplayName;
    internal ulong Revision => profile.Revision;
    internal ConnectionDraft Draft { get; }
    internal bool HasCredential => profile.Params.CredentialRef.Length != 0;
    internal ConnectionProfile Snapshot() => profile.Clone();

    internal SavedConnection(ConnectionProfile value)
    {
        if (!ValidId(value.ProfileId) || value.Revision == 0 || value.Params == null)
            throw new ConnectionFailure("profile.invalid");
        profile = value.Clone();
        var p = profile.Params;
        if (HasCredential && !ValidReference(p.CredentialRef))
            throw new ConnectionFailure("profile.invalid");
        bool file = p.DriverId == "sqlite";
        if (file && (p.Host != profile.FilePath || HasCredential || p.TlsServerName != ""))
            throw new ConnectionFailure("profile.invalid");
        Draft = new ConnectionDraft(p.DriverId, (int)p.Port, p.TlsMode)
        {
            Name = profile.DisplayName, FilePath = profile.FilePath, Host = file ? "" : p.Host,
            Username = p.Username, Database = p.Database,
            ReadOnly = file && p.Properties.TryGetValue("read_only", out var flag) &&
                (flag.Trim() == "1" || flag.Trim().Equals("true", StringComparison.OrdinalIgnoreCase))
        };
        // A blank GUI alias is not a request to clear a shared MCP name.
        if (string.IsNullOrWhiteSpace(profile.DisplayName) && profile.Name != Draft.DefaultName)
            Draft = Draft with { Name = profile.Name };
    }

    internal static bool ValidId(string id) => Guid.TryParseExact(id, "D", out var uuid) &&
        id == uuid.ToString("D") && id[14] == '4' && id[19] is '8' or '9' or 'a' or 'b';

    internal static bool ValidReference(string value)
    {
        const string prefix = "sqarvo:conn/";
        return value.StartsWith(prefix, StringComparison.Ordinal) && ValidId(value[prefix.Length..]);
    }
}

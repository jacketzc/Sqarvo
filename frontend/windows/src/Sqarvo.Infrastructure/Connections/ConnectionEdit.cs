using Sqarvo.Services.V1;
using Sqarvo.Services.V1.Profiles;

namespace Sqarvo.Infrastructure.Connections;

/// <summary>
/// One dialog owns one edit. Test credentials are temporary, even after a successful test.
/// A successful or unconfirmed save consumes the edit. Reload before any further write.
/// </summary>
internal sealed class ConnectionEdit(ConnectionClient client, SavedConnection? original) : IAsyncDisposable
{
    private readonly SemaphoreSlim gate = new(1, 1);
    private bool closed;
    internal string? CleanupFailureCode { get; private set; }

    internal Task<TestConnectionResponse> TestAsync(ConnectionDraft draft, string password, CancellationToken ct) =>
        SubmitAsync(draft, password, ct, (p, token) => client.TestAsync(p.Params, token));

    internal Task<SavedConnection> SaveAsync(ConnectionDraft draft, string password, CancellationToken ct) =>
        SubmitAsync(draft, password, ct, SaveCoreAsync);

    private Task<T> SubmitAsync<T>(ConnectionDraft draft, string password, CancellationToken ct,
        Func<ConnectionProfile, CancellationToken, Task<T>> submit)
    {
        ct.ThrowIfCancellationRequested();
        if (!gate.Wait(0)) throw new ConnectionFailure("connection.busy");
        try
        {
            if (closed) throw new ConnectionFailure("connection.closed");
            var profile = draft.Build(original);
            StoreCredentialRequest? store = null;
            if (draft.DriverId == "sqlite")
            {
                if (password.Length != 0) throw new ConnectionFailure("config.invalid");
            }
            else if (password.Length != 0)
            {
                // Always allocate a fresh reference. A stale edit must never overwrite a shared credential.
                store = new StoreCredentialRequest { Secret = password };
            }
            else if (original is { HasCredential: true } && original.Draft.SameTarget(draft))
                profile.Params.CredentialRef = original.Snapshot().Params.CredentialRef;
            else
                throw new ConnectionFailure(original is { HasCredential: true } && original.Draft.SameServer(draft)
                    ? "credential.database_changed" : "credential.required");

            return DispatchAsync(profile, store, ct, submit);
        }
        catch
        {
            gate.Release();
            throw;
        }
    }

    private async Task<T> DispatchAsync<T>(ConnectionProfile profile,
        StoreCredentialRequest? store, CancellationToken ct, Func<ConnectionProfile, CancellationToken, Task<T>> submit)
    {
        try
        {
            if (store != null)
            {
                StoreCredentialResponse receipt;
                try { receipt = await client.StoreAsync(store, ct).ConfigureAwait(false); }
                finally { store.Secret = ""; }
                if (!SavedConnection.ValidReference(receipt.CredentialRef) ||
                    receipt.CredentialRef == original?.Snapshot().Params.CredentialRef)
                    throw new ConnectionFailure("connection.outcome_unknown");
                profile.Params.CredentialRef = receipt.CredentialRef;
            }
            return await submit(profile, ct).ConfigureAwait(false);
        }
        catch (ConnectionFailure error) when (error.Code == "connection.outcome_unknown")
        {
            closed = true;
            throw;
        }
        finally
        {
            // Only an unpublished reference belongs to this operation. A timeout may follow
            // a committed save. Cleanup has its own deadline and cannot erase the primary error.
            try
            {
                if (store != null && !closed && profile.Params.CredentialRef != "")
                    await client.RemoveTemporaryAsync(profile.Params.CredentialRef).ConfigureAwait(false);
            }
            catch (ConnectionFailure failure) { CleanupFailureCode = failure.Code; }
            finally { gate.Release(); }
        }
    }

    private async Task<SavedConnection> SaveCoreAsync(ConnectionProfile profile, CancellationToken ct)
    {
        var receipt = await client.SaveAsync(profile, ct).ConfigureAwait(false);
        closed = true;
        if (!SavedConnection.ValidId(receipt.ProfileId) ||
            (original != null && receipt.ProfileId != original.Id) ||
            receipt.Revision != profile.Revision + 1 || receipt.FilePath != profile.FilePath ||
            !profile.Params.Equals(receipt.Params))
            throw new ConnectionFailure("connection.outcome_unknown");
        return new SavedConnection(receipt);
    }

    public async ValueTask DisposeAsync()
    {
        await gate.WaitAsync().ConfigureAwait(false);
        closed = true;
        gate.Release();
    }
}

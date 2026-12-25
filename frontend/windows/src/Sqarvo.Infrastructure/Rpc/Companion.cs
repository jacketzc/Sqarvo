using Microsoft.Win32.SafeHandles;
using System;
using System.Reflection;
using System.IO;
using System.Net.Http;
using System.Threading;
using System.Threading.Tasks;
using Grpc.Core;
using Grpc.Net.Client;
using Sqarvo.Common.V1;
using Sqarvo.Services.V1;

namespace Sqarvo.Infrastructure.Rpc;

/// <summary>Owns one local service instance. Drain sessions before disposal.</summary>
internal sealed partial class Companion : IAsyncDisposable
{
    private static readonly string ServiceVersion = typeof(Companion).Assembly
        .GetCustomAttribute<AssemblyInformationalVersionAttribute>()!.InformationalVersion;
    private readonly Child child;
    private readonly Lazy<Task> shutdown;

    internal string EndpointPath { get; }
    internal Uri Address { get; }
    internal int ProcessId => child.Id;
    internal bool HasExited => child.HasExited;
    internal CallInvoker Calls { get; }

    private Companion(string path, Uri address, Child child, GrpcChannel channel, SafeFileHandle lease)
    {
        EndpointPath = path;
        Address = address;
        this.child = child;
        Calls = channel.CreateCallInvoker();
        shutdown = new(() => Task.Run(() =>
        {
            using var reservation = lease;
            try { channel.Dispose(); }
            finally { child.Stop(); }
            try { _ = File.GetAttributes(path); }
            catch (FileNotFoundException) { return; }
            throw new InvalidOperationException("Companion publication still present.");
        }));
    }

    public ValueTask DisposeAsync() => new(shutdown.Value);

    internal static Task<Companion> StartAsync(CancellationToken ct) =>
        Task.Run(() => StartCoreAsync(ct), ct);

    private static async Task<Companion> StartCoreAsync(CancellationToken ct)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(TimeSpan.FromSeconds(15));
        var token = timeout.Token;
        Child? process = null;
        SafeFileHandle? lease = null;
        GrpcChannel? channel = null;
        try
        {
            token.ThrowIfCancellationRequested();
            string exe = Path.Join(AppContext.BaseDirectory, "sqarvo-backend.exe");
            string root = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
            ValidateLocal(root, directory: true);
            ValidateLocal(exe, directory: false);
            string directory = PrivateDirectory(root);
            int nextSlot = 0;
            string path;
            Endpoint endpoint;
            while (true)
            {
                token.ThrowIfCancellationRequested();
                using (File.Open(exe, FileMode.Open, FileAccess.Read, FileShare.Read))
                {
                    lease = ReserveSlot(directory, token, ref nextSlot, out path);
                    token.ThrowIfCancellationRequested();
                    process = Child.Launch(exe, path);
                }
                try
                {
                    endpoint = await WaitForEndpointAsync(path, process, token).ConfigureAwait(false);
                    break;
                }
                catch (InvalidOperationException) when (process.ExitedBusy)
                {
                    // Preserve this publication. A different process may now own its port.
                    process.Stop(starting: true);
                    process = null;
                    lease.Dispose();
                    lease = null;
                }
            }

            process.RequireRunning();
            var uri = new Uri($"http://127.0.0.1:{endpoint.Port}");
            var handler = new LocalTransport(process, uri, endpoint.Token);
            try
            {
                channel = GrpcChannel.ForAddress(uri, new GrpcChannelOptions
                {
                    HttpHandler = handler,
                    DisposeHttpClient = true
                });
            }
            catch
            {
                handler.Dispose();
                throw;
            }

            var client = new SystemService.SystemServiceClient(channel);
            using var call = client.GetVersionAsync(new Empty(), deadline: DateTime.UtcNow.AddSeconds(5),
                cancellationToken: token);
            var version = await call.ResponseAsync.ConfigureAwait(false);
            token.ThrowIfCancellationRequested();
            process.RequireRunning();
            if (version.ProtocolVersion != "v1" || version.ServiceVersion != ServiceVersion)
                throw new InvalidDataException("Incompatible companion version.");

            var owner = new Companion(path, uri, process, channel, lease);
            lease = null;
            process = null;
            channel = null;
            return owner;
        }
        catch (Exception) when (ct.IsCancellationRequested) { throw new OperationCanceledException(ct); }
        catch (Exception e) when (timeout.IsCancellationRequested ||
                                  e is RpcException { StatusCode: StatusCode.DeadlineExceeded })
        {
            throw new TimeoutException("Companion startup timed out.");
        }
        catch (ArgumentException) { throw new ArgumentException("Invalid companion path."); }
        catch (InvalidDataException) { throw new InvalidDataException("Invalid companion endpoint or version."); }
        catch (Exception) { throw new InvalidOperationException("Companion startup failed."); }
        finally
        {
            using var reservation = lease;
            try { channel?.Dispose(); }
            finally { process?.Stop(starting: true); }
        }
    }

    private static async Task<Endpoint> WaitForEndpointAsync(string path, Child process, CancellationToken token)
    {
        while (true)
        {
            token.ThrowIfCancellationRequested();
            process.RequireRunning();
            try { return ReadEndpoint(path, process); }
            catch (Exception error) when (error is FileNotFoundException or InvalidDataException)
            {
                await Task.Delay(25, token).ConfigureAwait(false);
            }
        }
    }

    // Add authentication at the transport boundary for every RPC shape. Never put the
    // token in caller-owned Metadata, exceptions, URLs, or the process command line.
    private sealed class LocalTransport(Child child, Uri address, string token)
        : DelegatingHandler(new SocketsHttpHandler
        {
            UseProxy = false, AllowAutoRedirect = false, UseCookies = false,
            ActivityHeadersPropagator = null, ConnectTimeout = TimeSpan.FromSeconds(5)
        })
    {
        private string? credential = token;

        protected override void Dispose(bool disposing)
        {
            Interlocked.Exchange(ref credential, null);
            base.Dispose(disposing);
        }

        protected override async Task<HttpResponseMessage> SendAsync(
            HttpRequestMessage request, CancellationToken cancellationToken)
        {
            const string key = "x-sqarvo-token";
            child.RequireRunning();
            if (request.RequestUri is not { } uri || uri.Scheme != address.Scheme ||
                uri.Host != address.Host || uri.Port != address.Port)
                throw new InvalidOperationException("Invalid companion destination.");
            request.Headers.Remove(key);
            request.Headers.Add(key, Volatile.Read(ref credential) ??
                throw new ObjectDisposedException(nameof(Companion)));
            try { return await base.SendAsync(request, cancellationToken).ConfigureAwait(false); }
            finally { request.Headers.Remove(key); }
        }
    }
}

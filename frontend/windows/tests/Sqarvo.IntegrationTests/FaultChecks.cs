using System.Diagnostics;
using System.Net.Sockets;
using Grpc.Core;
using Sqarvo.Common.V1;
using Sqarvo.Infrastructure.Rpc;
using Sqarvo.Services.V1;

internal static class FaultChecks
{
    // Only use the slot left by our own interrupted owner. Never open its token file.
    internal static async Task FailStartupAsync(string stale, CancellationToken ct)
    {
        // Deny the publisher access to its existing empty lock, without changing it.
        using var held = File.Open(stale + ".sqarvo-lock", FileMode.Open, FileAccess.Read, FileShare.None);
        try
        {
            await using var unexpected = await Companion.StartAsync(ct);
        }
        catch (InvalidOperationException error) when (error.Message == "Companion startup failed." &&
            error.InnerException == null)
        {
            RequireReleasedSlot(stale);
            Console.WriteLine("PASS publication lock failure, sanitized startup error and released lease");
            return;
        }
        throw new InvalidOperationException("Startup ignored publication failure");
    }

    internal static async Task CancelStartupAsync(TcpListener listener, string stale, CancellationToken ct)
    {
        using var stop = CancellationTokenSource.CreateLinkedTokenSource(ct);
        Task<Companion> starting = Companion.StartAsync(stop.Token);
        // The production publisher probes the previous listener after launch.
        // Wait for that probe instead of guessing startup timing with a delay.
        try
        {
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
            timeout.CancelAfter(TimeSpan.FromSeconds(10));
            using var probe = await listener.AcceptTcpClientAsync(timeout.Token);
        }
        finally
        {
            stop.Cancel();
            await RequireCancelledAsync(starting, stop.Token);
        }
        ct.ThrowIfCancellationRequested();
        RequireReleasedSlot(stale);
        Console.WriteLine("PASS in-flight startup cancellation preserved busy publication and released lease");
    }

    private static async Task RequireCancelledAsync(Task<Companion> starting, CancellationToken token)
    {
        try { await using var unexpected = await starting; }
        catch (OperationCanceledException error) when (error.CancellationToken == token && starting.IsCanceled)
        {
            return;
        }
        throw new InvalidOperationException("Startup ignored cancellation");
    }

    private static void RequireReleasedSlot(string stale)
    {
        if (!File.Exists(stale)) throw new InvalidOperationException("Lost interrupted publication");
        using var lease = File.Open(stale + ".owner", FileMode.Open, FileAccess.Read, FileShare.None);
    }

    internal static async Task CheckShutdownAsync(Companion owner)
    {
        using var process = Process.GetProcessById(owner.ProcessId);
        _ = process.SafeHandle;
        await Task.WhenAll(owner.DisposeAsync().AsTask(), owner.DisposeAsync().AsTask());
        if (!process.HasExited || process.ExitCode != 0 || File.Exists(owner.EndpointPath))
            throw new InvalidOperationException("Shutdown not confirmed");
        Console.WriteLine("PASS concurrent disposal confirmed healthy exit and publication removal");
    }

    internal static async Task CrashPeerAsync(Companion survivor, string sessionId, CancellationToken ct)
    {
        await using var run = new QueryRun(survivor.Calls, sessionId);
        var start = await run.ExecuteAsync("SELECT 11 UNION ALL SELECT 12", 1, ct);
        if (!run.HasMore || start.Rows.Count != 1 || start.Rows[0].Values[0].Int64Value != 11)
            throw new InvalidOperationException("Expected a live cursor");

        var peer = await Companion.StartAsync(ct);
        bool crashed = false;
        try
        {
            // Pin the handle before an authenticated liveness check against this owner.
            // Never terminate by name, by an endpoint's PID, or by process tree.
            using var process = Process.GetProcessById(peer.ProcessId);
            _ = process.SafeHandle;
            var sessions = new ConnectionService.ConnectionServiceClient(peer.Calls);
            var live = await sessions.ListSessionsAsync(new Empty(),
                deadline: DateTime.UtcNow.AddSeconds(5), cancellationToken: ct);
            if (live.Sessions.Count != 0 || peer.ProcessId == survivor.ProcessId ||
                peer.Address == survivor.Address || peer.EndpointPath == survivor.EndpointPath)
                throw new InvalidOperationException("Peer session isolation failed");
            process.Kill();
            await process.WaitForExitAsync(ct).WaitAsync(TimeSpan.FromSeconds(5), ct);
            crashed = true;
            try
            {
                await sessions.ListSessionsAsync(new Empty(),
                    deadline: DateTime.UtcNow.AddSeconds(5), cancellationToken: ct);
                throw new InvalidOperationException("Dead companion accepted RPC");
            }
            catch (RpcException error) when (error.StatusCode is StatusCode.Internal or StatusCode.Unavailable) { }
        }
        finally
        {
            if (crashed) await RequireAbnormalExitAsync(peer);
            else await peer.DisposeAsync();
        }

        RequireReleasedSlot(peer.EndpointPath);
        await using var replacement = await Companion.StartAsync(ct);
        if (replacement.EndpointPath != peer.EndpointPath)
            throw new InvalidOperationException("Crashed slot not reclaimed");
        await RequireAbnormalExitAsync(peer);
        var last = await run.NextAsync(1, ct);
        if (!last.Complete || run.HasMore || last.Rows.Count != 1 || last.Rows[0].Values[0].Int64Value != 12)
            throw new InvalidOperationException("Surviving cursor disrupted");
        Console.WriteLine("PASS peer crash, RPC rejection, repeated shutdown failure, slot recovery and surviving cursor");
    }

    private static async Task RequireAbnormalExitAsync(Companion peer)
    {
        try { await peer.DisposeAsync(); }
        catch (InvalidOperationException error) when (error.Message == "Companion already exited.") { return; }
        throw new InvalidOperationException("Crash reported as healthy shutdown");
    }
}

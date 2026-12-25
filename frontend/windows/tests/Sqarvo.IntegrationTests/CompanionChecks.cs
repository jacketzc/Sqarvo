using Grpc.Core;
using System.Diagnostics;
using System.Net;
using System.Net.Sockets;
using Grpc.Net.Client;
using Sqarvo.Common.V1;
using Sqarvo.Infrastructure.Rpc;
using Sqarvo.Services.V1;

internal static class CompanionChecks
{
    private static DateTime Deadline => DateTime.UtcNow.AddSeconds(10);

    // Known folders, not redirected environment variables, determine AppPaths.
    // Never start profile initialization with actual or migratable user data.
    internal static void RequireUnusedProfile()
    {
        string roaming = Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData);
        string local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        if (string.IsNullOrEmpty(roaming) || string.IsNullOrEmpty(local))
            throw new InvalidOperationException("Known folders unavailable");
        string config = Path.Join(roaming, "sqarvo", "Sqarvo", "config");
        GuardConfig(config, local);
        Console.WriteLine("PASS profile preflight: no saved, temporary or migratable connection files");
    }

    private static void GuardConfig(string config, string local)
    {
        try
        {
            if (Directory.EnumerateFileSystemEntries(config).Any(file =>
                Path.GetFileName(file).StartsWith("connections.json.tmp-", StringComparison.OrdinalIgnoreCase)))
                throw new InvalidOperationException("Interrupted profile write");
        }
        catch (DirectoryNotFoundException) { }
        foreach (string file in new[] {
            Path.Join(config, "connections.json"), Path.Join(config, "mcp.json"),
            Path.Join(config, "Sqarvo", "connections.json"), Path.Join(local, "Sqarvo", "connections.json")
        })
        {
            try { _ = File.GetAttributes(file); }
            catch (FileNotFoundException) { continue; }
            catch (DirectoryNotFoundException) { continue; }
            throw new InvalidOperationException("Use a test account without saved profiles");
        }
    }

    internal static void CheckProfileGuard()
    {
        var root = Directory.CreateTempSubdirectory("sqarvo-profile-check-");
        var file = Path.Join(root.FullName, "connections.json.tmp-synthetic");
        try
        {
            File.WriteAllText(file, "synthetic");
            try { GuardConfig(root.FullName, root.FullName); }
            catch (InvalidOperationException) when (File.ReadAllText(file) == "synthetic") { return; }
            throw new InvalidOperationException("Temporary profile was not protected");
        }
        finally
        {
            File.Delete(file);
            root.Delete();
        }
    }

    public static async Task RunAsync(CancellationToken token, bool scopes = false)
    {
        Console.WriteLine("Starting companion");
        await using var first = await Companion.StartAsync(token);
        var (recovered, port) = await CrashOwnerAsync(token);
        string stale = Path.Join(Path.GetDirectoryName(first.EndpointPath)!, recovered);
        if (!File.Exists(stale)) throw new InvalidOperationException("No interrupted publication");
        await FaultChecks.FailStartupAsync(stale, token);
        using (var other = new TcpListener(IPAddress.Loopback, port))
        {
            other.Start();
            await FaultChecks.CancelStartupAsync(other, stale, token);
            await using var alternate = await Companion.StartAsync(token);
            if (alternate.EndpointPath == stale || !File.Exists(stale))
                throw new InvalidOperationException("Busy slot was reused");
            Console.WriteLine("PASS busy publication preserved and skipped");
            await FaultChecks.CheckShutdownAsync(alternate);
        }
        await using (var second = await Companion.StartAsync(token))
        {
            if (Path.GetFileName(second.EndpointPath) != recovered)
                throw new InvalidOperationException("Interrupted publication not reclaimed");
            if (second.ProcessId == first.ProcessId || second.Address == first.Address ||
                second.EndpointPath == first.EndpointPath)
                throw new InvalidOperationException("Duplicate instance");
            using var channel = GrpcChannel.ForAddress(second.Address, new GrpcChannelOptions
            {
                HttpHandler = new SocketsHttpHandler { UseProxy = false, AllowAutoRedirect = false }
            });
            try
            {
                await new SystemService.SystemServiceClient(channel)
                    .GetVersionAsync(new Empty(), deadline: Deadline, cancellationToken: token);
                throw new InvalidOperationException("Missing authentication accepted");
            }
            catch (RpcException error) when (error.StatusCode == StatusCode.Unauthenticated) { }
            Console.WriteLine("PASS missing authentication rejected");
        }

        string path = Path.Combine(Path.GetDirectoryName(first.EndpointPath)!, $"{Guid.NewGuid():N}.sqlite");
        using (File.Open(path, FileMode.CreateNew, FileAccess.Write, FileShare.None)) { }
        try
        {
            var connections = new Sqarvo.Infrastructure.Connections.ConnectionClient(first.Calls);
            var registered = await connections.ListDriversAsync(token);
            Console.WriteLine("Registered drivers: " + string.Join(", ", registered.Select(d => d.DriverId)));
            await using (var draft = new ProfileEditor(connections.BeginEdit()))
            {
                await draft.TestAsync(ProfileFields.Defaults("sqlite") with { Path = path }, "", token);
                Console.WriteLine("PASS production SQLite TestConnection without saved profile");
            }
            var sessions = new ConnectionService.ConnectionServiceClient(first.Calls);
            var connection = await sessions.ConnectAsync(new ConnectRequest
            {
                Params = new ConnectionParams { DriverId = "sqlite", Host = path }
            }, deadline: Deadline, cancellationToken: token);
            try
            {
                Console.WriteLine("Connected. Checking query lifecycle");
                await FaultChecks.CrashPeerAsync(first, connection.SessionId, token);
                await QueryChecks.ProbeAsync(first.Calls, connection.SessionId, token);
                await QueryChecks.StopExecuteAsync(first.Calls, connection.SessionId, token);
                if (scopes)
                    await QueryScopeChecks.RunAsync(first.Calls, connection.ConnectionId, connection.SessionId, token);
                await WorkspaceMetadataChecks.RunAsync(first.Calls, connection.SessionId, token);
            }
            finally
            {
                await sessions.DisconnectAsync(new DisconnectRequest { ConnectionId = connection.ConnectionId },
                    deadline: Deadline);
            }
            var live = await sessions.ListSessionsAsync(new Empty(), deadline: Deadline);
            if (live.Sessions.Count != 0)
                throw new InvalidOperationException("Sessions not released");
        }
        finally { File.Delete(path); }
    }

    private static async Task<(string Slot, int Port)> CrashOwnerAsync(CancellationToken token)
    {
        var start = new ProcessStartInfo(Environment.ProcessPath!)
        {
            UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true
        };
        if (Path.GetFileNameWithoutExtension(start.FileName).Equals("dotnet", StringComparison.OrdinalIgnoreCase))
            start.ArgumentList.Add(typeof(CompanionChecks).Assembly.Location);
        start.ArgumentList.Add("--child-owner");
        using var owner = Process.Start(start)!;
        try
        {
            while (await owner.StandardOutput.ReadLineAsync(token) is string line)
            {
                if (line.Split(' ') is not ["READY", var pid, var slot, var port]) continue;
                using var service = Process.GetProcessById(int.Parse(pid));
                _ = service.SafeHandle;
                // Kill only our test harness. The service must exit through its own job/parent watch.
                owner.Kill();
                await owner.WaitForExitAsync(token);
                await service.WaitForExitAsync(token).WaitAsync(TimeSpan.FromSeconds(10), token);
                Console.WriteLine("PASS abnormal owner exit reaped its companion");
                return (slot, int.Parse(port));
            }
            throw new InvalidOperationException("Child startup failed");
        }
        finally { if (!owner.HasExited) owner.Kill(); }
    }
}

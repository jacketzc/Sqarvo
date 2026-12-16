using Grpc.Core;
using System.Diagnostics;
using Grpc.Net.Client;
using Sqarvo.Common.V1;
using Sqarvo.Infrastructure.Rpc;
using Sqarvo.Services.V1;

internal static class CompanionChecks
{
    private static DateTime Deadline => DateTime.UtcNow.AddSeconds(10);

    public static async Task RunAsync(CancellationToken token)
    {
        Console.WriteLine("Starting companion");
        await using var first = await Companion.StartAsync(token);
        string recovered = await CrashOwnerAsync(token);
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
            var sessions = new ConnectionService.ConnectionServiceClient(first.Calls);
            var connection = await sessions.ConnectAsync(new ConnectRequest
            {
                Params = new ConnectionParams { DriverId = "sqlite", Host = path }
            }, deadline: Deadline, cancellationToken: token);
            try
            {
                Console.WriteLine("Connected. Checking query lifecycle");
                await QueryChecks.ProbeAsync(first.Calls, connection.SessionId, token);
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

    private static async Task<string> CrashOwnerAsync(CancellationToken token)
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
                if (line.Split(' ') is not ["READY", var pid, var slot]) continue;
                using var service = Process.GetProcessById(int.Parse(pid));
                _ = service.SafeHandle;
                // Kill only our test harness. The service must exit through its own job/parent watch.
                owner.Kill();
                await owner.WaitForExitAsync(token);
                await service.WaitForExitAsync(token).WaitAsync(TimeSpan.FromSeconds(10), token);
                Console.WriteLine("PASS abnormal owner exit reaped its companion");
                return slot;
            }
            throw new InvalidOperationException("Child startup failed");
        }
        finally { if (!owner.HasExited) owner.Kill(); }
    }
}

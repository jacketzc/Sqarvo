using System;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using Microsoft.Win32.SafeHandles;

namespace Sqarvo.Infrastructure.Rpc;

internal sealed partial class Companion
{
    // Mirror Rpc/Process and ADR 0058. No process lookup by name or PID, including on failure.
    private sealed class Child
    {
        private readonly SafeFileHandle job;
        private readonly EventWaitHandle shutdown;
        private readonly SafeProcessHandle process;
        internal int Id { get; }
        internal DateTime Started { get; }

        private Child(SafeFileHandle job, EventWaitHandle shutdown, SafeProcessHandle process, int id)
        {
            this.job = job;
            this.shutdown = shutdown;
            this.process = process;
            Id = id;
            if (!GetProcessTimes(process, out long created, out _, out _, out _))
                throw Failure();
            Started = DateTime.FromFileTimeUtc(created);
        }

        private static InvalidOperationException Failure() => new("Cannot start companion.");

        internal static Child Launch(string exe, string endpoint)
        {
            if (RuntimeInformation.ProcessArchitecture != Architecture.X64) throw Failure();
            var job = CreateJobObjectW(0, 0);
            EventWaitHandle? shutdown = null;
            SafeProcessHandle? process = null;
            try
            {
                const uint killOnClose = 0x2000;
                var limits = new JobLimits { Flags = killOnClose };
                if (job.IsInvalid || !SetInformationJobObject(job, 9, ref limits, Marshal.SizeOf<JobLimits>()))
                    throw Failure();

                shutdown = new EventWaitHandle(false, EventResetMode.ManualReset);
                const uint synchronize = 0x100000;
                if (!DuplicateHandle(-1, shutdown.SafeWaitHandle, -1, out var inherited, synchronize, true, 0))
                    throw Failure();
                using (inherited)
                {
                    var info = Create(exe, endpoint, job, inherited);
                    using var thread = new SafeWaitHandle(info.Thread, true);
                    process = new SafeProcessHandle(info.Process, true);
                    return new Child(job, shutdown, process, info.ProcessId);
                }
            }
            catch
            {
                job.Dispose();
                shutdown?.Dispose();
                process?.Dispose();
                throw;
            }
        }

        private static ProcessInfo Create(string exe, string endpoint,
            SafeFileHandle job, SafeWaitHandle inherited)
        {
            nuint size = 0;
            InitializeProcThreadAttributeList(0, 2, 0, ref size);
            if (size == 0) throw Failure();
            // Attribute values must remain at stable addresses until the list is deleted.
            nint list = Marshal.AllocHGlobal(checked((int)size + 2 * IntPtr.Size));
            try
            {
                if (!InitializeProcThreadAttributeList(list, 2, 0, ref size)) throw Failure();
                try
                {
                    nint jobs = list + (int)size;
                    nint handles = jobs + IntPtr.Size;
                    Marshal.WriteIntPtr(jobs, job.DangerousGetHandle());
                    Marshal.WriteIntPtr(handles, inherited.DangerousGetHandle());
                    const int jobList = 0x2000D, handleList = 0x20002;
                    if (!UpdateProcThreadAttribute(list, 0, jobList, jobs, IntPtr.Size, 0, 0) ||
                        !UpdateProcThreadAttribute(list, 0, handleList, handles, IntPtr.Size, 0, 0))
                        throw Failure();

                    var startup = new Startup { Size = Marshal.SizeOf<Startup>(), Attributes = list };
                    var args = new StringBuilder(FormattableString.Invariant(
                        $"\"{exe}\" --listen 127.0.0.1:0 --endpoint-file \"{endpoint}\" --parent-pid {Environment.ProcessId} --shutdown-event {inherited.DangerousGetHandle()}"));
                    const uint noWindow = 0x08000000, extendedStartup = 0x80000;
                    if (!CreateProcessW(exe, args, 0, 0, true, noWindow | extendedStartup,
                        0, Path.GetDirectoryName(exe)!, ref startup, out var result))
                        throw Failure();
                    return result;
                }
                finally { DeleteProcThreadAttributeList(list); }
            }
            finally
            {
                Marshal.FreeHGlobal(list);
                GC.KeepAlive(job);
                GC.KeepAlive(inherited);
            }
        }

        private const uint WaitTimeout = 258;
        internal bool HasExited => WaitForSingleObject(process, 0) == 0;

        internal void RequireRunning()
        {
            if (WaitForSingleObject(process, 0) != WaitTimeout)
                throw new InvalidOperationException("Companion exited.");
        }

        // The backend reserves exit status 75 for an existing IPC listener.
        private const uint BusyExitCode = 75;
        internal bool ExitedBusy => WaitForSingleObject(process, 0) == 0 &&
            GetExitCodeProcess(process, out var code) && code == BusyExitCode;

        internal void Stop(bool starting = false)
        {
            using (process)
            using (shutdown)
            using (job)
            {
                var status = WaitForSingleObject(process, 0);
                if (starting && status == 0) return;
                if (status != WaitTimeout) throw new InvalidOperationException("Companion already exited.");
                if (shutdown.Set())
                    status = WaitForSingleObject(process, 5000);
                if (status != 0)
                {
                    job.Dispose();
                    if (WaitForSingleObject(process, 5000) != 0)
                        throw new InvalidOperationException("Companion exit unconfirmed.");
                    throw new TimeoutException("Companion required forced shutdown.");
                }
                // A probe can finish busy while startup cancellation waits for exit.
                // Preserve the cancellation just as if the child had already exited.
                if (!GetExitCodeProcess(process, out var code) ||
                    (code != 0 && !(starting && code == BusyExitCode)))
                    throw new InvalidOperationException("Companion exited abnormally.");
            }
        }

        // Win64 JOBOBJECT_EXTENDED_LIMIT_INFORMATION and STARTUPINFOEXW. Unused fields are zero.
        [StructLayout(LayoutKind.Explicit, Size = 144)]
        private struct JobLimits { [FieldOffset(16)] public uint Flags; }

        [StructLayout(LayoutKind.Explicit, Size = 112)]
        private struct Startup
        {
            [FieldOffset(0)] public int Size;
            [FieldOffset(104)] public nint Attributes;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct ProcessInfo
        {
            public nint Process, Thread;
            public int ProcessId, ThreadId;
        }

        [DllImport("kernel32.dll", ExactSpelling = true)]
        private static extern SafeFileHandle CreateJobObjectW(nint attributes, nint name);
        [DllImport("kernel32.dll")]
        private static extern bool SetInformationJobObject(SafeFileHandle job, int type, ref JobLimits info, int length);
        [DllImport("kernel32.dll")]
        private static extern bool DuplicateHandle(nint source, SafeWaitHandle value, nint target,
            out SafeWaitHandle copy, uint access, bool inherit, uint flags);
        [DllImport("kernel32.dll")]
        private static extern bool InitializeProcThreadAttributeList(nint list, int count, int flags, ref nuint size);
        [DllImport("kernel32.dll")]
        private static extern bool UpdateProcThreadAttribute(nint list, int flags, nint key, nint value,
            nint size, nint previous, nint returned);
        [DllImport("kernel32.dll")]
        private static extern void DeleteProcThreadAttributeList(nint list);
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
        private static extern bool CreateProcessW(string executable, StringBuilder command, nint processAttributes,
            nint threadAttributes, bool inherit, uint flags, nint environment, string directory,
            ref Startup startup, out ProcessInfo result);
        [DllImport("kernel32.dll")]
        private static extern bool GetProcessTimes(SafeProcessHandle process, out long created,
            out long exited, out long kernel, out long user);
        [DllImport("kernel32.dll")]
        private static extern uint WaitForSingleObject(SafeProcessHandle process, uint milliseconds);
        [DllImport("kernel32.dll")]
        private static extern bool GetExitCodeProcess(SafeProcessHandle process, out uint code);
    }
}

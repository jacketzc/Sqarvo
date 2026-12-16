using System;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using System.Text.Json;
using Microsoft.Win32.SafeHandles;

namespace Sqarvo.Infrastructure.Rpc;

internal sealed partial class Companion
{
    private static void ValidateLocal(string path, bool directory)
    {
        if (path.Length < 4 || !char.IsAsciiLetter(path[0]) || path[1..3] != @":\" ||
            path != Path.GetFullPath(path) ||
            path[3..].Split('\\').Any(p => p.Length == 0 || p.EndsWith('.') ||
                p.EndsWith(' ') || p.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0) ||
            new DriveInfo(path[..3]).DriveType != DriveType.Fixed)
            throw new ArgumentException("Expected a local path.");

        string current = path[..3];
        foreach (string part in path[3..].Split('\\'))
        {
            current = Path.Join(current, part);
            var info = File.GetAttributes(current);
            if (info.HasFlag(FileAttributes.ReparsePoint) ||
                info.HasFlag(FileAttributes.Directory) != (directory || current != path))
                throw new ArgumentException("Unexpected path type.");
        }
    }

    private static string PrivateDirectory(string root)
    {
        using var identity = WindowsIdentity.GetCurrent();
        var sid = identity.User ?? throw new UnauthorizedAccessException();
        var security = new DirectorySecurity();
        security.SetOwner(sid);
        security.SetAccessRuleProtection(true, false);
        security.AddAccessRule(new FileSystemAccessRule(sid, FileSystemRights.FullControl,
            InheritanceFlags.ObjectInherit | InheritanceFlags.ContainerInherit,
            PropagationFlags.None, AccessControlType.Allow));
        string path = Path.Join(root, "Sqarvo-IPC");
        var descriptor = GCHandle.Alloc(security.GetSecurityDescriptorBinaryForm(), GCHandleType.Pinned);
        try
        {
            var attributes = new SecurityAttributes
            {
                Length = Marshal.SizeOf<SecurityAttributes>(),
                Descriptor = descriptor.AddrOfPinnedObject()
            };
            if (!CreateDirectoryW(path, ref attributes) && Marshal.GetLastWin32Error() != 183)
                throw new IOException("Cannot reserve IPC directory.");
        }
        finally { descriptor.Free(); }
        ValidateLocal(path, directory: true);
        RequirePrivate(new DirectoryInfo(path).GetAccessControl(), sid, true);
        return path;
    }

    // Only Rust may reclaim the previous endpoint under its own lock.
    // A separate, exclusive lease reserves the slot until process exit.
    private static SafeFileHandle ReserveSlot(string directory, CancellationToken token,
        ref int nextSlot, out string endpoint)
    {
        while (true)
        {
            token.ThrowIfCancellationRequested();
            int slot = nextSlot;
            nextSlot = checked(slot + 1);
            endpoint = Path.Join(directory, FormattableString.Invariant($"endpoint-{slot}.json"));
            var lease = CreateFileW(endpoint + ".owner", 0x80000000, FileShare.None, 0,
                FileMode.OpenOrCreate, 0x00200000, 0);
            if (!lease.IsInvalid) return lease;
            int error = Marshal.GetLastWin32Error();
            lease.Dispose();
            if (error != 32) throw new IOException("Cannot reserve companion slot.");
        }
    }

    private static void RequirePrivate(FileSystemSecurity security, SecurityIdentifier sid, bool directory)
    {
        var descriptor = new RawSecurityDescriptor(security.GetSecurityDescriptorBinaryForm(), 0);
        var flags = directory ? AceFlags.ObjectInherit | AceFlags.ContainerInherit : AceFlags.None;
        if (!security.AreAccessRulesProtected || descriptor.Owner != sid ||
            descriptor.DiscretionaryAcl is not { Count: 1 } acl ||
            acl[0] is not CommonAce { AceType: AceType.AccessAllowed } ace ||
            ace.AceFlags != flags || ace.SecurityIdentifier != sid ||
            ace.AccessMask != (int)FileSystemRights.FullControl)
            throw new UnauthorizedAccessException();
    }

    private sealed class Endpoint(ushort port, string token)
    {
        internal ushort Port => port;
        internal string Token => token;
    }

    private static Endpoint ReadEndpoint(string path, Child process)
    {
        string directory = Path.GetDirectoryName(path)!;
        using var identity = WindowsIdentity.GetCurrent();
        var sid = identity.User ?? throw new UnauthorizedAccessException();
        RequirePrivate(new DirectoryInfo(directory).GetAccessControl(), sid, true);
        // The publisher retains its write/delete handle for identity-checked cleanup.
        using var handle = CreateFileW(path, 0x80000000, FileShare.ReadWrite | FileShare.Delete,
            0, FileMode.Open, 0x00200000 /* OPEN_REPARSE_POINT */, 0);
        if (handle.IsInvalid)
        {
            if (Marshal.GetLastWin32Error() == 2) throw new FileNotFoundException();
            throw new IOException("Cannot open endpoint.");
        }
        // Check the exact object read, including its resolved path and hard-link count.
        var name = new StringBuilder(path.Length + 5);
        if (!GetFileInformationByHandle(handle, out var info) || info.Links != 1 ||
            (info.Attributes & (FileAttributes.Directory | FileAttributes.ReparsePoint)) != 0 ||
            GetFinalPathNameByHandleW(handle, name, (uint)name.Capacity, 0) != path.Length + 4 ||
            !string.Equals(name.ToString(), @"\\?\" + path, StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException();

        using var stream = new FileStream(handle, FileAccess.Read, 1);
        RequirePrivate(stream.GetAccessControl(), sid, false);
        if (stream.Length is <= 0 or > 16384) throw new InvalidDataException();
        var bytes = new byte[stream.Length];
        try
        {
            stream.ReadExactly(bytes);
            return ParseEndpoint(bytes, process.Id, process.Started);
        }
        finally { CryptographicOperations.ZeroMemory(bytes); }
    }

    private static Endpoint ParseEndpoint(byte[] bytes, int pid, DateTime started)
    {
        try
        {
            if (bytes.AsSpan().Contains((byte)'\\')) throw new InvalidDataException();
            using var document = JsonDocument.Parse(bytes, new JsonDocumentOptions
            {
                MaxDepth = 1, AllowDuplicateProperties = false
            });
            var value = document.RootElement;
            var stamp = value.GetProperty("created_at");
            if (value.EnumerateObject().Count() != 8 ||
                value.GetProperty("transport").GetString() != "tcp" ||
                value.GetProperty("host").GetString() != "127.0.0.1" ||
                value.GetProperty("protocol_version").GetString() != "v1" ||
                value.GetProperty("service_version").GetString() != ServiceVersion ||
                value.GetProperty("pid").GetInt32() != pid ||
                !value.GetProperty("port").TryGetUInt16(out var port) || port == 0 ||
                !stamp.TryGetDateTime(out var created) || created.Kind != DateTimeKind.Utc ||
                stamp.GetString()!.Length is < 20 or > 30 || created < started || created > DateTime.UtcNow ||
                value.GetProperty("token").GetString() is not { Length: 64 } token ||
                !token.All(char.IsAsciiHexDigit))
                throw new InvalidDataException();
            return new Endpoint(port, token);
        }
        catch (Exception) { throw new InvalidDataException("Invalid companion endpoint."); }
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct SecurityAttributes
    {
        public int Length;
        public nint Descriptor;
        public int InheritHandle;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct FileInformation
    {
        public FileAttributes Attributes;
        public System.Runtime.InteropServices.ComTypes.FILETIME Created, Accessed, Modified;
        public uint Volume, SizeHigh, SizeLow, Links, IndexHigh, IndexLow;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern bool CreateDirectoryW(string path, ref SecurityAttributes attributes);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern SafeFileHandle CreateFileW(string path, uint access, FileShare share, nint security,
        FileMode mode, uint flags, nint template);

    [DllImport("kernel32.dll")]
    private static extern bool GetFileInformationByHandle(SafeFileHandle handle, out FileInformation information);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    private static extern uint GetFinalPathNameByHandleW(SafeFileHandle handle, StringBuilder name,
        uint length, uint flags);
}

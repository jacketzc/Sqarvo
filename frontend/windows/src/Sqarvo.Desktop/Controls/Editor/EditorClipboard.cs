using System.Runtime.InteropServices;

namespace Sqarvo.Desktop.Controls.Editor;

internal static class EditorClipboard
{
    // The 5 MiB ASCII pressure fixture occupies 10 MiB in CF_UNICODETEXT.
    // Allow a separate terminator. Reject the entire paste if none is in budget.
    internal const int PayloadUnits = 10 * 1024 * 1024 / sizeof(char);

    // CF_UNICODETEXT is a movable HGLOBAL. Bound the read before constructing a managed
    // string and require a terminator within the allocation, even for delayed providers.
    internal static string? Read()
    {
        if (!OpenClipboard(0)) throw new ExternalException();
        try
        {
            const uint CF_UNICODETEXT = 13;
            nint handle = GetClipboardData(CF_UNICODETEXT);
            if (handle == 0) throw new ExternalException();
            int units = (int)Math.Min(GlobalSize(handle) / sizeof(char), (nuint)PayloadUnits + 1);
            if (units == 0) throw new ExternalException();
            nint data = GlobalLock(handle);
            if (data == 0) throw new ExternalException();
            try
            {
                return ReadPayload(data, units);
            }
            finally { GlobalUnlock(handle); }
        }
        finally { CloseClipboard(); }
    }

    internal static string? ReadPayload(nint data, int units)
    {
        var block = new char[8192];
        try
        {
            int bound = Math.Min(units, PayloadUnits + 1);
            for (int offset = 0; offset < bound; offset += block.Length)
            {
                int count = Math.Min(block.Length, bound - offset);
                Marshal.Copy(data + offset * sizeof(char), block, 0, count);
                int end = Array.IndexOf(block, '\0', 0, count);
                if (end >= 0) return Marshal.PtrToStringUni(data, offset + end);
            }
            return null;
        }
        finally { Array.Clear(block); }
    }

    [DllImport("user32.dll")] private static extern bool OpenClipboard(nint owner);
    [DllImport("user32.dll")] private static extern bool CloseClipboard();
    [DllImport("user32.dll")] private static extern nint GetClipboardData(uint format);
    [DllImport("kernel32.dll")] private static extern nuint GlobalSize(nint memory);
    [DllImport("kernel32.dll")] private static extern nint GlobalLock(nint memory);
    [DllImport("kernel32.dll")] private static extern bool GlobalUnlock(nint memory);
}

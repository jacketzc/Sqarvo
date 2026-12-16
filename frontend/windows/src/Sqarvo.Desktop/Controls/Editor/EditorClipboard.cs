using System.Runtime.InteropServices;

namespace Sqarvo.Desktop.Controls.Editor;

internal static class EditorClipboard
{
    internal const int Limit = 32 * 1024;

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
            int units = (int)Math.Min(GlobalSize(handle) / 2, (nuint)Limit + 1);
            if (units == 0) return null;
            nint data = GlobalLock(handle);
            if (data == 0) throw new ExternalException();
            try
            {
                string text = Marshal.PtrToStringUni(data, units);
                int end = text.IndexOf('\0');
                return end < 0 ? null : text[..end];
            }
            finally { GlobalUnlock(handle); }
        }
        finally { CloseClipboard(); }
    }

    [DllImport("user32.dll")] private static extern bool OpenClipboard(nint owner);
    [DllImport("user32.dll")] private static extern bool CloseClipboard();
    [DllImport("user32.dll")] private static extern nint GetClipboardData(uint format);
    [DllImport("kernel32.dll")] private static extern nuint GlobalSize(nint memory);
    [DllImport("kernel32.dll")] private static extern nint GlobalLock(nint memory);
    [DllImport("kernel32.dll")] private static extern bool GlobalUnlock(nint memory);
}

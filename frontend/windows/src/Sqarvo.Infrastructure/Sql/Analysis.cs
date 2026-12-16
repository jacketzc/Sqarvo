using System.Runtime.InteropServices;
using System.Text;

namespace Sqarvo.Infrastructure.Sql;

/// <summary>ABI v1. Only resolved statement ranges may be submitted for execution.</summary>
internal static class Analysis
{
    private const string Library = "sqarvo_windows_sql_analysis.dll";
    private static readonly UTF8Encoding Utf8 = new(false, true);
    private const int ShortBuffer = 4;

    internal sealed class Refusal(int status) : Exception($"SQL analysis refused ({status})")
    {
        public int Status { get; } = status;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct SpanResult { internal nuint Start, Length; }

    [DllImport(Library, ExactSpelling = true, CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.AssemblyDirectory | DllImportSearchPath.System32)]
    private static extern uint sqarvo_sql_abi_version();

    [DllImport(Library, ExactSpelling = true, CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.AssemblyDirectory | DllImportSearchPath.System32)]
    private static extern int sqarvo_sql_profile_from_driver(byte[] text, nuint length, out uint profile);

    [DllImport(Library, ExactSpelling = true, CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.AssemblyDirectory | DllImportSearchPath.System32)]
    private static extern int sqarvo_sql_profile_from_maria_mode(byte[] text, nuint length, out uint profile);

    [DllImport(Library, ExactSpelling = true, CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.AssemblyDirectory | DllImportSearchPath.System32)]
    private static extern int sqarvo_sql_current_statement(byte[] text, nuint length, uint profile,
        nuint caret, out SpanResult range);

    [DllImport(Library, ExactSpelling = true, CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.AssemblyDirectory | DllImportSearchPath.System32)]
    private static extern int sqarvo_sql_format_ddl(byte[] text, nuint length, uint profile,
        [Out] byte[]? output, nuint capacity, out nuint written);

    private static byte[] Encode(string text)
    {
        if (text.Length > 65536 || Utf8.GetByteCount(text) > 65536) throw new Refusal(3);
        return Utf8.GetBytes(text);
    }

    private static void Check(int status)
    {
        if (status != 0) throw new Refusal(status);
    }

    internal static uint Profile(string driver, string? observedMode = null)
    {
        if (sqarvo_sql_abi_version() != 1) throw new NotSupportedException("SQL analysis ABI mismatch");
        var id = Encode(driver);
        Check(sqarvo_sql_profile_from_driver(id, (nuint)id.Length, out uint profile));
        if (profile == 5 && observedMode != null)
        {
            var mode = Encode(observedMode);
            Check(sqarvo_sql_profile_from_maria_mode(mode, (nuint)mode.Length, out profile));
        }
        return profile;
    }

    internal static Range CurrentStatement(string original, string driver, string? observedMode, int caret)
    {
        var profile = Profile(driver, observedMode);
        var sql = Encode(original);
        if ((uint)caret > original.Length) throw new Refusal(14);
        Check(sqarvo_sql_current_statement(sql, (nuint)sql.Length, profile, (nuint)caret, out var result));
        if (result.Start > (nuint)original.Length || result.Length == 0 ||
            result.Length > (nuint)original.Length - result.Start)
            throw new Refusal(11);
        return new Range((int)result.Start, (int)(result.Start + result.Length));
    }

    // Display only. Null means retain the original text without any formatting.
    internal static string? FormatDdl(string original, string driver, string? observedMode)
    {
        try
        {
            var profile = Profile(driver, observedMode);
            var ddl = Encode(original);
            var length = (nuint)ddl.Length;
            if (sqarvo_sql_format_ddl(ddl, length, profile, null, 0, out var size) != ShortBuffer ||
                size is 0 or > 1048576) return null;
            var output = new byte[(int)size];
            Check(sqarvo_sql_format_ddl(ddl, length, profile, output, size, out var written));
            return written == size ? Utf8.GetString(output) : null;
        }
        catch (Exception error) when (error is Refusal or EncoderFallbackException or DecoderFallbackException)
        {
            return null;
        }
    }
}

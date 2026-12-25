using System.Text.Json;
using System.Text.Json.Nodes;
using Sqarvo.Core.Layout;

namespace Sqarvo.Infrastructure.Settings;

/// <summary>Optimistic v2 settings update. Stale windows may never replace a newer save.</summary>
public sealed class WindowSettings
{
    private const int Limit = 64 * 1024;
    private readonly string? path;
    private readonly byte[]? original;
    public PanelPreferences Panels { get; }
    public WindowGeometry? Geometry { get; private init; }
    public DisplayPreferences Display { get; private init; } = new();

    private WindowSettings(string? path, byte[]? original, PanelPreferences panels) =>
        (this.path, this.original, Panels) = (path, original, panels);

    public static Task<WindowSettings> OpenAsync() => Task.Run(() =>
    {
        var root = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        return string.IsNullOrWhiteSpace(root) ? new(null, null, new()) :
            Open(Path.Combine(root, "Sqarvo", "window.json"));
    });

    internal static Task<WindowSettings> OpenAsync(string path) => Task.Run(() => Open(path));

    private static byte[]? Read(string path)
    {
        try
        {
            if ((File.GetAttributes(path) & FileAttributes.ReparsePoint) != 0)
                throw new IOException("Unsupported settings file");
            using var stream = File.Open(path, FileMode.Open, FileAccess.Read, FileShare.Read);
            if (stream.Length is <= 0 or > Limit) throw new InvalidDataException();
            var bytes = new byte[stream.Length];
            stream.ReadExactly(bytes);
            return bytes;
        }
        catch (FileNotFoundException) { return null; }
        catch (DirectoryNotFoundException) { return null; }
    }

    private static JsonObject Parse(byte[]? bytes)
    {
        if (bytes == null) return new() { ["version"] = 2 };
        var input = bytes.AsSpan();
        if (input.StartsWith(EncodingPreamble)) input = input[EncodingPreamble.Length..];
        if (JsonNode.Parse(input) is not JsonObject obj ||
            obj["version"] is not JsonValue v || !v.TryGetValue<int>(out int version) || version != 2)
            throw new InvalidDataException();
        return obj;
    }

    private static ReadOnlySpan<byte> EncodingPreamble => System.Text.Encoding.UTF8.Preamble;

    private static bool Unavailable(Exception e) => e is IOException or InvalidDataException
        or UnauthorizedAccessException or JsonException or ArgumentException or InvalidOperationException;

    private static WindowSettings Open(string path)
    {
        try
        {
            var bytes = Read(path);
            var obj = Parse(bytes);
            bool Shown(string key) => obj[key] is not JsonValue value ||
                !value.TryGetValue<bool>(out bool shown) || shown;
            double? Width(string key) => obj[key] is JsonValue value &&
                value.TryGetValue<int>(out int width) && width > 0 ? width : null;
            string? Text(string key) => obj[key] is JsonValue value && value.TryGetValue<string>(out var s) ? s : null;
            int? Number(string key) => obj[key] is JsonValue value && value.TryGetValue<int>(out int n) ? n : null;
            return new(path, bytes, new(Shown("sidebar_shown"), Shown("inspector_shown"),
                Width("last_sidebar_width"), Width("last_inspector_width")))
            {
                Geometry = Number("window_x") is int x && Number("window_y") is int y &&
                    Number("window_width") is int width && width > 0 &&
                    Number("window_height") is int height && height > 0
                    ? new(x, y, width, height, obj["maximized"] is JsonValue m &&
                        m.TryGetValue<bool>(out bool maximized) && maximized) : null,
                Display = DisplayReader.FromFields(Text("theme"), Text("tier"), Text("language"))
            };
        }
        catch (Exception e) when (Unavailable(e)) { return new(null, null, new()); }
    }

    public Task<bool> SaveAsync(DisplayPreferences display, PanelPreferences panels,
        WindowGeometry? geometry = null) => Task.Run(() =>
    {
        if (path == null) return false;
        try
        {
            var obj = Parse(original);
            obj["theme"] = display.Theme;
            obj["tier"] = display.Tier;
            obj["language"] = display.Language;
            if (geometry != null)
            {
                obj["window_x"] = geometry.X;
                obj["window_y"] = geometry.Y;
                obj["window_width"] = geometry.Width;
                obj["window_height"] = geometry.Height;
                obj["maximized"] = geometry.Maximized;
            }
            obj["sidebar_shown"] = panels.Navigation;
            obj["inspector_shown"] = panels.Inspector;
            void SetWidth(string key, double? value)
            {
                if (value == null) obj.Remove(key);
                else obj[key] = value.Value;
            }
            SetWidth("last_sidebar_width", panels.NavigationWidth);
            SetWidth("last_inspector_width", panels.InspectorWidth);
            var output = JsonSerializer.SerializeToUtf8Bytes(obj);
            if (output.Length > Limit) return false;
            var directory = Directory.CreateDirectory(Path.GetDirectoryName(path)!);
            if ((directory.Attributes & FileAttributes.ReparsePoint) != 0) return false;
            using var gate = new FileStream(path + ".wpf-lock", FileMode.CreateNew, FileAccess.Write,
                FileShare.None, 1, FileOptions.DeleteOnClose);
            var current = Read(path);
            if (original == null ? current != null : current == null || !current.AsSpan().SequenceEqual(original))
                return false;
            var temporary = path + "." + Guid.NewGuid().ToString("N");
            using var stream = File.Open(temporary, FileMode.CreateNew, FileAccess.Write, FileShare.None);
            try
            {
                stream.Write(output);
                stream.Flush(true);
                stream.Dispose();
                if (original == null) File.Move(temporary, path);
                else File.Replace(temporary, path, null);
                return true;
            }
            finally
            {
                stream.Dispose();
                File.Delete(temporary);
            }
        }
        catch (Exception e) when (Unavailable(e)) { return false; }
    });
}

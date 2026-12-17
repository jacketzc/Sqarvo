using System;
using System.IO;
using System.Linq;
using System.Text.Json;
using System.Threading.Tasks;
using Sqarvo.Core.Layout;

namespace Sqarvo.Infrastructure.Settings;

/// <summary>Read only the v2 presentation fields. Never migrate or rewrite previous installs.</summary>
public static class DisplayReader
{
    public static Task<DisplayPreferences> LoadAsync(string[] arguments) =>
        SelectAsync(arguments, () => Task.Run(async () =>
        {
            string root = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
            if (string.IsNullOrWhiteSpace(root)) return new DisplayPreferences();
            return await ReadAsync(Path.Join(root, "Sqarvo", "window.json")).ConfigureAwait(false);
        }));

    internal static async Task<DisplayPreferences> SelectAsync(string[] arguments,
        Func<Task<DisplayPreferences>> load)
    {
        string? Option(string prefix) =>
            arguments.LastOrDefault(a => a.StartsWith(prefix, StringComparison.Ordinal))?[prefix.Length..];
        var theme = Option("--theme=");
        var language = Option("--lang=");
        var tier = Option("--qa-tier=");
        if (theme is not ("dark" or "light" or "system")) theme = null;
        if (language is not ("zh" or "en" or "system")) language = null;
        if (tier is not ("compact" or "comfortable" or "large")) tier = null;
        if (theme != null && language != null && tier != null) return new(theme, tier, language);
        var saved = await load().ConfigureAwait(false);
        return new(theme ?? saved.Theme, tier ?? saved.Tier, language ?? saved.Language);
    }

    internal static async Task<DisplayPreferences> ReadAsync(string path)
    {
        try
        {
            const int limit = 64 * 1024;
            using var stream = File.Open(path, FileMode.Open, FileAccess.Read, FileShare.Read | FileShare.Delete);
            if (stream.Length is <= 0 or > limit) return new();
            var bytes = new byte[stream.Length];
            await stream.ReadExactlyAsync(bytes).ConfigureAwait(false);
            var offset = bytes.AsSpan().StartsWith(new byte[] { 0xef, 0xbb, 0xbf }) ? 3 : 0;
            using var document = JsonDocument.Parse(bytes.AsMemory(offset), new() { MaxDepth = 16 });
            var root = document.RootElement;
            if (root.ValueKind != JsonValueKind.Object || !root.TryGetProperty("version", out var version) ||
                version.ValueKind != JsonValueKind.Number || !version.TryGetInt32(out int schema) || schema != 2)
                return new();

            string? Read(string key) => root.TryGetProperty(key, out var value) &&
                value.ValueKind == JsonValueKind.String ? value.GetString() : null;

            return FromFields(Read("theme"), Read("tier"), Read("language"));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return new();
        }
    }

    internal static DisplayPreferences FromFields(string? theme, string? tier, string? language) =>
        new(theme is "light" or "system" ? theme : "dark",
            tier is "comfortable" or "large" ? tier : "compact",
            language is "zh" or "en" ? language : "system");
}

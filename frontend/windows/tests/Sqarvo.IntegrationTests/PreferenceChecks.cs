using Sqarvo.Core.Layout;
using Sqarvo.Infrastructure.Settings;

internal static class PreferenceChecks
{
    public static async Task RunAsync()
    {
        var options = new[] { "--theme=light", "--lang=en", "--qa-tier=comfortable" };
        var selected = await DisplayReader.SelectAsync(options, () =>
            throw new InvalidOperationException("Persisted preferences accessed with explicit display options"));
        if (selected != new DisplayPreferences("light", "comfortable", "en"))
            throw new InvalidOperationException("Explicit presentation");
        var fallback = await DisplayReader.SelectAsync(["--lang=zh", "--theme=wrong"],
            () => Task.FromResult(selected));
        if (fallback != selected with { Language = "zh" })
            throw new InvalidOperationException("Partial display preferences");
        var folder = Directory.CreateTempSubdirectory("sqarvo-display-");
        string path = Path.Combine(folder.FullName, "window.json");
        try
        {
            if (await DisplayReader.ReadAsync(path) != new DisplayPreferences())
                throw new InvalidOperationException("Missing display preferences");
            foreach (var invalid in new[] { "{", "null", "[]", "{\"version\":3,\"theme\":\"light\"}",
                "{\"version\":2,\"tier\":-1,\"theme\":\"invalid\"}", new string('x', 70000) })
            {
                await File.WriteAllTextAsync(path, invalid);
                if (await DisplayReader.ReadAsync(path) != new DisplayPreferences() ||
                    await File.ReadAllTextAsync(path) != invalid)
                    throw new InvalidOperationException("Invalid preference fallback");
            }
            const string valid = """
                {"version":2,"theme":"light","tier":"large","language":"zh","unrelated":42}
                """;
            await File.WriteAllTextAsync(path, valid);
            var preferences = await DisplayReader.ReadAsync(path);
            if (preferences != new DisplayPreferences("light", "large", "zh") ||
                preferences.ResolveLanguage("fr") != "zh" ||
                new DisplayPreferences().ResolveLanguage("zh-Hans") != "zh" ||
                new DisplayPreferences().ResolveLanguage("ja") != "en" ||
                await File.ReadAllTextAsync(path) != valid)
                throw new InvalidOperationException("Read-only preference compatibility");
            Console.WriteLine("PASS display preferences, locale fallback and unchanged input");
        }
        finally
        {
            File.Delete(path);
            folder.Delete();
        }
    }
}

using Sqarvo.Infrastructure.Settings;

/// <summary>Window tests can only open a temporary, per-run settings file.</summary>
public sealed class GeometryFixture
{
    private readonly string path = Path.Combine(Directory.CreateTempSubdirectory("sqarvo-geometry-").FullName, "window.json");

    public Task<WindowSettings> ReadAsync() => WindowSettings.OpenAsync(path);
}

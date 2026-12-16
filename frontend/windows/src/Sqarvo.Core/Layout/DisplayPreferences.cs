namespace Sqarvo.Core.Layout;

public sealed record DisplayPreferences(string Theme = "dark", string Tier = "compact",
    string Language = "system")
{
    public string ResolveLanguage(string uiCulture) => Language switch
    {
        "zh" or "en" => Language,
        _ => uiCulture.StartsWith("zh", StringComparison.OrdinalIgnoreCase) ? "zh" : "en"
    };
}

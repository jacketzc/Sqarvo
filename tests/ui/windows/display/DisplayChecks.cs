using System;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Threading;
using Sqarvo.Core.Layout;
using Sqarvo.Desktop.Display;

// Non-interactive resource contracts for shell.menu, shell.theme, shell.density,
// shell.toolbar.new_query. No window, user settings, backend or visual assertions.
internal static class DisplayChecks
{
    private static int passed;

    private static void Check(bool condition, string step)
    {
        if (!condition) throw new InvalidOperationException(step);
        passed++;
    }

    [STAThread]
    private static int Main()
    {
        try
        {
            Run(new Application());
            Console.WriteLine($"Display checks PASS ({passed})");
            return 0;
        }
        catch (Exception error)
        {
            Console.Error.WriteLine($"Display checks FAIL after {passed}: {error}");
            return 1;
        }
    }

    private static void Run(Application app)
    {
        var unrelated = new ResourceDictionary { ["fixture"] = "preserved" };
        app.Resources.MergedDictionaries.Add(unrelated);
        var area = new Rect(0, 0, 4096, 4096);
        bool contrast = false;
        string culture = "zh-CN";
        DisplayService Start(DisplayPreferences prefs) =>
            new(app, prefs, () => area, () => contrast, () => culture);

        using var display = Start(new("bad", "bad", "bad"));
        var owner = app.Resources.MergedDictionaries[^1];
        int dictionaryCount = app.Resources.MergedDictionaries.Count;
        Check(display.Preferences == new DisplayPreferences(), "invalid preferences use defaults");
        Check(display.Language == "zh" && display.EffectiveTheme == "dark", "initial resolution");
        // Give detached controls a local resource owner so WPF invalidates references
        // without a Window in Application.Windows.
        var panel = new StackPanel();
        panel.Resources.MergedDictionaries.Add(app.Resources);
        var first = new Button();
        var second = new Button();
        panel.Children.Add(first);
        panel.Children.Add(second);
        foreach (var button in new[] { first, second })
        {
            display.BindIcon(button, "action.new_query", "shell.toolbar_new_query", "shell.tooltip_new_query");
        }
        Check(first.Content is TextBlock && first.Content != second.Content, "distinct glyph instances");
        Check(AutomationProperties.GetName(first) == "新建查询", "localized accessible name");
        var oldTip = first.ToolTip;
        int changes = 0;
        display.Changed += (_, _) => changes++;
        display.SetLanguage("en");
        Check(AutomationProperties.GetName(first) == "New Query" && first.ToolTip is string &&
            !Equals(first.ToolTip, oldTip), "live name and tooltip");
        Check(display.Text("missing.label") == "missing.label", "missing key fallback");
        Check(display.Text("tabs.close_body_dirty", 1) != display.Text("tabs.close_body_dirty", 2),
            "singular lookup");
        display.SetLanguage("en");
        Check(changes == 1, "idempotent switch");
        display.SetLanguage("system");
        Check(display.Language == "zh", "system Chinese");
        culture = "fr-FR";
        display.RefreshSystem();
        Check(display.Language == "en", "system language changed");
        display.SetLanguage("zh");
        display.RefreshSystem();
        Check(display.Language == "zh", "explicit language survives system change");

        foreach (var tier in new[] { "comfortable", "large", "compact" })
        {
            var oldIcon = first.Content;
            Check(display.TrySetTier(tier) && (string)app.FindResource("tier.id") == tier, "tier " + tier);
            Check(first.Content is TextBlock && first.Content != oldIcon && first.Content != second.Content,
                "live icon replacement");
            Check(app.FindResource("action.refresh") is Viewbox &&
                app.FindResource("inspector.collapsed") is Viewbox &&
                app.FindResource("inspector.expanded") is Viewbox &&
                app.FindResource("brand.logo") is Viewbox, "vector keys");
            VerifyGlyphs(owner.MergedDictionaries[0]);
        }
        var medium = display.MinimumWorkArea("comfortable");
        area = new Rect(new Point(), medium);
        display.RefreshSystem();
        Check(display.CanUseTier("comfortable") && !display.CanUseTier("large"), "work area guard");
        Check(!display.TrySetTier("large") && display.Preferences.Tier == "compact", "refuse oversize");
        Check(display.TrySetTier("comfortable"), "inclusive work area boundary");
        area = new Rect(0, 0, 1, 1);
        display.RefreshSystem();
        Check((string)app.FindResource("tier.id") == "compact", "shrink fallback");

        display.SetTheme("light");
        Check(display.EffectiveTheme == "light", "light mode");
        display.RequestTheme("dark");
        display.RequestTheme("system");
        display.RequestTheme("dark");
        Check(display.EffectiveTheme == "light", "theme command returns before native switch");
        app.Dispatcher.Invoke(() => { }, DispatcherPriority.ApplicationIdle);
        Check(display.EffectiveTheme == "dark", "latest theme wins");
        display.SetTheme("light");
        contrast = true;
        int beforeRefresh = changes;
        display.QueueRefresh();
        display.QueueRefresh();
        app.Dispatcher.Invoke(() => { }, DispatcherPriority.ApplicationIdle);
        Check(changes == beforeRefresh + 1, "coalesced notifications");
        Check(display.HighContrast && display.EffectiveTheme == "system", "high contrast override");
#pragma warning disable WPF0001 // Verify selection of the actual native mode.
        Check(app.ThemeMode == ThemeMode.System, "native high contrast override");
#pragma warning restore WPF0001
        display.SetTheme("dark");
        Check(display.Preferences.Theme == "dark" && display.EffectiveTheme == "system", "retain choice");
        contrast = false;
        display.RefreshSystem();
        Check(display.EffectiveTheme == "dark", "restore after high contrast");
#pragma warning disable WPF0001
        Check(app.ThemeMode == ThemeMode.Dark, "native mode restored");
#pragma warning restore WPF0001
        display.SetTheme("system");
        Check(display.EffectiveTheme == "system" && !display.HighContrast, "follow system");
        Check(app.FindResource("display.foreground") is Brush &&
            app.FindResource("display.background") is Brush, "theme resource availability");
        Check(app.Windows.Count == 0, "no windows");
        Check(app.Resources.MergedDictionaries.Count == dictionaryCount &&
            owner.MergedDictionaries.Count == 2, "bounded dictionary count");
        display.QueueRefresh();
        display.Dispose();
        app.Dispatcher.Invoke(() => { }, DispatcherPriority.ApplicationIdle);
        Check(app.TryFindResource("tier.id") == null && Equals(app.FindResource("fixture"), "preserved"),
            "only owned dictionaries removed");
        area = new Rect(new Point(), medium);
        using var fallback = Start(new(Tier: "large"));
        Check(fallback.Preferences.Tier == "comfortable", "startup fallback by one tier");
    }

    // DESIGN §3.3. Verify availability of the mapped Windows glyphs, never their appearance.
    private static void VerifyGlyphs(ResourceDictionary catalog)
    {
        int count = 0;
        foreach (string key in catalog.Keys)
        {
            if (catalog[key] is not TextBlock glyph) continue;
            var face = new Typeface(glyph.FontFamily, glyph.FontStyle, glyph.FontWeight, glyph.FontStretch);
            if (!face.TryGetGlyphTypeface(out var font) ||
                !font.CharacterToGlyphMap.TryGetValue(char.ConvertToUtf32(glyph.Text, 0), out ushort id) || id == 0)
                throw new InvalidOperationException("Missing system glyph for " + key);
            count++;
        }
        Check(count > 0, "generated glyph mappings");
    }
}

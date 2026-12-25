using System.ComponentModel;
using System.Diagnostics;
using System.Globalization;
using System.Runtime.CompilerServices;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Markup;
using System.Windows.Media;
using System.Windows.Threading;
using Microsoft.Win32;
using Sqarvo.Core.Layout;

[assembly: InternalsVisibleTo("Sqarvo.DisplayChecks")]

namespace Sqarvo.Desktop.Display;

/// <summary>
/// One UI-thread owner of the application's generated catalogs. Construct after
/// DisplayReader and before creating the shell. All changes are in memory.
/// Supply the current monitor's logical work area and call RefreshSystem on
/// monitor/DPI changes. Dispose on the UI thread when retiring this owner.
/// </summary>
public sealed class DisplayService : IDisposable
{
    private readonly Application app;
    private readonly Func<Rect> workArea;
    private readonly Func<bool> highContrast;
    private readonly Func<string> uiCulture;
    private readonly ResourceDictionary resources = new();
    private readonly Dictionary<string, ResourceDictionary> tiers = new();
    private readonly ResourceDictionary surfaces = new()
    {
        Source = new Uri("/Sqarvo;component/Display/Surfaces.xaml", UriKind.Relative)
    };
    // docs/ui-specification/design-principles.md, shared Sqarvo palette.
    private sealed record Palette(Brush Deep, Brush Mid, Brush Soft, Brush OnSoft)
    {
        public Brush NavigationHover { get; } = Hover(Soft);

        private static Brush Hover(Brush soft)
        {
            var brush = soft.Clone();
            brush.Opacity = 0.55;
            brush.Freeze();
            return brush;
        }
    }
    private static readonly Palette Light = new(Brand(0x5B, 0x32, 0x56), Brand(0xA6, 0x6F, 0xA0),
        Brand(0xD8, 0xB7, 0xD3), Brushes.Black);
    private static readonly Palette Dark = new(Brand(0x7A, 0x45, 0x6F), Brand(0xB9, 0x8A, 0xB2),
        Brand(0x4A, 0x2E, 0x45), Brand(0xF3, 0xE7, 0xEF));

    private static Brush Brand(byte r, byte g, byte b)
    {
        var brush = new SolidColorBrush(Color.FromRgb(r, g, b));
        brush.Freeze();
        return brush;
    }
    private int refreshPending;
    private string? requestedTheme;
    private bool disposed;

    public DisplayPreferences Preferences { get; private set; }
    public string Language { get; private set; } = "";
    public string EffectiveTheme { get; private set; } = "";
    public bool HighContrast { get; private set; }

    /// <summary>Re-read menu state, work area availability and any non-dynamic values.</summary>
    public event EventHandler? Changed;

    public DisplayService(Application app, DisplayPreferences preferences, Func<Rect>? workArea = null)
        : this(app, preferences, workArea ?? (() => SystemParameters.WorkArea),
            () => SystemParameters.HighContrast, () => CultureInfo.CurrentUICulture.Name)
    {
    }

    internal DisplayService(Application app, DisplayPreferences preferences, Func<Rect> workArea,
        Func<bool> highContrast, Func<string> uiCulture)
    {
        app.VerifyAccess();
        this.app = app;
        this.workArea = workArea;
        this.highContrast = highContrast;
        this.uiCulture = uiCulture;
        Preferences = new(
            preferences.Theme is "light" or "system" ? preferences.Theme : "dark",
            preferences.Tier is "large" or "comfortable" ? preferences.Tier : "compact",
            preferences.Language is "zh" or "en" ? preferences.Language : "system");

        ApplyTier(FittingTier(Preferences.Tier));
        resources["display.monoFamily"] = new FontFamily("Cascadia Mono, Consolas, Microsoft YaHei UI");
        ApplyLanguage(Preferences.Language);
        ApplyTheme(Preferences.Theme);
        app.Resources.MergedDictionaries.Add(resources);
        app.Exit += OnExit;
        SystemParameters.StaticPropertyChanged += OnParametersChanged;
        SystemEvents.UserPreferenceChanged += OnPreferenceChanged;
    }

    private static ResourceDictionary Catalog(string name) => new()
    {
        Source = new Uri($"/Sqarvo;component/Generated/{name}.xaml", UriKind.Relative)
    };

    private ResourceDictionary Tier(string tier)
    {
        if (tier is not ("compact" or "comfortable" or "large"))
            throw new ArgumentOutOfRangeException(nameof(tier));
        if (!tiers.TryGetValue(tier, out var catalog))
            tiers.Add(tier, catalog = Catalog($"Resources.{tier}"));
        return catalog;
    }

    public Size MinimumWorkArea(string tier)
    {
        VerifyAccess();
        var catalog = Tier(tier);
        return new Size((double)catalog["min_window_width"], (double)catalog["min_window_height"]);
    }

    public bool CanUseTier(string tier)
    {
        var minimum = MinimumWorkArea(tier);
        var area = workArea();
        return area.Width >= minimum.Width && area.Height >= minimum.Height;
    }

    private string FittingTier(string tier)
    {
        while (tier != "compact" && !CanUseTier(tier))
        {
            Trace.TraceInformation("Density {0} exceeds the logical work area", tier);
            tier = tier == "large" ? "comfortable" : "compact";
        }
        return tier;
    }

    private void ApplyTier(string tier)
    {
        var catalogs = resources.MergedDictionaries;
        if (catalogs.Count == 0) catalogs.Add(Tier(tier));
        else if (Preferences.Tier != tier) catalogs[0] = Tier(tier);
        Preferences = Preferences with { Tier = tier };
    }

    public bool TrySetTier(string tier)
    {
        VerifyAccess();
        if (tier is not ("compact" or "comfortable" or "large")) return false;
        if (tier == Preferences.Tier) return true;
        if (!CanUseTier(tier))
        {
            Trace.TraceInformation("Rejected density {0} outside the logical work area", tier);
            return false;
        }
        ApplyTier(tier);
        Changed?.Invoke(this, EventArgs.Empty);
        return true;
    }

    public void SetLanguage(string language)
    {
        VerifyAccess();
        if (language is not ("zh" or "en" or "system"))
            throw new ArgumentOutOfRangeException(nameof(language));
        if (language == Preferences.Language) return;
        ApplyLanguage(language);
        Changed?.Invoke(this, EventArgs.Empty);
    }

    private void ApplyLanguage(string language)
    {
        var next = Preferences with { Language = language };
        string resolved = next.ResolveLanguage(uiCulture());
        if (Language != resolved)
        {
            var catalog = Catalog($"Strings.{resolved}");
            if (Language == "") resources.MergedDictionaries.Add(catalog);
            else resources.MergedDictionaries[1] = catalog;
            Language = resolved;
            resources["display.language"] = XmlLanguage.GetLanguage(resolved == "zh" ? "zh-CN" : "en");
            resources["display.fontFamily"] = new FontFamily(resolved == "zh"
                ? "Microsoft YaHei UI, Segoe UI Variable, Segoe UI"
                : "Segoe UI Variable, Segoe UI, Microsoft YaHei UI");
        }
        Preferences = next;
    }

    /// <summary>Look up a template. Select the one.* variant before named interpolation.</summary>
    public string Text(string key, long? count = null)
    {
        VerifyAccess();
        var strings = resources.MergedDictionaries[1];
        if (count == 1 && strings["one." + key] is string singular) return singular;
        return strings[key] as string ?? key;
    }

    /// <summary>Bind an icon-only host. Each content lookup creates a separate generated element.</summary>
    public void BindIcon(ContentControl host, string iconKey, string nameKey, string? tooltipKey = null)
    {
        VerifyAccess();
        if (resources.MergedDictionaries[0][iconKey] is not FrameworkElement)
            throw new ArgumentException("Unknown icon", nameof(iconKey));
        var strings = resources.MergedDictionaries[1];
        if (!strings.Contains(nameKey) || (tooltipKey != null && !strings.Contains(tooltipKey)))
            throw new ArgumentException("Unknown accessible name or tooltip key");
        host.SetResourceReference(ContentControl.ContentProperty, iconKey);
        host.SetResourceReference(AutomationProperties.NameProperty, nameKey);
        host.SetResourceReference(FrameworkElement.ToolTipProperty, tooltipKey ?? nameKey);
    }

    // Let MenuItem finish routing Click and closing its popup before WPF rebuilds
    // Fluent resources. Collapse multiple requests arriving in the same dispatcher turn.
    internal void RequestTheme(string theme)
    {
        VerifyAccess();
        bool pending = requestedTheme != null;
        requestedTheme = theme;
        if (pending) return;
        app.Dispatcher.InvokeAsync(() =>
        {
            var latest = requestedTheme;
            requestedTheme = null;
            if (!disposed && !app.Dispatcher.HasShutdownStarted && latest != null)
                SetTheme(latest);
        }, DispatcherPriority.Background);
    }

    public void SetTheme(string theme)
    {
        VerifyAccess();
        if (theme is not ("dark" or "light" or "system"))
            throw new ArgumentOutOfRangeException(nameof(theme));
        if (theme == Preferences.Theme) return;
        ApplyTheme(theme);
        Changed?.Invoke(this, EventArgs.Empty);
    }

    // On opaque workspace surfaces, resolve the secondary ink once in sRGB.
    // This keeps glyph coverage independent of the brush opacity. Moving fills
    // (search, hover and selection) keep their own live foreground roles.
    private static Brush SecondaryOn(Brush ink, Brush background)
    {
        if (ink is not SolidColorBrush text ||
            background is not SolidColorBrush { Opacity: 1, Color.A: 255 } surface)
            return ink;
        var alpha = text.Opacity * text.Color.A / byte.MaxValue;
        byte Blend(byte fg, byte bg) => (byte)Math.Round(bg + (fg - bg) * alpha);
        var color = Color.FromRgb(Blend(text.Color.R, surface.Color.R),
            Blend(text.Color.G, surface.Color.G), Blend(text.Color.B, surface.Color.B));
        var brush = new SolidColorBrush(color);
        brush.Freeze();
        return brush;
    }

    private void ApplyTheme(string theme)
    {
        HighContrast = highContrast();
        EffectiveTheme = HighContrast ? "system" : theme;
        // Native Fluent owns controls and high contrast. Keep its experimental
        // theme setter here so templates never have to infer the effective system theme.
#pragma warning disable WPF0001
        var mode = EffectiveTheme switch
        {
            "light" => ThemeMode.Light,
            "system" => ThemeMode.System,
            _ => ThemeMode.Dark
        };
        if (app.ThemeMode != mode) app.ThemeMode = mode;
#pragma warning restore WPF0001
        Preferences = Preferences with { Theme = theme };
        Brush Token(string fluentKey, Brush systemBrush) =>
            HighContrast ? systemBrush : app.TryFindResource(fluentKey) as Brush ?? systemBrush;
        void Put(string key, object value)
        {
            if (!Equals(resources[key], value)) resources[key] = value;
        }
        var foreground = Token("TextFillColorPrimaryBrush", SystemColors.WindowTextBrush);
        var background = Token("ApplicationBackgroundBrush", SystemColors.WindowBrush);
        bool dark = EffectiveTheme == "dark" || EffectiveTheme == "system" &&
            background is SolidColorBrush surface && surface.Color.G < 128;
        var palette = dark ? Dark : Light;
        var primary = HighContrast ? SystemColors.HighlightBrush : palette.Deep;
        var selected = HighContrast ? SystemColors.HighlightBrush : palette.Mid;
        var onAccent = HighContrast ? SystemColors.HighlightTextBrush : Brushes.White;
        Put("display.foreground", foreground);
        Put("display.secondary", Token("TextFillColorSecondaryBrush", SystemColors.WindowTextBrush));
        var scheme = dark ? "dark." : "light.";
        Brush Surface(string role, Brush system) => HighContrast ? system : (Brush)surfaces[scheme + role];
        var canvas = Surface("workspace", SystemColors.WindowBrush);
        var panel = Surface("panel", SystemColors.WindowBrush);
        Put("display.background", canvas);
        Put("display.surface", panel);

        // Scope these roles to workspace controls. Menus, editors, dialogs and the
        // navigation selection keep their native and brand resources.
        var body = Surface("body", SystemColors.WindowTextBrush);
        Put("workspace.title", Surface("title", SystemColors.WindowTextBrush));
        Put("workspace.body", body);
        var secondary = Surface("secondary", SystemColors.WindowTextBrush);
        Put("workspace.secondary", secondary);
        Put("workspace.panelSecondary", HighContrast ? secondary : SecondaryOn(secondary, panel));
        Put("workspace.canvasSecondary", HighContrast ? secondary : SecondaryOn(secondary, canvas));
        Put("workspace.header", Surface("panel", SystemColors.ControlBrush));
        var separator = Surface("separator", SystemColors.WindowTextBrush);
        Put("workspace.separator", separator);
        // Linux theme.rs keeps the separator intact in high contrast and softens
        // only the data grid. Never mutate the brush shared by panes and toolbars.
        var gridLine = separator;
        if (!HighContrast)
        {
            gridLine = separator.Clone();
            gridLine.Opacity *= 0.65;
            gridLine.Freeze();
        }
        Put("workspace.gridLine", gridLine);
        Put("workspace.hover", Surface("hover", SystemColors.ControlBrush));
        Put("workspace.pressed", Surface("pressed", SystemColors.HighlightBrush));
        Put("workspace.tabSelected", Surface("tabSelected", SystemColors.HighlightBrush));
        Put("workspace.layoutSelected", Surface("layoutSelected", SystemColors.HighlightBrush));
        Put("workspace.segmentTrack", Surface("segmentTrack", SystemColors.WindowBrush));
        Put("workspace.segmentSelected", Surface("tabSelected", SystemColors.HighlightBrush));
        Put("workspace.onSelected", Surface("title", SystemColors.HighlightTextBrush));

        Put("display.muted", Token("TextFillColorTertiaryBrush", SystemColors.WindowTextBrush));
        Put("display.disabled", Token("TextFillColorDisabledBrush", SystemColors.GrayTextBrush));
        Put("display.border", Token("DividerStrokeColorDefaultBrush", SystemColors.WindowTextBrush));
        Put("display.accent", selected);
        Put("brand.primary", primary);
        Put("brand.onAccent", onAccent);
        Put("brand.onMid", HighContrast ? SystemColors.HighlightTextBrush : Brushes.Black);
        Put("brand.hover", HighContrast ? SystemColors.HighlightBrush : palette.Soft);
        Put("brand.onHover", HighContrast ? SystemColors.HighlightTextBrush : palette.OnSoft);
        Put("objects.selected", HighContrast ? SystemColors.HighlightBrush : palette.Soft);
        Put("objects.onSelected", HighContrast ? SystemColors.HighlightTextBrush :
            dark ? palette.OnSoft : body);
        // Navigation has distinct focus-within and hover states. Keep editor and grid
        // selection tokens independent of the tree's active/inactive transitions.
        Put("navigation.hover", HighContrast ? SystemColors.ControlBrush : palette.NavigationHover);
        Put("navigation.onHover", HighContrast ? SystemColors.ControlTextBrush : foreground);
        Put("navigation.inactive", HighContrast ? SystemColors.InactiveSelectionHighlightBrush : palette.Soft);
        Put("navigation.onInactive", HighContrast ? SystemColors.InactiveSelectionHighlightTextBrush :
            dark ? palette.OnSoft : foreground);
        Put("navigation.onActive", HighContrast ? SystemColors.HighlightTextBrush :
            dark ? surfaces[scheme + "workspace"] : Brushes.White);
        Put("display.neutral", Token("ControlFillColorDefaultBrush", SystemColors.ControlBrush));
        Put("display.hover", Token("SubtleFillColorSecondaryBrush", SystemColors.ControlLightBrush));
        Put("brand.pane", HighContrast ? SystemColors.HighlightBrush :
            Token("SubtleFillColorTertiaryBrush", SystemColors.ControlDarkBrush));
        Put("brand.onPane", HighContrast ? SystemColors.HighlightTextBrush : foreground);
        Put("display.online", Token("SystemFillColorSuccessBrush", foreground));
        Put("display.dirty", Token("SystemFillColorCautionBrush", foreground));
        foreach (var role in new[] { "sql.keyword", "sql.string", "sql.number", "sql.comment", "sql.function" })
            Put(role, HighContrast ? foreground : resources.MergedDictionaries[0][(dark ? "dark." : "light.") + role]);
        Put("display.highContrast", HighContrast);
        Put("display.alwaysShowFocus", HighContrast || SystemParameters.KeyboardCues);
    }

    public void RefreshSystem()
    {
        VerifyAccess();
        ApplyTier(FittingTier(Preferences.Tier));
        ApplyLanguage(Preferences.Language);
        ApplyTheme(Preferences.Theme);
        Changed?.Invoke(this, EventArgs.Empty);
    }

    private void OnParametersChanged(object? sender, PropertyChangedEventArgs args)
    {
        if (args.PropertyName is null or "" or nameof(SystemParameters.HighContrast)
            or nameof(SystemParameters.KeyboardCues) or nameof(SystemParameters.WorkArea)) QueueRefresh();
    }

    private void OnPreferenceChanged(object sender, UserPreferenceChangedEventArgs args) => QueueRefresh();

    // SystemEvents may run off-thread. Let WPF finish replacing its Fluent
    // resources before looking up aliases, coalescing bursts of notifications.
    internal void QueueRefresh()
    {
        if (app.Dispatcher.HasShutdownStarted || Interlocked.Exchange(ref refreshPending, 1) != 0) return;
        app.Dispatcher.InvokeAsync(() =>
        {
            Interlocked.Exchange(ref refreshPending, 0);
            if (!disposed && !app.Dispatcher.HasShutdownStarted) RefreshSystem();
        }, DispatcherPriority.Background);
    }

    private void VerifyAccess()
    {
        app.VerifyAccess();
        ObjectDisposedException.ThrowIf(disposed, this);
    }

    private void OnExit(object sender, ExitEventArgs args) => Dispose();

    public void Dispose()
    {
        app.VerifyAccess();
        if (disposed) return;
        disposed = true;
        SystemEvents.UserPreferenceChanged -= OnPreferenceChanged;
        SystemParameters.StaticPropertyChanged -= OnParametersChanged;
        app.Exit -= OnExit;
        app.Resources.MergedDictionaries.Remove(resources);
        Changed = null;
    }
}

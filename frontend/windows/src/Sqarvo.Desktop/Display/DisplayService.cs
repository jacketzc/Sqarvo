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
    private int refreshPending;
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

    public void SetTheme(string theme)
    {
        VerifyAccess();
        if (theme is not ("dark" or "light" or "system"))
            throw new ArgumentOutOfRangeException(nameof(theme));
        if (theme == Preferences.Theme) return;
        ApplyTheme(theme);
        Changed?.Invoke(this, EventArgs.Empty);
    }

    private void ApplyTheme(string theme)
    {
        HighContrast = highContrast();
        EffectiveTheme = HighContrast ? "system" : theme;
        // The native WPF 10 Fluent setter is experimental. Keep it behind this
        // boundary so system mode stays native and no color table is duplicated.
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
        resources["display.foreground"] = Token("TextFillColorPrimaryBrush", SystemColors.WindowTextBrush);
        resources["display.background"] = Token("ApplicationBackgroundBrush", SystemColors.WindowBrush);
        resources["display.disabled"] = Token("TextFillColorDisabledBrush", SystemColors.GrayTextBrush);
        resources["display.accent"] = Token("AccentFillColorDefaultBrush", SystemColors.HighlightBrush);
        resources["display.border"] = Token("ControlStrokeColorDefaultBrush", SystemColors.WindowTextBrush);
        resources["display.highContrast"] = HighContrast;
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
            or nameof(SystemParameters.WorkArea)) QueueRefresh();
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

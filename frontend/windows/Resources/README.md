# Windows resource catalog

Run from the repository root with Python 3.11 or later.

```powershell
python -B frontend/windows/Resources/generate_resources.py --out <build-dir>/WindowsResources.g.h
python -B -m unittest discover -s frontend/windows/Resources
```

Omit `--out` to validate the sources without writing a header. Keep the
generated header in the build directory. The catalog has no application runtime
dependency on Python, GTK, or .NET.

The C++17 header exposes `sqarvo::resources::metrics`, `find_icon(id)`, and
`text(language, key, singular)`. Index tier arrays with the matching `Density`
value. Metrics are logical DIPs and ratios as recorded in the shared source.
Text is UTF-8 and preserves named interpolation placeholders. The app selects
the locale and applies interpolation.

Registered project icons come from the shared icon registry and reference the
original bytes embedded in the header. DESIGN §3 supplements the registry
through `icons.windows.toml`. The Queries create command uses
`objects.create`. Inspector expansion uses `inspector.collapsed` and
`inspector.expanded`. Each `Icon` carries its SVG variants or its Segoe Fluent
Icons glyph and the metric for its display slot. The app supplies the hit target
and uses shared localized text for tooltips and accessible names.

The header exposes WinUI brush keys for foreground, disabled foreground,
control fill, and dividers. The fill and divider keys follow the PoC's native
ThemeResource usage. The app resolves brushes from the active theme, handles
system and high-contrast settings, and applies the foreground brush to SVG
paint while retaining geometry, fill rules, and strokes. The SVG entries
include their original paint values and require this adapter. App integration,
packaging and interactive verification belong to the follow-up.

Run the unit tests from an MSVC developer shell to include the compile-time
byte regression under `/W4 /WX`. For a local SVG and installed Segoe Fluent
Icons character-map check, run
`./frontend/windows/Resources/Test-WindowsResourceAssets.ps1`.

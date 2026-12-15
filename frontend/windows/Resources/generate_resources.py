"""Generate the Windows C++ resource catalog using the shared build inputs."""

import argparse
import math
import os
from pathlib import Path
import re
import sys
import tempfile
import tomllib
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "tools"))
from l10n_gen import L10nError, load_entries

TIERS = ("compact", "comfortable", "large")
VARIANTS = (16, 20, 24)
SVG = "{http://www.w3.org/2000/svg}svg"
# DESIGN section 3.2 entries outside the shared icon registry.
REQUIRED_EXTRA_SVG_IDS = {
    "designer.delete",
    "designer.ddl_preview",
    "designer.save",
    "inspector.collapsed",
    "inspector.expanded",
}


def read_toml(path):
    with path.open("rb") as source:
        return tomllib.load(source)


def cpp_bytes(data):
    parts = ['"']
    after_hex_escape = False
    for byte in data:
        character = chr(byte)
        if 32 <= byte <= 126 and character not in '"\\':
            # Hex escapes consume all following hex digits in the same token.
            if after_hex_escape and character in "0123456789abcdefABCDEF":
                parts.append('" "')
            parts.append(character)
            after_hex_escape = False
        else:
            parts.append(f"\\x{byte:02x}")
            after_hex_escape = True
    parts.append('"')
    return "".join(parts)


def cpp_string(value):
    return cpp_bytes(value.encode("utf-8"))


def svg_literal(path):
    data = path.read_bytes()
    if ET.fromstring(data).tag != SVG:
        raise ValueError(f"{path}: expected an SVG document")
    return cpp_bytes(data)


def load_icons(spec, art, windows):
    artwork = {}
    seen = set()
    glyphs = windows["glyph"]
    for entry in read_toml(spec)["icon"]:
        key, source = entry["id"], entry["linux"]
        if key in seen:
            raise ValueError(f"duplicate icon ID: {key}")
        seen.add(key)
        if source.startswith("sqarvo-"):
            artwork[key] = re.sub(r"-16(?=-symbolic$)", "-{size}", source)
        elif key not in glyphs:
            raise ValueError(f"missing approved Windows glyph: {key}")

    extra_svg = windows.get("extra_svg", {})
    missing = REQUIRED_EXTRA_SVG_IDS - extra_svg.keys()
    if missing:
        raise ValueError(f"missing required Windows SVG mapping: {', '.join(sorted(missing))}")
    for key, source in extra_svg.items():
        if key in seen:
            raise ValueError(f"extra SVG duplicates registered icon: {key}")
        artwork[key] = source
    if artwork.keys() & glyphs.keys():
        raise ValueError("conflicting SVG and glyph mappings")

    names = {}
    paths = {}
    for key, pattern in sorted(artwork.items()):
        variants = []
        for size in VARIANTS:
            name = pattern.replace("{size}", str(size)) + ".svg"
            if not re.fullmatch(r"[a-z0-9-]+\.svg", name):
                raise ValueError(f"{key}: invalid SVG basename {name}")
            if name not in paths:
                try:
                    paths[name] = svg_literal(art / name)
                except (OSError, ET.ParseError) as error:
                    raise ValueError(f"{key}: {name}: {error}") from error
            variants.append(name)
        names[key] = variants

    for key, (name, code) in glyphs.items():
        if not re.fullmatch(r"[A-Za-z][A-Za-z0-9]*", name) or not (
            type(code) is int and 0xE000 <= code <= 0xF8FF
        ):
            raise ValueError(f"{key}: invalid Segoe Fluent glyph")
    return names, paths, glyphs


def metric_lines(spec):
    document = read_toml(spec)
    tiers = document["tier"]
    meta = document["meta"]
    if (document["version"] != 1 or tuple(meta["available_tiers"]) != TIERS
            or set(tiers) != set(TIERS) or meta["default_tier"] not in TIERS):
        raise ValueError("unsupported metrics tier schema")

    keys = set(tiers[TIERS[0]]) - {"id", "label", "scale"}
    for tier in TIERS:
        if tiers[tier]["id"] != tier or set(tiers[tier]) != keys | {"id", "label", "scale"}:
            raise ValueError(f"invalid metric keys for {tier}")
    lines = ["namespace metrics {", "using TierRatios = std::array<double, 3>;"]
    lines.append(f'inline constexpr Density default_density = Density::{meta["default_tier"]};')
    for key in sorted(keys):
        values = [tiers[tier][key] for tier in TIERS]
        if not re.fullmatch(r"[a-z][a-z0-9_]*", key) or any(
            type(value) not in (int, float) or not math.isfinite(value)
            or not 0 <= value <= 2147483647 for value in values
        ):
            raise ValueError(f"invalid tier metric: {key}")
        value_type = "TierRatios" if any(type(value) is float for value in values) else "TierValues"
        lines.append(f"inline constexpr {value_type} {key}{{{', '.join(map(str, values))}}};")
    width, height = meta["layout_reference_window"]
    lines.append(f"inline constexpr std::array<int, 2> layout_reference_window{{{width}, {height}}};")
    lines.append("}")
    return keys, lines


def generate(root):
    spec = root / "docs/ui-specification"
    art = root / "frontend/linux/resources/icons"
    windows = read_toml(Path(__file__).with_name("icons.windows.toml"))
    icons, assets, glyphs = load_icons(spec / "icons.toml", art, windows)
    assets["sqarvo-logo.svg"] = svg_literal(root / "docs/assets/brand/sqarvo-logo.svg")
    keys, metrics = metric_lines(spec / "metrics.toml")
    sizes = windows["size_key"]
    if set(sizes) - (icons.keys() | glyphs.keys()) or set(sizes.values()) - keys:
        raise ValueError("invalid icon size mapping")
    lines = [
        "// Generated by generate_resources.py.",
        "#pragma once",
        "#include <array>",
        "#include <cstddef>",
        "#include <string_view>",
        "namespace sqarvo::resources {",
        "enum class Density { compact, comfortable, large };",
        "using TierValues = std::array<int, 3>;",
        "inline constexpr std::wstring_view fluent_font = L\"Segoe Fluent Icons\";",
        "enum class Theme { system, light, dark };",
        "inline constexpr Theme default_theme = Theme::dark;",
        "namespace theme_tokens {",
        "inline constexpr std::wstring_view foreground = L\"TextFillColorPrimaryBrush\";",
        "inline constexpr std::wstring_view foreground_disabled = L\"TextFillColorDisabledBrush\";",
        "inline constexpr std::wstring_view control_fill = L\"ControlFillColorDefaultBrush\";",
        "inline constexpr std::wstring_view divider = L\"DividerStrokeColorDefaultBrush\";",
        "}",
        *metrics,
        "struct Svg { std::string_view filename, bytes; };",
        "inline constexpr Svg svg_assets[] = {",
    ]
    asset_indices = {name: index for index, name in enumerate(sorted(assets))}
    for name in asset_indices:
        lines.append(f"    {{{cpp_string(name)}, {assets[name]}}},")
    lines.extend([
        "};",
        f'inline constexpr auto& logo = svg_assets[{asset_indices["sqarvo-logo.svg"]}];',
        "struct Icon {",
        "    std::string_view id;",
        "    std::array<const Svg*, 3> svg;",
        "    std::string_view glyph_name;",
        "    wchar_t glyph;",
        "    TierValues size;",
        "};",
        "inline constexpr Icon icons[] = {",
    ])
    for key in sorted(icons.keys() | glyphs.keys()):
        metric = sizes.get(key, "icon_box")
        if key in icons:
            pointers = ", ".join(f"&svg_assets[{asset_indices[name]}]" for name in icons[key])
            values = f"{{{pointers}}}, {{}}, 0"
        else:
            name, code = glyphs[key]
            values = f"{{}}, {cpp_string(name)}, 0x{code:04X}"
        lines.append(f"    {{{cpp_string(key)}, {values}, metrics::{metric}}},")
    lines.extend([
        "};",
        "constexpr const Icon* find_icon(std::string_view id) {",
        "    for (const auto& icon : icons) if (icon.id == id) return &icon;",
        "    return nullptr;",
        "}",
        "struct Text { std::string_view key, zh, en, en_one; };",
        "inline constexpr Text strings[] = {",
    ])
    for entry in load_entries(root / "l10n"):
        values = [entry.key, entry.zh, entry.en or "", entry.en_one or ""]
        lines.append("    {" + ", ".join(map(cpp_string, values)) + "},")
    lines.extend([
        "};",
        "enum class Language { zh, en };",
        "constexpr std::string_view text(Language language, std::string_view key, bool singular = false) {",
        "    for (const auto& entry : strings) {",
        "        if (entry.key != key) continue;",
        "        if (language == Language::en) {",
        "            if (singular && !entry.en_one.empty()) return entry.en_one;",
        "            if (!entry.en.empty()) return entry.en;",
        "        }",
        "        return entry.zh;",
        "    }",
        "    return key;",
        "}",
        "}",
        "",
    ])
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, help="generated C++ header")
    args = parser.parse_args()
    try:
        content = generate(ROOT)
        if args.out:
            args.out.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.NamedTemporaryFile(dir=args.out.parent, delete=False) as output:
                temporary = Path(output.name)
            try:
                temporary.write_bytes(content.encode("ascii"))
                os.replace(temporary, args.out)
            finally:
                temporary.unlink(missing_ok=True)
    except (OSError, ValueError, KeyError, TypeError, ET.ParseError, L10nError) as error:
        parser.exit(1, f"resources: {error}\n")
    print("PASS: Windows resource catalog validated")


if __name__ == "__main__":
    main()

"""Build WPF Page dictionaries from the checked-in catalogs (Python 3.11+).

Run before PrepareForBuild with --output-dir under IntermediateOutputPath.
Include the five files as WPF Page items in that target, after generation.
Merge one Resources.<tier>.xaml and one Strings.<language>.xaml at startup.
Use DynamicResource with the original metric and icon keys on density changes.
Icons are unshared elements for Content, inheriting the host's themed Foreground.
Use one.<key> for singular entries when present, then the normal catalog key.
"""

import argparse
import math
from pathlib import Path
import re
import sys
import tempfile
import tomllib
import xml.etree.ElementTree as ET

from svg_to_wpf import vector

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "tools"))
from l10n_gen import L10nError, load_entries

DENSITIES = ("compact", "comfortable", "large")
WINDOWS = Path(__file__).with_name("icons.windows.toml")
REQUIRED_ART = {"designer.delete", "designer.ddl_preview", "designer.save",
                "inspector.collapsed", "inspector.expanded"}
EXTRA_GLYPHS = {"layout.exit_focus", "tree.collapsed", "tree.expanded", "sort.ascending",
                "action.copy", "action.open_window", "action.back", "action.save", "mcp.protection"}


def read(path):
    with path.open("rb") as stream:
        return tomllib.load(stream)


def dictionary():
    return ET.Element("ResourceDictionary", {
        "xmlns": "http://schemas.microsoft.com/winfx/2006/xaml/presentation",
        "xmlns:x": "http://schemas.microsoft.com/winfx/2006/xaml",
        "xmlns:sys": "clr-namespace:System;assembly=mscorlib",
    })


def serialize(root):
    ET.indent(root)
    data = ET.tostring(root, encoding="utf-8", xml_declaration=True) + b"\n"
    # XML readers normalize literal CR to LF, including in localized strings.
    data = data.replace(b"\r", b"&#13;")
    ET.fromstring(data)
    return data


def string(resources, key, value):
    ET.SubElement(resources, "sys:String", {"x:Key": key, "xml:space": "preserve"}).text = value


def strings(entries, language):
    resources = dictionary()
    for entry in entries:
        text = (entry.en or entry.zh) if language == "en" else entry.zh
        string(resources, entry.key, text)
        if entry.has_plural:
            one = (entry.en_one or text) if language == "en" else text
            string(resources, "one." + entry.key, one)
    return resources


def icons(registry, windows):
    art = dict(windows["extra_svg"])
    glyphs = windows["glyph"]
    sizes = windows["size_key"]
    invalid = (art.keys() ^ REQUIRED_ART) | (EXTRA_GLYPHS - glyphs.keys())
    if invalid:
        raise ValueError(f"missing or unexpected DESIGN §3 icon: {sorted(invalid)}")
    seen = set()
    for entry in registry["icon"]:
        key, source = entry["id"], entry["linux"]
        if key in seen or key in art:
            raise ValueError(f"duplicate icon: {key}")
        seen.add(key)
        if source.startswith("sqarvo-"):
            art[key] = re.sub(r"-16(?=-symbolic$)", "-{size}", source)
        elif key not in glyphs:
            raise ValueError(f"{key}: no approved Windows glyph")
    invalid = (glyphs.keys() & art.keys()) | (glyphs.keys() - seen - EXTRA_GLYPHS)
    if invalid:
        raise ValueError(f"conflicting or unregistered Windows glyph: {sorted(invalid)}")
    if sizes.keys() - (art.keys() | glyphs.keys()):
        raise ValueError("size mapping for unknown icon")
    for key, (name, code) in glyphs.items():
        if not re.fullmatch(r"[A-Za-z][A-Za-z0-9]*", name) or not (
            type(code) is int and 0xE000 <= code <= 0xF8FF
        ):
            raise ValueError(f"{key}: invalid Segoe Fluent Icons mapping")
    return art, glyphs, sizes


def numeric(value):
    if type(value) not in (int, float) or not math.isfinite(value) or value < 0:
        raise ValueError(f"invalid metric {value!r}")
    return str(value)


def metrics(document, density):
    meta, tiers = document["meta"], document["tier"]
    if (document["version"] != 1 or tuple(meta["available_tiers"]) != DENSITIES
            or set(tiers) != set(DENSITIES) or meta["default_tier"] not in tiers):
        raise ValueError("unsupported metrics schema")
    values = tiers[density]
    if (values["id"] != density or values.keys() != tiers[DENSITIES[0]].keys()
            or values["scale"] <= 0):
        raise ValueError(f"inconsistent metrics: {density}")
    resources = dictionary()
    string(resources, "default_tier", meta["default_tier"])
    string(resources, "tier.id", density)
    string(resources, "tier.label", values["label"])
    width, height = meta["layout_reference_window"]
    ET.SubElement(resources, "Size", {"x:Key": "layout_reference_window"}).text = (
        numeric(width) + "," + numeric(height)
    )
    for key in ("mcp_dialog_width", "border_width_px_never_scaled"):
        ET.SubElement(resources, "sys:Double", {"x:Key": key}).text = numeric(meta[key])
    for key in sorted(values.keys() - {"id", "label"}):
        value = numeric(values[key])
        ET.SubElement(resources, "sys:Double", {"x:Key": key}).text = value
        # Preserve the R9 shell's Thickness keys without another size table.
        if key.startswith("gap_") or key == "inspector_gap":
            ET.SubElement(resources, "Thickness", {"x:Key": key + "_all"}).text = value
            ET.SubElement(resources, "Thickness", {"x:Key": key + "_end"}).text = "0,0," + value + ",0"
        if key in ("tab_radius", "radius_sm"):
            ET.SubElement(resources, "CornerRadius", {"x:Key": key + "_corners"}).text = value
        if key in ("tab_padding_h", "toolbar_padding_h", "gap_xs", "gap_sm"):
            ET.SubElement(resources, "Thickness", {"x:Key": key + "_horizontal"}).text = f"{value},0"
        if key.startswith("font_weight_"):
            ET.SubElement(resources, "FontWeight", {"x:Key": key + "_weight"}).text = value
    return resources


def add_icons(resources, root, values, catalog):
    art, glyphs, sizes = catalog
    folder = root / "frontend/linux/resources/icons"
    for key in sorted(art.keys() | glyphs.keys()):
        size_key = sizes.get(key, "icon_box")
        size = values[size_key]
        if type(size) is not int or size <= 0:
            raise ValueError(f"{key}: invalid size metric {size_key}")
        if key in art:
            # Variant numbers identify source files. Never synthesize an absent tier.
            name = art[key].replace("{size}", str(size)) + ".svg"
            if not re.fullmatch(r"[a-z0-9-]+\.svg", name):
                raise ValueError(f"{key}: invalid SVG basename {name}")
            element = vector(folder / name)
        else:
            _, code = glyphs[key]
            # TextBlock inherits the host's TextElement.Foreground.
            element = ET.Element("TextBlock", FontFamily="Segoe Fluent Icons",
                                 FontSize=str(size), Text=chr(code), TextAlignment="Center")
        # A UIElement can have only one parent. Each lookup needs its own instance.
        element.attrib.update({"x:Key": key, "x:Shared": "False",
                               "Width": str(size), "Height": str(size)})
        resources.append(element)
    logo = vector(root / "docs/assets/brand/sqarvo-logo.svg", brand=True)
    logo.attrib.update({"x:Key": "brand.logo", "x:Shared": "False"})
    resources.append(logo)


def generate(root=ROOT):
    spec = root / "docs/ui-specification"
    document = read(spec / "metrics.toml")
    catalog = icons(read(spec / "icons.toml"), read(WINDOWS))
    entries = load_entries(root / "l10n")
    outputs = {}
    text_keys = set()
    for language in ("zh", "en"):
        texts = strings(entries, language)
        keys = {e.attrib["x:Key"] for e in texts}
        if len(keys) != len(texts):
            raise ValueError("duplicate plural string key")
        text_keys.update(keys)
        outputs[f"Strings.{language}.xaml"] = serialize(texts)
    for tier in DENSITIES:
        resources = metrics(document, tier)
        for theme in ("light", "dark"):
            scheme = ET.parse(root / f"frontend/linux/resources/styles/sqarvo-sql-{theme}.xml")
            for color in scheme.findall("color"):
                name = color.attrib["name"].replace("sql_", "sql.")
                ET.SubElement(resources, "SolidColorBrush",
                              {"x:Key": f"{theme}.{name}", "Color": color.attrib["value"]})
        add_icons(resources, root, document["tier"][tier], catalog)
        keys = text_keys.copy()
        for item in resources:
            key = item.attrib["x:Key"]
            if key in keys:
                raise ValueError(f"duplicate resource: {key}")
            keys.add(key)
        outputs[f"Resources.{tier}.xaml"] = serialize(resources)
    return outputs


def write_if_changed(path, data):
    if path.is_file() and path.read_bytes() == data:
        return
    stream = tempfile.NamedTemporaryFile(dir=path.parent, delete=False)
    temp = Path(stream.name)
    try:
        with stream:
            stream.write(data)
        temp.replace(path)
    finally:
        temp.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", required=True, type=Path)
    parser.add_argument("--check", action="store_true", help="fail on stale or absent output")
    args = parser.parse_args()
    try:
        outputs = generate()
        if not args.check:
            args.output_dir.mkdir(parents=True, exist_ok=True)
        for name, content in outputs.items():
            path = args.output_dir / name
            if args.check:
                if path.read_bytes() != content:
                    raise ValueError(f"stale generated resource: {path}")
            else:
                write_if_changed(path, content)
        return 0
    except (OSError, ValueError, TypeError, KeyError, ET.ParseError, L10nError) as error:
        print(f"[wpf-resources] {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())

"""Resource structure and build integrity only. No window, screenshot or style tests."""

import csv
import hashlib
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

import generate_resources as gen
from svg_to_wpf import FOREGROUND, SVG, vector

W = "{http://schemas.microsoft.com/winfx/2006/xaml/presentation}"
X = "{http://schemas.microsoft.com/winfx/2006/xaml}"
SPEC = gen.ROOT / "docs/ui-specification"
ART = gen.ROOT / "frontend/linux/resources/icons"
THEME = gen.ROOT / "frontend/windows/resources/icons"


def resources(data):
    tree = ET.fromstring(data)
    assert tree.tag == W + "ResourceDictionary"
    result = {item.attrib[X + "Key"]: item for item in tree}
    assert len(result) == len(tree)
    return result


class CatalogTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.outputs = gen.generate()
        cls.registry = gen.read(SPEC / "icons.toml")
        cls.windows = gen.read(gen.WINDOWS)
        cls.metrics = gen.read(SPEC / "metrics.toml")

    def test_workspace_resource_keys(self):
        for tier in gen.DENSITIES:
            items = resources(self.outputs[f"Resources.{tier}.xaml"])
            for key in ("font_weight_title_weight", "font_weight_heading_weight",
                        "tab_radius_corners", "radius_sm_corners", "tab_padding_h_horizontal"):
                self.assertIn(key, items)
            for theme in ("dark", "light"):
                for role in ("keyword", "string", "number", "function", "comment"):
                    self.assertIn(f"{theme}.sql.{role}", items)

    def test_all_tiers_and_catalogs(self):
        self.assertEqual(set(self.outputs), {
            "Resources.compact.xaml", "Resources.comfortable.xaml", "Resources.large.xaml",
            "Strings.zh.xaml", "Strings.en.xaml",
        })
        entries = gen.load_entries(gen.ROOT / "l10n")
        for language in ("zh", "en"):
            texts = resources(self.outputs[f"Strings.{language}.xaml"])
            self.assertEqual(len(texts), len(entries) + sum(e.has_plural for e in entries))
            for e in entries:
                normal = e.zh if language == "zh" else e.en or e.zh
                self.assertEqual(texts[e.key].text, normal, e.key)
                if e.has_plural:
                    expected = e.zh if language == "zh" else e.en_one or normal
                    self.assertEqual(texts["one." + e.key].text, expected, e.key)
        for tier, values in self.metrics["tier"].items():
            items = resources(self.outputs[f"Resources.{tier}.xaml"])
            self.assertFalse(items.keys() & texts.keys())
            for key, value in values.items():
                if key in ("label", "id"):
                    self.assertEqual(items["tier." + key].text, value)
                else:
                    self.assertEqual(float(items[key].text), value, key)

    def test_complete_semantics_and_originals(self):
        # Derive the expected filenames independently of the Windows resolver.
        variants = {e["id"]: e["linux"].replace("-16-symbolic", "-{size}-symbolic")
                    for e in self.registry["icon"] if e["linux"].startswith("sqarvo-")}
        variants.update(self.windows["extra_svg"])
        self.assertEqual(len(variants), 33)
        assets = set()
        for tier, values in self.metrics["tier"].items():
            items = resources(self.outputs[f"Resources.{tier}.xaml"])
            self.assertIn("brand.logo", items)
            for key, pattern in variants.items():
                name = pattern.format(size=values["icon_box"]) + ".svg"
                assets.add(name)
                original = ET.parse(ART / name)
                icon = items[key]
                self.assertEqual(icon.attrib[X + "Shared"], "False")
                shapes = icon.findall(".//" + W + "Path")
                self.assertEqual(len(shapes), sum(e.tag in {SVG + "path", SVG + "rect",
                                                            SVG + "ellipse"} for e in original.iter()))
                expected = [e.attrib["d"] for e in original.iter(SVG + "path")]
                self.assertEqual([p.attrib["Data"].split(" ", 1)[1]
                                  for p in shapes if "Data" in p.attrib], expected, key)
            self.assertFalse(any(item.tag == W + "TextBlock" for item in items.values()))
        manifest = ET.parse(ART.parent / "icons.gresource.xml")
        self.assertEqual(assets, {Path(f.text).name for f in manifest.iter("file")})
        self.assertEqual(assets, {p.name for p in ART.glob("*.svg")})

    def test_adwaita_sources_and_contexts(self):
        with (THEME / "map.tsv").open(encoding="utf-8", newline="") as stream:
            rows = list(csv.DictReader(stream, delimiter="\t"))
        registry = {e["id"]: e["linux"] for e in self.registry["icon"]}
        self.assertEqual(len(rows), 73)
        self.assertEqual(len(registry), 62)
        self.assertTrue(registry.keys() <= {row["semantic_id_or_context"] for row in rows})
        registry["tree.group.functions"] = registry["object.function"]  # KindGroup::icon
        sources = {}
        originals = {}
        for row in rows:
            key, name = row["semantic_id_or_context"], row["linux_name"]
            if key in registry:
                self.assertEqual(name, registry[key], key)
            if not row["asset"].startswith("adwaita/"):
                self.assertEqual(row["asset"], f"frontend/linux/resources/icons/{name}.svg")
                continue
            self.assertEqual(row["asset"], f"adwaita/{name}.svg")
            path = THEME / row["asset"]
            self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), row["sha256"], name)
            originals[path] = ET.parse(path)
            if "context only" not in row["evidence"]:
                sources[key] = path
        self.assertEqual(len(originals), 31)
        self.assertEqual(set(originals), set((THEME / "adwaita").glob("*.svg")))
        self.assertEqual(len(sources), 41)
        # object_tree.search.box and objects_page.filter share the SearchEntry original.
        self.assertEqual(sources["action.search"], THEME / "adwaita/system-search-symbolic.svg")
        sources["inspector.fullscreen"] = sources["action.open_window"]
        sources["inspector.primary_key"] = THEME / "adwaita/dialog-password-symbolic.svg"
        for path, original in originals.items():
            # Including context-only assets, which do not introduce resource keys.
            paths = vector(path).findall(".//Path")
            self.assertEqual(len(paths), len(list(original.iter(SVG + "path"))))
        for tier in gen.DENSITIES:
            items = resources(self.outputs[f"Resources.{tier}.xaml"])
            vectors = {key for key, item in items.items() if item.tag == W + "Viewbox"}
            self.assertEqual(vectors, registry.keys() | gen.REQUIRED_ART | gen.EXTRA_ADWAITA | {"brand.logo"})
            for key, path in sources.items():
                icon = items[key]
                self.assertEqual(icon.tag, W + "Viewbox", key)
                self.assertEqual(icon.attrib[X + "Shared"], "False", key)
                paths = icon.iter(W + "Path")
                expected = originals[path].iter(SVG + "path")
                for shape, source in zip(paths, expected, strict=True):
                    rule = "F0" if source.get("fill-rule") == "evenodd" else "F1"
                    self.assertEqual(shape.attrib["Data"], f"{rule} {source.attrib['d']}", key)
                    self.assertEqual(shape.get("Opacity"), source.get("fill-opacity"), key)
                    self.assertEqual(shape.get("Fill"), FOREGROUND, key)

    def test_language_fallback_and_xml_roundtrip(self):
        with tempfile.TemporaryDirectory() as temp:
            source = Path(temp) / "shell.toml"
            source.write_text('[[entry]]\nkey="shell.example"\nzh=" {n}  <&>\\n\\r "\n'
                              'en=""\nstatus="pending_en"\n', encoding="utf-8")
            entries = gen.load_entries(Path(temp))
            data = gen.serialize(gen.strings(entries, "en"))
            self.assertEqual(resources(data)["shell.example"].text, " {n}  <&>\n\r ")

    def test_missing_variant_does_not_fall_back(self):
        def read_vector(path, **kwargs):
            if path.name == missing:
                raise FileNotFoundError(missing)
            return vector(path, **kwargs)

        for missing in ("sqarvo-phase3-object-create-20-symbolic.svg", "pan-down-symbolic.svg",
                        "system-search-symbolic.svg"):
            with patch.object(gen, "vector", read_vector), self.assertRaisesRegex(FileNotFoundError, missing):
                gen.generate()

    def test_incomplete_mapping_or_metric_is_rejected(self):
        for group, key in (("extra_svg", "designer.save"), ("extra_adwaita", "inspector.fullscreen"),
                           ("extra_adwaita", "action.copy"), ("extra_adwaita", "action.search")):
            windows = gen.read(gen.WINDOWS)
            del windows[group][key]
            with self.assertRaises(ValueError):
                gen.icons(self.registry, windows)
        windows = gen.read(gen.WINDOWS)
        windows["extra_adwaita"]["action.copy"] = "../edit-copy-symbolic"
        with self.assertRaises(ValueError):
            gen.icons(self.registry, windows)
        with self.assertRaises(ValueError):
            gen.icons({"icon": self.registry["icon"] * 2}, self.windows)
        for bad in (float("nan"), -1, True, "unknown"):
            doc = gen.read(SPEC / "metrics.toml")
            doc["tier"]["large"]["icon_box"] = bad
            with self.assertRaises(ValueError):
                gen.metrics(doc, "large")
        doc = gen.read(SPEC / "metrics.toml")
        del doc["tier"]["comfortable"]["icon_box"]
        with self.assertRaises(ValueError):
            gen.metrics(doc, "comfortable")

    def test_unhandled_svg_fails_with_filename(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "sample.svg"
            for child in ('<use href="#icon"/>', '<path d="M0 0" opacity=".1"/>',
                          '<path fill-rule="unknown" d="M1 2"/>', '<title>empty</title>',
                          '<g transform="scale(2)"><path d="M0 0"/></g>',
                          '<g transform=""><path d="M0 0"/></g>',
                          '<path fill-opacity="NaN" d="M0 0"/>',
                          '<path fill-opacity="inf" d="M0 0"/>',
                          '<path fill-opacity="-0.1" d="M0 0"/>',
                          '<path fill-opacity="1.1" d="M0 0"/>',
                          '<path fill-opacity="0.4" fill="none" d="M0 0"/>',
                          '<g stroke="black"><path fill-opacity="0.4" d="M0 0"/></g>'):
                path.write_text('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 2 2">'
                                + child + '</svg>', encoding="utf-8")
                with self.assertRaisesRegex(ValueError, "sample.svg"):
                    vector(path)

    def test_plain_group_inherits_paint_and_keeps_opacity_local(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "sample.svg"
            path.write_text(
                '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 2 2">'
                '<g transform="translate(1,1)" stroke="black"><g stroke="none" fill-rule="evenodd">'
                '<path fill-opacity="0" d="M0 0"/><path d="M1 0"/>'
                '<path fill-opacity="1" d="M1 1"/></g></g></svg>', encoding="utf-8")
            icon = vector(path)
            self.assertEqual(len(icon.findall(".//TranslateTransform")), 1)
            shapes = icon.findall(".//Path")
            self.assertEqual([p.get("Opacity") for p in shapes], ["0", None, "1"])
            self.assertTrue(all(p.get("Data").startswith("F0 ") for p in shapes))
            self.assertFalse(any("Opacity" in g.attrib for g in icon.iter("Canvas")))

    def test_svg_inheritance_and_wpf_geometry_encoding(self):
        # Check translation of a synthetic document, independent of product styling.
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "sample.svg"
            path.write_text(
                '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10" '
                'stroke="black" fill="none"><ellipse cx="3" cy="4" rx="1" ry="2"/>'
                '<path d="M1 1L4 5"/><g transform="translate(-2,1)" stroke="none" fill="black">'
                '<path fill-rule="evenodd" d="M1 0H2Z"/><rect x="1" y="2" width="2" height="4"/>'
                '</g></svg>', encoding="utf-8")
            icon = vector(path)
            ellipse, line, polygon, rect = icon.findall(".//Path")
            self.assertIsNotNone(ellipse.find("Path.Data/EllipseGeometry"))
            self.assertIsNotNone(rect.find("Path.Data/RectangleGeometry"))
            self.assertIsNotNone(icon.find(".//TranslateTransform"))
            for shape in (ellipse, line):
                self.assertEqual(shape.attrib["Stroke"], FOREGROUND)
                self.assertNotIn("Fill", shape.attrib)
            for shape in (polygon, rect):
                self.assertEqual(shape.attrib["Fill"], FOREGROUND)
                self.assertNotIn("Stroke", shape.attrib)
            self.assertEqual(line.attrib["Data"], "F1 M1 1L4 5")
            self.assertEqual(polygon.attrib["Data"], "F0 M1 0H2Z")

    def test_cli_is_reproducible_and_check_is_read_only(self):
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp) / "generated pages"
            cmd = [sys.executable, "-B", "-X", "utf8", gen.__file__, "--output-dir", str(folder)]
            subprocess.run(cmd, cwd=temp, check=True)
            for name, data in self.outputs.items():
                self.assertEqual((folder / name).read_bytes(), data)
            subprocess.run(cmd + ["--check"], cwd=temp, check=True)
            stale = folder / "Strings.en.xaml"
            stale.write_bytes(b"old")
            check = subprocess.run(cmd + ["--check"], cwd=temp, capture_output=True)
            self.assertEqual(check.returncode, 1)
            self.assertIn(b"stale", check.stderr)
            self.assertEqual(stale.read_bytes(), b"old")


if __name__ == "__main__":
    unittest.main()

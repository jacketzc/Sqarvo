import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from generate_resources import ROOT, cpp_bytes, load_icons, read_toml


class ResourcesTest(unittest.TestCase):
    def setUp(self):
        self.spec = ROOT / "docs/ui-specification/icons.toml"
        self.art = ROOT / "frontend/linux/resources/icons"
        self.mapping = read_toml(Path(__file__).with_name("icons.windows.toml"))

    def test_approved_sources(self):
        icons, assets, glyphs = load_icons(self.spec, self.art, self.mapping)
        self.assertEqual(icons["objects.create"], [
            f"sqarvo-phase3-object-create-{size}-symbolic.svg" for size in (16, 20, 24)
        ])
        self.assertEqual(icons["inspector.collapsed"], ["inspector-chevron-right-symbolic.svg"] * 3)
        self.assertEqual(icons["inspector.expanded"], ["inspector-chevron-down-symbolic.svg"] * 3)
        self.assertIn("sqarvo-data-stop-symbolic.svg", assets)
        self.assertEqual(glyphs["tab.objects"], ["GridView", 0xF0E2])
        self.assertEqual(glyphs["action.new_query"], ["PageAdd", 0xEA1A])

    def test_missing_real_variant_is_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            for path in self.art.glob("*.svg"):
                if path.name != "sqarvo-phase3-object-create-20-symbolic.svg":
                    (Path(temp) / path.name).write_bytes(path.read_bytes())
            with self.assertRaisesRegex(ValueError, r"objects.create: .*create-20-symbolic.svg"):
                load_icons(self.spec, Path(temp), self.mapping)

    def test_missing_required_supplemental_svg_is_rejected(self):
        del self.mapping["extra_svg"]["designer.save"]
        with self.assertRaisesRegex(ValueError, r"missing required Windows SVG mapping: designer\.save"):
            load_icons(self.spec, self.art, self.mapping)

    def test_unmapped_system_icon_is_rejected(self):
        del self.mapping["glyph"]["object.table"]
        with self.assertRaisesRegex(ValueError, "missing approved Windows glyph: object.table"):
            load_icons(self.spec, self.art, self.mapping)

    def test_byte_literal_has_explicit_escape_boundaries(self):
        self.assertEqual(
            cpp_bytes(b'\x00' + "\u4e2d".encode("utf-8") + b'89aF"\\\r\n'),
            r'"\x00\xe4\xb8\xad" "89aF\x22\x5c\x0d\x0a"',
        )

    @unittest.skipUnless(shutil.which("cl.exe"), "requires the MSVC developer shell")
    def test_msvc_preserves_exact_bytes(self):
        data = b"".join(bytes([value]) + b"89aF" for value in range(256))
        expected = ", ".join(map(str, data))
        with tempfile.TemporaryDirectory() as temp:
            source = Path(temp) / "bytes.cpp"
            source.write_text(
                f"constexpr char actual[] = {cpp_bytes(data)};\n"
                f"constexpr unsigned char expected[] = {{{expected}}};\n"
                "static_assert(sizeof(actual) == sizeof(expected) + 1);\n"
                "constexpr bool same_bytes() {\n"
                "    for (decltype(sizeof(expected)) i = 0; i < sizeof(expected); ++i) {\n"
                "        if (static_cast<unsigned char>(actual[i]) != expected[i]) return false;\n"
                "    }\n"
                "    return actual[sizeof(expected)] == 0;\n"
                "}\n"
                "static_assert(same_bytes());\n",
                encoding="ascii",
            )
            subprocess.run(
                ["cl.exe", "/nologo", "/utf-8", "/W4", "/WX", "/std:c++20",
                 "/EHsc", "/Zs", source.name],
                cwd=temp,
                check=True,
            )

    def test_cli_emits_reproducible_header(self):
        script = Path(__file__).with_name("generate_resources.py")
        with tempfile.TemporaryDirectory() as temp:
            outputs = [Path(temp) / name for name in ("first.h", "second.h")]
            for output in outputs:
                subprocess.run([sys.executable, "-B", str(script), "--out", str(output)], check=True)
            header = outputs[0].read_bytes()
            self.assertEqual(header, outputs[1].read_bytes())
            self.assertIn(b"inline constexpr TierValues icon_box{16, 20, 24};", header)
            self.assertRegex(header, rb'"view\.detail_toggle", [^\r\n]+metrics::table_bottom_icon\}')


if __name__ == "__main__":
    unittest.main()

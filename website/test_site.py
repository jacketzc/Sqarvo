"""Offline build checks. All release data here is synthetic."""

import io
import json
import re
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from urllib.error import HTTPError

import build

TAG = "v1.2.3.4"
DEB = "sqarvo_1.2.3.4_amd64.deb"
TAR = "sqarvo-1.2.3.4-linux-x86_64.tar.gz"


def fixture(*names):
    return {
        "tag_name": TAG, "draft": False, "prerelease": False,
        "assets": [
            {"name": name, "state": "uploaded", "size": 42,
             "browser_download_url": f"{build.RELEASES}/download/{TAG}/{name}"}
            for name in names
        ],
    }


class SiteTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(dir=build.HERE)
        self.addCleanup(temp.cleanup)
        self.out = Path(temp.name) / "site"

    def render(self, data):
        build.build(self.out, data)
        return (self.out / "index.html").read_text()

    def test_stable(self):
        page = self.render(fixture(DEB, DEB + ".sha256", TAR, TAR + ".sha256"))
        for name in (DEB, TAR):
            for suffix in ("", ".sha256"):
                self.assertIn(f'href="{build.RELEASES}/download/{TAG}/{name}{suffix}"', page)
            self.assertIn(f"sha256sum -c {name}.sha256", page)
        self.assertNotIn("sqarvo-bin", page)
        self.assertIn("Windows", page)
        self.assertNotIn("{{", page)
        self.assertNotIn("data:image", page)
        self.assertNotIn('src="https:', page)
        self.assertEqual((self.out / "sqarvo-logo.svg").read_bytes(),
                         (build.ASSETS / "brand/sqarvo-logo.svg").read_bytes())

    def test_channels_are_independent(self):
        page = self.render(fixture(DEB, TAR, TAR + ".sha256"))
        self.assertNotIn(DEB, page)
        self.assertIn(TAR, page)

    def test_static_resources(self):
        page = self.render(None)
        images = re.findall(r'data-(?:en|zh)-(?:dark|light)="([^"]+)"', page)
        self.assertEqual(len(images), 8)
        self.assertEqual(set(images), {path.name for path in self.out.glob("*.png")})
        for href in re.findall(r'(?:src|href)="([^"]+)"', page):
            if href.startswith("#"):
                self.assertRegex(page, rf'id="?{re.escape(href[1:])}"?[ >]')
            elif not href.startswith("https://github.com/jacketzc/Sqarvo"):
                self.assertNotIn("/", href)
                self.assertTrue((self.out / href).is_file())

    @patch("build.urlopen")
    def test_latest(self, request):
        request.return_value = io.BytesIO(json.dumps(fixture()).encode())
        self.assertEqual(build.latest(), fixture())
        request.assert_called_once_with(build.API + "/latest", timeout=20)
        for error in (TimeoutError(), HTTPError(build.API, 403, "rate limit", {}, None)):
            request.side_effect = error
            with self.assertRaises(type(error)):
                build.latest()

    @patch("build.urlopen")
    def test_missing_latest_needs_confirmation(self, request):
        for entries in ([], [fixture() | {"prerelease": True}], [fixture()]):
            response = io.BytesIO(json.dumps(entries).encode())
            response.headers = {}
            request.side_effect = [HTTPError(build.API, 404, "missing", {}, None), response]
            if fixture() in entries:
                with self.assertRaises(ValueError):
                    build.latest()
            else:
                self.assertIsNone(build.latest())

    def test_no_assets(self):
        for data in (None, fixture(), fixture(DEB), fixture("sqarvo_1.0_amd64.deb")):
            with self.subTest(data=data), tempfile.TemporaryDirectory(dir=build.HERE) as tmp:
                self.out = Path(tmp) / "site"
                page = self.render(data)
                self.assertIn("No verified Linux packages", page)
                self.assertIn("/releases/tag/nightly", page)
                self.assertNotIn("sha256sum", page)

    def test_bad_metadata_aborts(self):
        for changes in ({"draft": True}, {"prerelease": True}, {"tag_name": "nightly"},
                        {"tag_name": "v1.2-rc1"}, {"assets": None}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.render(fixture() | changes)
        for changes in ({"browser_download_url": "https://example.org/file"},
                        {"state": "starter"}, {"size": 0}):
            data = fixture(DEB, DEB + ".sha256")
            data["assets"][0].update(changes)
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.render(data)
        self.assertFalse(self.out.exists())

    def test_language_and_theme_fallbacks(self):
        source = self.out.parent / "shots"
        source.mkdir()
        for name in ("linux-main-window-dark.png", "s01-en-dark.png", "s01-zh-dark.png"):
            (source / name).touch()
            self.assertEqual(build.screenshot(source, "s01", "zh", "dark"), name)
        self.assertEqual(build.screenshot(source, "s01", "en", "dark"), "s01-en-dark.png")
        with self.assertRaises(FileNotFoundError):
            build.screenshot(source, "s02", "en", "light")


if __name__ == "__main__":
    unittest.main()

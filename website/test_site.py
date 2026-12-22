"""Offline build checks. All release data here is synthetic."""

import html
import io
import subprocess
import tarfile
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
            self.assertIn(f"pkg={name};", page)
        self.assertNotIn("sqarvo-bin", page)
        self.assertIn("Windows", page)
        self.assertNotIn("{{", page)
        self.assertNotIn("data:image", page)
        self.assertNotIn('src="https:', page)
        self.assertEqual((self.out / "sqarvo-logo.svg").read_bytes(),
                         (build.ASSETS / "brand/sqarvo-logo.svg").read_bytes())

    def test_deb_download(self):
        page = self.render(fixture(DEB, DEB + ".sha256"))
        self.assertIn(f'href="{build.RELEASES}/download/{TAG}/{DEB}" data-cn="下载 .deb">Download .deb</a>', page)
        self.assertIn(f'href="{build.RELEASES}/download/{TAG}/{DEB}.sha256"', page)
        self.assertNotIn('Download .tar.gz', page)
        self.assertNotIn('sqarvo-bin', page)

    def test_download_commands(self):
        page = self.render(fixture(DEB, DEB + ".sha256", TAR, TAR + ".sha256"))
        commands = [html.unescape(code) for code in re.findall(r"<code>(.*?)</code>", page)]
        self.assertEqual(len(commands), 2)
        self.assertIn("Bash", page)
        self.assertIn("Sqarvo-1.2.3.4-portable/sqarvo-1.2.3.4-linux-x86_64/bin/sqarvo-desktop", page)
        for package, command in zip((DEB, TAR), commands):
            self.exercise_command(package, command)

    def test_readme_commands(self):
        root = build.HERE.parent
        examples = []
        for name in ("README.md", "README.zh-CN.md", "packaging/linux/README.md"):
            blocks = re.findall(r"```bash\n(.*?)\n```", (root / name).read_text(), re.S)
            deb, = [block for block in blocks if 'pkg="sqarvo_$' in block]
            examples.append(deb)
        self.assertEqual(examples, [examples[0]] * 3)
        self.exercise_command(DEB, re.sub(r"^version=[0-9.]+", "version=" + TAG[1:], examples[0]))
        portable, = [block for block in blocks if 'pkg="sqarvo-$' in block]
        self.exercise_command(TAR, re.sub(r"^version=[0-9.]+", "version=" + TAG[1:], portable))

    def exercise_command(self, package, command):
        with tempfile.TemporaryDirectory(prefix="downloads with spaces ") as tmp:
            work = Path(tmp)
            # Only the tools under test and the recording sudo stub are reachable.
            for tool in ("sha256sum", "cmp", "mkdir", "tar", "gzip"):
                (work / tool).symlink_to("/usr/bin/" + tool)
            sudo = work / "sudo"
            sudo.write_text('#!/bin/sh\necho "$@" >> installed\n')
            sudo.chmod(0o755)
            marker = work / "installed"
            dest = work / "Sqarvo-1.2.3.4-portable"
            pkg = work / package
            manifest = work / (package + ".sha256")
            payload = work / "fixture"
            payload.write_bytes(b"synthetic")
            entry = "sqarvo-1.2.3.4-linux-x86_64/bin/sqarvo-desktop"
            if package == TAR:
                with tarfile.open(pkg, "w:gz") as archive:
                    archive.add(payload, arcname=entry)
            else:
                pkg.write_bytes(b"synthetic")
            valid = subprocess.check_output(["sha256sum", package], cwd=work)
            other = subprocess.check_output(["sha256sum", "fixture"], cwd=work)

            def run(ok=False):
                result = subprocess.run(["/bin/bash", "-c", command], cwd=work,
                                        env={"PATH": tmp}, capture_output=True, timeout=10)
                self.assertEqual(result.returncode == 0, ok, result)
                if not ok:
                    self.assertTrue(result.stderr)
                    self.assertFalse(marker.exists())

            for bad in (None, b"", other, valid + other, valid.rstrip(), valid.replace(b"  ", b" "),
                        b"0" * 64 + valid[64:]):
                with self.subTest(package=package, manifest=bad):
                    if bad is not None:
                        manifest.write_bytes(bad)
                    run()
                    self.assertFalse(dest.exists())
            manifest.write_bytes(valid)
            moved = pkg.rename(work / "missing")
            run()
            self.assertFalse(dest.exists())
            moved.rename(pkg)
            if package == DEB:
                run(ok=True)
                self.assertEqual(marker.read_text(), f"apt install ./{DEB}\n")
                return
            dest.write_bytes(b"keep")
            run()
            self.assertEqual(dest.read_bytes(), b"keep")
            dest.unlink()
            dest.mkdir()
            run()
            self.assertEqual(list(dest.iterdir()), [])
            dest.rmdir()
            target = work / "existing"
            target.mkdir()
            (target / "original").write_bytes(b"keep")
            dest.symlink_to(target)
            run()
            self.assertTrue(dest.is_symlink())
            self.assertEqual(list(target.iterdir()), [target / "original"])
            self.assertEqual((target / "original").read_bytes(), b"keep")
            dest.unlink()
            run(ok=True)
            binary = dest / entry
            self.assertEqual(binary.read_bytes(), b"synthetic")
            binary.write_bytes(b"keep")
            run()
            self.assertEqual(binary.read_bytes(), b"keep")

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
                self.assertNotIn("Download .deb", page)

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

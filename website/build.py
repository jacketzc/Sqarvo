"""Build a self-contained Pages directory with Python 3.11+."""

import argparse
import html
import json
import re
import shutil
import tomllib
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import urlopen

HERE = Path(__file__).resolve().parent
ASSETS = HERE.parent / "docs/assets"
RELEASES = "https://github.com/jacketzc/Sqarvo/releases"
API = "https://api.github.com/repos/jacketzc/Sqarvo/releases"
SCENES = {"s01": "main-window", "s02": "sql-query"}


def latest():
    # A 404 alone could also mean an unavailable repository. Confirm absence
    # against the public list before generating an empty download section.
    try:
        with urlopen(API + "/latest", timeout=20) as response:
            result = json.load(response)
            if not isinstance(result, dict):
                raise ValueError("Invalid latest release")
            return result
    except HTTPError as error:
        if error.code != 404:
            raise
    with urlopen(API + "?per_page=100", timeout=20) as response:
        releases = json.load(response)
        if (not isinstance(releases, list) or response.headers.get("Link")
                or not all(r["prerelease"] is True or r["draft"] is True for r in releases)):
            raise ValueError("Cannot confirm absence of a stable release")
    return None


def packages(release):
    if release is None:
        return ""
    tag = release.get("tag_name")
    assets = release.get("assets")
    if (release.get("draft") is not False or release.get("prerelease") is not False
            or not isinstance(tag, str) or not re.fullmatch(r"v[0-9]+(?:\.[0-9]+)+", tag)
            or not isinstance(assets, list)):
        raise ValueError("Expected a published stable version and its assets")
    version = tag[1:]
    names = {asset["name"]: asset for asset in assets}
    if len(names) != len(assets):
        raise ValueError("Duplicate asset")
    result = []
    dest = f"Sqarvo-{version}-portable"
    root = f"sqarvo-{version}-linux-x86_64"
    for name, label, action in (
        (f"sqarvo_{version}_amd64.deb", "Ubuntu 26.04 · amd64 · DEB", 'sudo apt install "./$pkg"'),
        (f"{root}.tar.gz", "Linux · x86_64 · tar.gz",
         f'dest={dest}; mkdir -- "$dest" || '
         '{ echo "Choose a new destination directory" >&2; exit 1; }; '
         'tar -xzf "$pkg" -C "$dest"'),
    ):
        checksum = name + ".sha256"
        base = f"{RELEASES}/download/{tag}/"
        for filename in (name, checksum):
            if filename in names:
                asset = names[filename]
                if (asset.get("state") != "uploaded" or type(asset.get("size")) is not int
                        or asset["size"] <= 0 or asset.get("browser_download_url") != base + filename):
                    raise ValueError(f"Invalid release asset for {filename}")
        if name not in names or checksum not in names:
            continue
        command = (f'(set -o pipefail; pkg={name}; sha256sum -- "$pkg" | cmp - "$pkg.sha256" || '
                   '{ echo "SHA-256 verification failed" >&2; exit 1; }; ' + action + ')')
        launch = ""
        if name.endswith(".tar.gz"):
            path = f"./{dest}/{root}/bin/sqarvo-desktop"
            launch = f'<p data-cn="启动路径 {path}">Launch from {path}</p>'
        suffix = ".deb" if name.endswith(".deb") else ".tar.gz"
        result.append(f"""
      <article class="package">
        <h3>{label}</h3>
        <div class="actions">
          <a class="btn primary" href="{base}{name}" data-cn="下载 {suffix}">Download {suffix}</a>
          <a class="checksum" href="{base}{checksum}" data-cn="SHA-256 校验文件">SHA-256 checksum</a>
        </div>
        <div class="command">
          <code>{html.escape(command)}</code>
          <button class="btn" data-cn="复制命令">Copy command</button>
        </div>
        <span role="status"></span>{launch}
      </article>""")
    if not result:
        return ""
    return f"""<p><a href="{RELEASES}/tag/{tag}">{tag}</a></p>
      <p data-cn="下载软件包与配套的 SHA-256 文件，在下载目录用 Bash 执行。摘要仅校验文件一致性，发布者身份需另行验证。">Download the package and its SHA-256 file. Run the command in Bash in that directory. The checksum verifies file integrity only. Verify the publisher separately.</p>""" + "".join(result)


def screenshot(source, scene, language, theme):
    legacy = SCENES[scene] + ("-dark" if theme == "dark" else "")
    for name in (f"{scene}-{language}-{theme}.png", f"{scene}-en-{theme}.png",
                 f"linux-{legacy}.png"):
        if (source / name).is_file():
            return name
    raise FileNotFoundError(f"No {theme} image for {scene}")


def platforms():
    config = HERE.parent / "frontend/platforms.toml"
    states = tomllib.loads(config.read_text())["platforms"]
    if states["linux"] != "active":
        raise ValueError("Review Linux download scope before rebuilding")
    labels = {"active": ("Active", "活跃开发"), "rewriting": ("Rewriting", "重写中"),
              "planned": ("Planned", "规划中")}
    return " · ".join(
        f'<span data-cn="{name} {labels[states[key]][1]}">{name} ({labels[states[key]][0]})</span>'
        for key, name in (("linux", "Linux"), ("windows", "Windows"), ("macos", "macOS"))
    )


def build(out, release):
    page = (HERE / "index.html").read_text()
    downloads = packages(release)
    page = page.replace("{{release_button}}", "btn" if downloads else "btn primary")
    page = page.replace("{{packages}}", downloads or (
        '<p data-cn="暂无可核实的 Linux 正式安装包，请查看版本页。">'
        'No verified Linux packages available. Check the releases page.</p>'))
    page = page.replace("{{platforms}}", platforms())
    shots = ASSETS / "screenshots"
    files = set()
    for scene in SCENES:
        attrs = []
        for language in ("en", "zh"):
            for theme in ("dark", "light"):
                name = screenshot(shots, scene, language, theme)
                files.add(name)
                attrs.append(f'data-{language}-{theme}="{name}"')
        page = page.replace("{{" + scene + "}}", " ".join(attrs))

    # Never mix old preview files into a new Pages artifact.
    out.mkdir(parents=True, exist_ok=False)
    for source in [HERE / "site.css", HERE / "site.js", ASSETS / "brand/sqarvo-logo.svg",
                   *(shots / name for name in files)]:
        shutil.copyfile(source, out / source.name)
    (out / "index.html").write_text(page)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=HERE / "_site")
    parser.add_argument("--live", action="store_true", help="Read the latest public GitHub release")
    args = parser.parse_args()
    build(args.out, latest() if args.live else None)

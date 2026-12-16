"""Collect locally restored license evidence for internal Windows builds."""
import argparse
import json
from pathlib import Path
import subprocess
from xml.etree import ElementTree

ROOT = Path(__file__).resolve().parents[2]


def declared_files(folder):
    for path in sorted(folder.iterdir()):
        if (path.is_file() and not path.is_symlink() and
                path.name.upper().startswith(("LICENSE", "LICENCE", "NOTICE", "COPYING"))):
            yield path.read_text(encoding="utf-8-sig")


def managed(assets):
    document = json.loads(assets.read_text(encoding="utf-8-sig"))
    for package, details in sorted(document["libraries"].items()):
        if details["type"] != "package":
            continue
        directory = next(Path(folder) / details["path"] for folder in document["packageFolders"]
                         if (Path(folder) / details["path"]).is_dir())
        spec = ElementTree.parse(next(directory.glob("*.nuspec"))).getroot()
        license_id = spec.findtext(".//{*}license", "See upstream package")
        copyright_line = spec.findtext(".//{*}copyright", "")
        yield f"{package} ({license_id})\n{copyright_line}"
        yield from declared_files(directory)


def rust():
    seen = set()
    for root, flags in [(ROOT / "backend", ["--features", "odbc18"]),
                        (ROOT / "frontend/windows/native", [])]:
        # Conservative inventory, including build and dev dependencies.
        data = subprocess.check_output(
            ["cargo", "metadata", "--offline", "--locked", "--format-version", "1",
             "--filter-platform", "x86_64-pc-windows-msvc", *flags], cwd=root)
        for crate in sorted(json.loads(data)["packages"], key=lambda p: p["id"]):
            if not crate["source"] or crate["id"] in seen:
                continue
            seen.add(crate["id"])
            yield f"{crate['name']} {crate['version']} ({crate['license'] or 'see upstream license'})"
            yield from declared_files(Path(crate["manifest_path"]).parent)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("destination", type=Path)
    parser.add_argument("--controls", action="store_true")
    args = parser.parse_args()
    project = ("tests/ui/windows/editor" if args.controls
               else "frontend/windows/src/Sqarvo.Desktop")
    with (args.destination / "NOTICE.txt").open("x", encoding="utf-8-sig") as out:
        print("Internal dependency inventory. License review pending.\n", file=out)
        for text in managed(ROOT / project / "obj/project.assets.json"):
            print(text, file=out, end="\n\n")
        if not args.controls:
            print("Rust inventory including build and test dependencies\n", file=out)
            for text in rust():
                print(text, file=out, end="\n\n")


if __name__ == "__main__":
    main()

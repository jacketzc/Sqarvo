"""Prepare a private Cargo workspace for the pinned SQL Server candidate probes."""

import argparse
import io
import json
from pathlib import Path
import subprocess
import tarfile


def prepare(destination: Path, shared_ref: str) -> None:
    native = Path(__file__).resolve().parent
    root = Path(subprocess.check_output(
        ["git", "-C", str(native), "rev-parse", "--show-toplevel"], text=True,
    ).strip())
    destination.mkdir(parents=True, mode=0o700)
    archive = subprocess.check_output([
        "git", "-C", str(root), "archive", shared_ref, "backend/crates/sql-analysis",
    ])
    with tarfile.open(fileobj=io.BytesIO(archive)) as tree:
        tree.extractall(destination, filter="data")

    workspace = (root / "backend/Cargo.toml").read_text()
    begin = workspace.index("members = [")
    end = workspace.index("]", begin) + 1
    members = 'members = ["backend/crates/sql-analysis", "original", "fork", "odbc"]'
    (destination / "Cargo.toml").write_text(workspace[:begin] + members + workspace[end:])
    (destination / "Cargo.lock").write_bytes((root / "backend/Cargo.lock").read_bytes())

    for label, package, version in (
        ("original", "tiberius", "0.13.0"),
        ("fork", "tiberius-ng", "0.13.2"),
        ("odbc", "odbc-api", "30.1.0"),
    ):
        member = destination / label
        member.mkdir()
        if label == "odbc":
            probe = native / "odbc_probe.rs"
            dependencies = '''odbc-api = { version = "=30.1.0", default-features = false, features = ["odbc_version_3_80", "wide"] }
odbc-sys = "=0.31.3"
tempfile.workspace = true'''
        else:
            probe = native / "tiberius_probe.rs"
            dependencies = f'''tiberius = {{ package = "{package}", version = "={version}", default-features = false, features = ["tds73", "native-tls", "time"] }}
futures-util.workspace = true
tokio.workspace = true
tokio-util = {{ workspace = true, features = ["compat"] }}
time.workspace = true'''
        (member / "Cargo.toml").write_text(f'''[package]
name = "d04-{label}-probe"
version.workspace = true
rust-version.workspace = true
edition.workspace = true
license.workspace = true

[[test]]
name = "native"
path = {json.dumps(str(probe), ensure_ascii=False)}

[dependencies]
sqarvo-sql-analysis = {{ path = "../backend/crates/sql-analysis" }}
{dependencies}
''')


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path, help="nonexistent private scratch directory")
    parser.add_argument("--shared-ref", default="e8b21c70e67c4384e39f171ae5651161bccd31cd")
    args = parser.parse_args()
    prepare(args.destination.resolve(), args.shared_ref)

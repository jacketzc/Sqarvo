"""Assemble the notices maintained in docs/licenses.md and both locked inventories."""
from pathlib import Path
import re
import sys
import textwrap
import tomllib

root = Path(__file__).resolve().parents[2]
dest = Path(sys.argv[1])
licenses = (root / "docs/licenses.md").read_text()
blocks = re.findall(r"^  ```text\n(.*?)^  ```", licenses, re.M | re.S)
sql, mcp = map(textwrap.dedent, blocks)
if not sql.startswith("Apache DataFusion sqlparser-rs") or not mcp.startswith("The MCP project"):
    sys.exit("Check the upstream notices in docs/licenses.md")
(dest / "NOTICE").write_text(sql)
packages = set()
for workspace in ("backend", "frontend/linux"):
    lock = tomllib.loads((root / workspace / "Cargo.lock").read_text())
    packages.update((p["name"], p["version"]) for p in lock["package"] if "source" in p)
with (dest / "THIRD-PARTY-NOTICES").open("w") as output:
    print(sql, "rmcp and rmcp-macros", mcp, (root / "LICENSE").read_text(),
          Path(__file__).with_name("sourceview5-MIT").read_text(), sep="\n", file=output)
    print("Locked dependencies (includes build, test and other target dependencies)", file=output)
    for name, version in sorted(packages):
        print(name, version, file=output)

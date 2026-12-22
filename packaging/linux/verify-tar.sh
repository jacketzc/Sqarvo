#!/usr/bin/env bash
# Only for trusted candidates. Check the accepted digest before invoking this script.
set -euo pipefail
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$SCRIPT_DIR/version.sh"
source "$SCRIPT_DIR/payload.sh"
die() { printf 'verify-tar: %s\n' "$*" >&2; exit 1; }

archive=$(realpath -e "${1:?expected .tar.gz}")
version=${2:?expected product version}
commit=${3:?expected source commit}
[[ "$version" == "$(read_product_version "$SCRIPT_DIR/../../VERSION")" ]] || die "产品版本不符"
valid_source_commit "$commit" || die "需要完整提交 SHA"
name="sqarvo-$version-linux-x86_64"
[[ "${archive##*/}" == "$name.tar.gz" ]] || die "包名不符"
check_digest() {
  (cd "$(dirname "$archive")" && sha256sum "$name.tar.gz" | cmp - "$name.tar.gz.sha256")
}
check_digest
mkdir -p "$SCRIPT_DIR/../../dist"
work=$(mktemp -d "$SCRIPT_DIR/../../dist/test.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
for target in "$work/empty" "$work/with spaces"; do
  mkdir "$target"
  python3 - "$archive" "$target" "$name" "${PAYLOAD[@]}" README LICENSE THIRD-PARTY-NOTICES <<'PY'
import sys
import tarfile
from pathlib import PurePosixPath

archive, dest, root, *files = sys.argv[1:]
expected = {f"{root}/{f}" for f in files}
folders = {str(p) for f in expected for p in PurePosixPath(f).parents if str(p) != "."}
with tarfile.open(archive, "r:gz") as bundle:
    for entry in bundle.getmembers():
        if entry.isdir() and entry.name in folders:
            folders.remove(entry.name)
        elif entry.isfile() and entry.size and entry.name in expected:
            expected.remove(entry.name)
        else:
            sys.exit(f"unexpected archive entry {entry.name!r}")
    if expected:
        sys.exit(f"missing files {expected}")
    bundle.extractall(dest, filter="data")
PY
  root="$target/$name"
  verify_payload "$root" "$version" "$commit"
  if [[ -n "${SQARVO_STAGE_DIR:-}" ]]; then
    payload_hashes "$root" | cmp - "$SQARVO_STAGE_DIR/payload.sha256"
  fi
  if [[ "$target" == "$work/empty" ]]; then record_abi "$root"; fi
  "$SCRIPT_DIR/smoke.sh" "$root/bin" "$version"
done
check_digest

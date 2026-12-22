#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"
[[ "$VERSION" == "$PRODUCT_VERSION" ]] || die "Nightly 只提供 DEB"
[[ "$ARCH" == amd64 || "$ARCH" == x86_64 ]] || die "只支持 x86_64"
make_work_dir
name="sqarvo-$VERSION-linux-x86_64"
root="$WORK/$name"
prepare_payload "$root"
for program in "${PROGRAMS[@]}"; do
  LC_ALL=C readelf -h "$root/bin/$program" | grep -E 'Machine:.*X86-64' >/dev/null || die "预期 x86_64"
done
install -m644 "$SCRIPT_DIR/README.tar" "$root/README"
install -m644 "$REPO_ROOT/LICENSE" "$WORK/THIRD-PARTY-NOTICES" "$root/"
epoch=$(git -C "$REPO_ROOT" log -1 --format=%ct "$SOURCE_COMMIT")
archive="$name.tar.gz"
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$epoch" -C "$WORK" -cf - "$name" |
  gzip -n > "$WORK/$archive"
assert_source
mkdir -p "$OUT_DIR"
(cd "$WORK" && sha256sum "$archive" > "$archive.sha256")
install -m644 "$WORK/$archive" "$WORK/$archive.sha256" "$OUT_DIR/"
printf '产物：%s/%s\n' "$OUT_DIR" "$archive"

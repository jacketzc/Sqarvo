#!/usr/bin/env bash
# Install and verify on a disposable packaging runner.
set -euo pipefail

DEB="$(realpath -e "${1:?expected path to .deb}")"
VERSION="${2:?expected build version}"
SOURCE_COMMIT="${3:?expected source commit}"
ARCH="$(dpkg --print-architecture)"
PACKAGE=sqarvo

die() { printf 'verify-deb: %s\n' "$*" >&2; exit 1; }

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=packaging/linux/version.sh
source "$SCRIPT_DIR/version.sh"
valid_source_commit "$SOURCE_COMMIT" || die "期望的来源提交必须是完整 Git SHA"
EXPECTED_BUILD_INFO="$(build_info_json "$VERSION" "$SOURCE_COMMIT")"

[[ "${DEB##*/}" == "${PACKAGE}_${VERSION}_${ARCH}.deb" ]] || die "包文件名与版本或架构不一致"
dpkg-deb -I "$DEB"
dpkg-deb -c "$DEB"
[[ "$(dpkg-deb -f "$DEB" Package)" == "$PACKAGE" ]] || die "包名错误"
[[ "$(dpkg-deb -f "$DEB" Version)" == "$VERSION" ]] || die "包内版本错误"
[[ "$(dpkg-deb -f "$DEB" Architecture)" == "$ARCH" ]] || die "包内架构错误"
PACKAGE_BUILD_INFO="$(dpkg-deb --fsys-tarfile "$DEB" | tar -xOf - ".$BUILD_INFO_PATH")"
[[ "$PACKAGE_BUILD_INFO" == "$EXPECTED_BUILD_INFO" ]] || die "包内构建来源不匹配"

sudo apt-get install -y "$DEB"
dpkg -s "$PACKAGE"
[[ "$(dpkg-query -W -f='${Status}\n${Version}\n${Architecture}' "$PACKAGE")" == "install ok installed"$'\n'"$VERSION"$'\n'"$ARCH" ]] \
  || die "包没有按预期版本和架构安装"

FILES="$(dpkg -L "$PACKAGE")"
printf '%s\n' "$FILES"
grep -Fxq "$BUILD_INFO_PATH" <<< "$FILES" || die "安装包缺少构建来源文件"
[[ "$(cat "$BUILD_INFO_PATH")" == "$EXPECTED_BUILD_INFO" ]] || die "已安装的构建来源文件不匹配"
source "$SCRIPT_DIR/payload.sh"
for file in "${PAYLOAD[@]}" share/doc/sqarvo/{copyright,changelog.Debian.gz,NOTICE,THIRD-PARTY-NOTICES}; do
  grep -Fxq "/usr/$file" <<< "$FILES" && [[ -s "/usr/$file" ]] || die "缺少安装文件 $file"
done
verify_payload /usr "$VERSION" "$SOURCE_COMMIT"
printf '已安装三个程序的构建来源：%s\n' "$EXPECTED_BUILD_INFO"
record_abi /usr
if [[ -n "${SQARVO_STAGE_DIR:-}" ]]; then
  payload_hashes /usr | cmp - "$SQARVO_STAGE_DIR/payload.sha256"
fi
"$SCRIPT_DIR/smoke.sh" /usr/bin "$VERSION"

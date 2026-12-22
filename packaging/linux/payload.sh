# shellcheck shell=bash
# Source after version.sh. Paths are relative to the installation prefix.
APP_ID=io.sqarvo.Sqarvo
PROGRAMS=(sqarvo-desktop sqarvo-backend sqarvo-mcp)
PAYLOAD=(bin/sqarvo-{desktop,backend,mcp} "${BUILD_INFO_PATH#/usr/}"
  "share/applications/$APP_ID.desktop" "share/metainfo/$APP_ID.metainfo.xml"
  "share/icons/hicolor/scalable/apps/$APP_ID.svg")

verify_payload() {
  local root=$1 version=$2 commit=$3 path program dynamic soname
  valid_source_commit "$commit" || die "期望的来源提交必须是完整 Git SHA"
  for path in "${PAYLOAD[@]}"; do
    [[ -f "$root/$path" && -s "$root/$path" && ! -L "$root/$path" ]] || die "缺失或无效的文件 $path"
  done
  build_info_json "$version" "$commit" | cmp - "$root${BUILD_INFO_PATH#/usr}" || die "构建信息不匹配"
  for program in "${PROGRAMS[@]}"; do
    verify_program_build_info "$root/bin/$program" "$version" "$commit" || die "$program 的构建来源验收失败"
    dynamic=$(LC_ALL=C readelf -d "$root/bin/$program") || die "无法读取 $program 的动态依赖"
    if [[ "$program" == sqarvo-desktop ]]; then
      for soname in libgtk-4.so.1 libadwaita-1.so.0 libgtksourceview-5.so.0; do
        grep -F '(NEEDED)' <<< "$dynamic" | grep -F "[$soname]" >/dev/null || die "缺少 $soname"
      done
    else
      grep -Eq '\(NEEDED\).*\[libodbc\.so\.2\]$' <<< "$dynamic" || die "$program 未链接 unixODBC，请启用 odbc18 重建"
    fi
  done
  python3 - "$root/share/metainfo/$APP_ID.metainfo.xml" "$APP_ID" <<'PY_META'
import sys
import xml.etree.ElementTree as ET

component = ET.parse(sys.argv[1]).getroot()
if component.findtext("id") != sys.argv[2]:
    sys.exit("Unexpected AppStream component ID")
if not any(node.text == sys.argv[2] + ".desktop" for node in component.findall("launchable[@type='desktop-id']")):
    sys.exit("Unexpected AppStream desktop ID")
PY_META
  grep -Fxq 'Exec=sqarvo-desktop %F' "$root/share/applications/$APP_ID.desktop" || die "桌面入口的 Exec 不匹配"
  grep -Fxq "Icon=$APP_ID" "$root/share/applications/$APP_ID.desktop" || die "桌面图标不匹配"
  grep -Fxq 'MimeType=application/vnd.sqlite3;' "$root/share/applications/$APP_ID.desktop" || die "缺少 SQLite MIME 关联"
}

# Only run on trusted candidate binaries. ldd can return success for missing symbols.
record_abi() {
  local program deps
  for program in "${PROGRAMS[@]}"; do
    printf '\n== %s ==\n' "$program"
    LC_ALL=C readelf -h -d -V "$1/bin/$program"
    deps=$(LC_ALL=C ldd -r "$1/bin/$program" 2>&1) || { printf '%s\n' "$deps" >&2; die "ldd failed"; }
    printf '%s\n' "$deps"
    if grep -Eq 'not found|undefined symbol' <<< "$deps"; then die "$program ABI 不兼容"; fi
  done
}

payload_hashes() {
  (cd "$1" && sha256sum "${PAYLOAD[@]}")
}

# shellcheck shell=bash
# Shared by build-deb, build-tar and stage. Callers use set -euo pipefail.
ARCH="${ARCH:-amd64}"
BUILD="${BUILD:-1}"

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
OUT_DIR="${OUT_DIR:-$REPO_ROOT/dist}"

FRONTEND_BIN="$REPO_ROOT/frontend/linux/target/release/sqarvo-desktop"
BACKEND_BIN="$REPO_ROOT/backend/target/release/sqarvo-backend"
MCP_BIN="$REPO_ROOT/backend/target/release/sqarvo-mcp"

step() { printf '\n== %s ==\n' "$*"; }
die() { printf '%s: %s\n' "${0##*/}" "$*" >&2; exit 1; }

# shellcheck source=packaging/linux/version.sh
source "$SCRIPT_DIR/version.sh"
SOURCE_COMMIT="$(checked_source_commit "$REPO_ROOT")" || die "无法确认打包工作树的来源"
if [[ "${SQARVO_EXPECTED_SOURCE_COMMIT-$SOURCE_COMMIT}" != "$SOURCE_COMMIT" ]]; then
  die "期望的来源提交与当前 HEAD 不一致"
fi
PRODUCT_VERSION="$(read_product_version "$REPO_ROOT/VERSION")"
if [[ -n "${SQARVO_BUILD_VERSION:-}" && -n "${VERSION:-}" && "$SQARVO_BUILD_VERSION" != "$VERSION" ]]; then
  die "SQARVO_BUILD_VERSION 与 VERSION 不一致"
fi
VERSION="${SQARVO_BUILD_VERSION-${VERSION:-$PRODUCT_VERSION}}"
valid_build_version "$PRODUCT_VERSION" "$VERSION" || die "构建版本必须为产品版本或其 Nightly"
if [[ "$VERSION" != "$PRODUCT_VERSION" ]]; then
  NIGHTLY_VERSION="$(nightly_build_version "$REPO_ROOT" "$PRODUCT_VERSION" "$SOURCE_COMMIT")"
  [[ "$VERSION" == "$NIGHTLY_VERSION" ]] || die "Nightly 版本后缀与当前来源提交不一致"
fi
export SQARVO_BUILD_VERSION="$VERSION"
export SQARVO_EXPECTED_SOURCE_COMMIT="$SOURCE_COMMIT"

assert_source() {
  [[ "$(checked_source_commit "$REPO_ROOT")" == "$SOURCE_COMMIT" ]] || die "打包期间工作树或来源提交发生变化"
}

build_programs() {
  if [ "$BUILD" = "1" ]; then
    step "构建后端（release）"
    ( cd "$REPO_ROOT/backend" && cargo build --locked --release \
        -p sqarvo-backend-service -p sqarvo-mcp \
        --features sqarvo-backend-service/odbc18,sqarvo-mcp/odbc18 )
    step "构建前端（release）"
    ( cd "$REPO_ROOT/frontend/linux" && cargo build --locked --release )
  elif [ "$BUILD" = "0" ]; then
    step "跳过构建（BUILD=0）"
  else
    die "BUILD 必须为 0 或 1"
  fi
}

# shellcheck source=packaging/linux/payload.sh
source "$SCRIPT_DIR/payload.sh"

make_work_dir() {
  mkdir -p "$REPO_ROOT/dist"
  WORK=$(mktemp -d "$REPO_ROOT/dist/work.XXXXXXXX")
  trap 'rm -rf -- "$WORK"' EXIT
}

prepare_payload() {
  local root=$1 bin path mode
  if [[ -n "${SQARVO_STAGE_DIR:-}" ]]; then
    [[ "$BUILD" == 0 ]] || die "复用公共暂存目录须设置 BUILD=0"
    for path in "${PAYLOAD[@]}"; do
      mode=644
      if [[ "$path" == bin/* ]]; then mode=755; fi
      install -Dm"$mode" "$SQARVO_STAGE_DIR/$path" "$root/$path"
    done
    payload_hashes "$root" | cmp - "$SQARVO_STAGE_DIR/payload.sha256"
  else
    build_programs
    for bin in "$FRONTEND_BIN" "$BACKEND_BIN" "$MCP_BIN"; do
      [[ -x "$bin" ]] || die "找不到可执行文件：$bin"
      install -Dm755 "$bin" "$root/bin/${bin##*/}"
    done
    install -Dm644 "$SCRIPT_DIR/$APP_ID.desktop" "$root/share/applications/$APP_ID.desktop"
    install -Dm644 "$SCRIPT_DIR/$APP_ID.metainfo.xml" "$root/share/metainfo/$APP_ID.metainfo.xml"
    install -Dm644 "$REPO_ROOT/docs/assets/brand/sqarvo-logo.svg" "$root/share/icons/hicolor/scalable/apps/$APP_ID.svg"
    install -Dm644 /dev/null "$root${BUILD_INFO_PATH#/usr}"
    build_info_json "$VERSION" "$SOURCE_COMMIT" > "$root${BUILD_INFO_PATH#/usr}"
  fi
  verify_payload "$root" "$VERSION" "$SOURCE_COMMIT"
  cmp "$SCRIPT_DIR/$APP_ID.desktop" "$root/share/applications/$APP_ID.desktop"
  cmp "$SCRIPT_DIR/$APP_ID.metainfo.xml" "$root/share/metainfo/$APP_ID.metainfo.xml"
  cmp "$REPO_ROOT/docs/assets/brand/sqarvo-logo.svg" "$root/share/icons/hicolor/scalable/apps/$APP_ID.svg"
  python3 "$SCRIPT_DIR/notices.py" "$WORK"
  assert_source
}

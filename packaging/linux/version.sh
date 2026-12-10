# shellcheck shell=bash
# Version and provenance shared by packaging and Actions.

# Read by both callers that source this file.
# shellcheck disable=SC2034
readonly BUILD_INFO_PATH=/usr/share/doc/sqarvo/build-info.json

read_product_version() {
  local contents
  contents="$(cat "$1")" || return 1
  if [[ "$contents" =~ ^[[:space:]]*((0|[1-9][0-9]*)(\.(0|[1-9][0-9]*)){1,3})[[:space:]]*$ ]]; then
    printf '%s\n' "${BASH_REMATCH[1]}"
  else
    printf 'VERSION must contain a numeric product version with two to four components\n' >&2
    return 1
  fi
}

valid_build_version() {
  [[ "$2" == "$1" || ( "$2" == "$1"~nightly.* && "${2#"$1"~nightly.}" =~ ^[0-9]{14}\.[0-9a-f]{7,40}$ ) ]]
}

valid_source_commit() {
  [[ "$1" =~ ^[0-9a-f]{40}$ ]]
}

checked_source_commit() {
  local root="$1" commit status
  commit="$(git -C "$root" rev-parse --verify 'HEAD^{commit}')" || return 1
  valid_source_commit "$commit" || return 1
  status="$(git --no-optional-locks -C "$root" status --porcelain=v1 --untracked-files=all --ignore-submodules=none)" || return 1
  if [[ -n "$status" ]]; then
    printf '打包需要干净的 Git 工作树（包括已追踪文件和非忽略的新增文件）\n' >&2
    return 1
  fi
  printf '%s\n' "$commit"
}

nightly_build_version() {
  local root="$1" base="$2" commit="$3" stamp short
  stamp="$(TZ=UTC git -C "$root" log -1 --date=format-local:%Y%m%d%H%M%S --format=%cd "$commit")" || return 1
  short="$(git -C "$root" rev-parse --short=7 "$commit")" || return 1
  printf '%s~nightly.%s.%s\n' "$base" "$stamp" "$short"
}

# Values are restricted to the version and commit grammars before serialization.
build_info_json() {
  printf '{"build_version":"%s","source_commit":"%s"}\n' "$1" "$2"
}

verify_program_build_info() {
  local bin="$1" version="$2" commit="$3" reported
  reported="$(timeout 10 "$bin" --version)" || return 1
  if [[ "$reported" != "${bin##*/} $version" ]]; then
    printf '%s 构建版本与 %s 不一致\n' "${bin##*/}" "$version" >&2
    return 1
  fi
  if ! reported="$(timeout 10 "$bin" --build-info)"; then
    printf '无法读取 %s 的构建来源\n' "${bin##*/}" >&2
    return 1
  fi
  if [[ "$reported" != "$(build_info_json "$version" "$commit")" ]]; then
    printf '%s 构建来源未知或与期望的提交 %s 不一致\n' "${bin##*/}" "$commit" >&2
    return 1
  fi
}

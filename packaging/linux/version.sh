# shellcheck shell=bash
# Source from the packaging scripts and Actions. Keep the accepted forms in sync
# with tools/build_version.rs, which also validates ordinary Cargo builds.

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

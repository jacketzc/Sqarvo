#!/usr/bin/env bash
# Run in a disposable Arch system after installing the candidate package.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$here/../version.sh"
source "$here/../payload.sh"
die() { printf 'arch: %s\n' "$*" >&2; exit 1; }
version=$(read_product_version "$here/../../../VERSION")
commit=${1:?expected source commit}
rel=${2:?expected pkgrel}
root=${3:?expected unpacked tar root}
[[ "$(pacman -Q sqarvo-bin)" == "sqarvo-bin $version-$rel" ]]
pacman -Qkk sqarvo-bin
pacman -Ql sqarvo-bin
verify_payload /usr "$version" "$commit"
for file in "${PAYLOAD[@]}"; do cmp "$root/$file" "/usr/$file"; done
for file in LICENSE THIRD-PARTY-NOTICES; do cmp "$root/$file" "/usr/share/licenses/sqarvo-bin/$file"; done
cmp "$root/README" /usr/share/sqarvo/README
record_abi /usr
"$here/../smoke.sh" /usr/bin "$version"

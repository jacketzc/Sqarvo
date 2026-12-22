#!/usr/bin/env bash
# Run as an unprivileged Arch user. Output is always a NEW directory.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$here/../version.sh"
version=$(read_product_version "$here/../../../VERSION")
archive=$(realpath -e "${1:?expected local tar.gz}")
digest=${2:?expected accepted tar SHA-256}
out=${3:?expected new output directory}
old=${4:-}
[[ "${archive##*/}" == "sqarvo-$version-linux-x86_64.tar.gz" && "$digest" =~ ^[a-f0-9]{64}$ ]]
[[ "$(sha256sum < "$archive")" == "$digest  -" ]] || { echo "tar 摘要不匹配" >&2; exit 1; }
rel=1
if [[ -n "$old" ]]; then
  # Read published metadata as data. Never source an old PKGBUILD.
  field() { sed -n "s/^[[:space:]]*$1 = //p" "$old/.SRCINFO"; }
  [[ "$(field pkgname)" == sqarvo-bin ]]
  prev=$(field pkgver)
  prevrel=$(field pkgrel)
  [[ "$prev" =~ ^[0-9]+(\.[0-9]+){1,4}$ && "$prevrel" =~ ^[1-9][0-9]*$ ]]
  if [[ "$version" == "$prev" ]]; then
    [[ "$(field sha256sums)" == "$digest" ]] || { echo "同版本摘要变化，暂停 AUR" >&2; exit 1; }
    rel=$((prevrel+1))
  else
    [[ $(vercmp "$version" "$prev") == 1 ]]
  fi
  [[ $(vercmp "$version-$rel" "$prev-$prevrel") == 1 ]]
fi
mkdir "$out"
sed -e "s/@VERSION@/$version/g" -e "s/@RELEASE@/$rel/g" -e "s/@SHA256@/$digest/g" \
  "$here/PKGBUILD.in" > "$out/PKGBUILD"
(cd "$out" && makepkg --printsrcinfo > .SRCINFO)
grep -Fq "sha256sums = $digest" "$out/.SRCINFO"
grep -Fq "source = https://github.com/jacketzc/Sqarvo/releases/download/v$version/${archive##*/}" "$out/.SRCINFO"
for file in PKGBUILD .SRCINFO; do
  before=/dev/null
  if [[ -n "$old" ]]; then before="$old/$file"; fi
  diff -u "$before" "$out/$file" >> "$out/review.diff" || [[ $? == 1 ]]
done
(cd "$out" && sha256sum PKGBUILD .SRCINFO > SHA256SUMS)
printf '%s  %s\n' "$digest" "${archive##*/}" >> "$out/SHA256SUMS"
cat "$out/review.diff"

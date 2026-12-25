#!/usr/bin/env bash
# Ubuntu 26.04 amd64. Use the signed release tar or a local same-commit candidate.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
cd "$here/../.."
source "$here/version.sh"
commit=$(checked_source_commit .)
version=$(read_product_version VERSION)
input=$(realpath -e "${2:?expected mode and tar.gz}")
[[ $(dpkg --print-architecture) == amd64 && $(. /etc/os-release; echo "$ID-$VERSION_ID") == ubuntu-26.04 ]]
mkdir -p dist
work=$(mktemp -d "$PWD/dist/snap.XXXXXXXX")
archive=$work/${input##*/}
cp -- "$input" "$input.sha256" "$work/"
case "$1" in
  release)
    [[ $(git rev-parse "v$version^{commit}") == "$commit" ]]
    digest=$(gh api "repos/jacketzc/Sqarvo/releases/tags/v$version" \
      --jq "select(.draft == false and .prerelease == false and .tag_name == \"v$version\") |
            .assets[] | select(.name == \"sqarvo-$version-linux-x86_64.tar.gz\") | .digest")
    [[ "$digest" == "sha256:$(sha256sum < "$archive" | cut -d' ' -f1)" ]] || {
      echo 'Release asset digest mismatch' >&2
      exit 1
    }
    gh attestation verify "$archive" --repo jacketzc/Sqarvo \
      --signer-workflow jacketzc/Sqarvo/.github/workflows/packaging.yml \
      --source-ref "refs/tags/v$version" --source-digest "$commit"
    ;;
  local) ;;
  *) echo 'Expected local or release' >&2; exit 1 ;;
esac
"$here/verify-tar.sh" "$archive" "$version" "$commit"
root=$work/prime
mkdir -p "$root"/{meta/gui,gnome-platform/usr/libexec/glycin-loaders,gpu-2604}
tar -xzf "$archive" --strip-components=1 -C "$root"
sed "s/@VERSION@/$version/" "$here/snap.yaml.in" > "$root/meta/snap.yaml"
cp "$root/share/icons/hicolor/scalable/apps/io.sqarvo.Sqarvo.svg" "$root/meta/gui/icon.svg"
cp "$root/meta/gui/icon.svg" "$root/share/icons/hicolor/scalable/apps/io.sqarvo.Sqarvo.Snap.svg"
sed -e '/^StartupWMClass=/s/=.*/=io.sqarvo.Sqarvo.Snap/' -e '/^TryExec=/d' -e 's/^Exec=.*/Exec=sqarvo %F/' \
    -e 's|^Icon=.*|Icon=${SNAP}/meta/gui/icon.svg|' \
    "$root/share/applications/io.sqarvo.Sqarvo.desktop" > "$root/meta/gui/sqarvo.desktop"
cat > "$root/bin/launch" <<'LAUNCH'
#!/bin/sh
exec "$SNAP/gpu-2604/bin/gpu-2604-provider-wrapper" \
    "$SNAP/gnome-platform/command-chain/desktop-launch" "$SNAP/bin/sqarvo-desktop" "$@"
LAUNCH
chmod 755 "$root/bin/launch"
# unixODBC manager only. No driver, DSN or host configuration.
for pair in libodbc2:libodbc.so.2 libltdl7:libltdl.so.7; do
  path=usr/lib/x86_64-linux-gnu/${pair#*:}
  install -Dm644 "/$path" "$root/$path"
  path=usr/share/doc/${pair%:*}/copyright
  install -Dm644 "/$path" "$root/$path"
done
[[ $(checked_source_commit .) == "$commit" ]]
snap pack "$root" "$work"
(cd "$work" && sha256sum ./*.snap)

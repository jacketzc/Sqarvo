#!/usr/bin/env bash
# Offline Ubuntu fixture test. No Cargo build, Git writes, installation or GUI.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
here="$PWD/packaging/linux"
mkdir -p dist
testdir=$(mktemp -d "$PWD/dist/fixture.XXXXXXXX")
trap 'rm -rf -- "$testdir"' EXIT

check_paths() {
  local expected=$1 event=$2 ref=$3
  shift 3
  [[ "$(printf '%s\0' "$@" | "$here/should-build.sh" "$event" "$ref")" == "$expected" ]]
}
check_paths false push refs/heads/main website/main.js docs/assets/screenshots/s01-en-dark.png
check_paths true push refs/heads/main docs/assets/brand/sqarvo-logo.svg
check_paths true push refs/heads/main docs/licenses.md
check_paths true push refs/heads/main docs/ui-specification/metrics.toml
check_paths true push refs/heads/main README.md website/main.js backend/src/lib.rs
check_paths true push refs/tags/v0.0 website/main.js
check_paths true workflow_dispatch refs/heads/main website/main.js
echo 'PASS path filters'

# A synthetic repository with a deliberately non-product version and zero object ID.
mkdir -p "$testdir"/{packaging,backend/target/release,frontend/linux/target/release,docs/assets/brand,tools}
cp -r "$here" "$testdir/packaging/"
cp LICENSE "$testdir/"
cp docs/licenses.md "$testdir/docs/"
cp docs/assets/brand/sqarvo-logo.svg "$testdir/docs/assets/brand/"
for ws in backend frontend/linux; do cp "$ws/Cargo.lock" "$testdir/$ws/"; done
cd "$testdir"
export PATH="$testdir/tools:$PATH"
unset VERSION SQARVO_EXPECTED_SOURCE_COMMIT SQARVO_BUILD_VERSION SQARVO_STAGE_DIR OUT_DIR
export BUILD=0 ARCH=amd64
echo 0.0 > VERSION
echo '<component><id>io.sqarvo.Sqarvo</id><launchable type="desktop-id">io.sqarvo.Sqarvo.desktop</launchable></component>' > packaging/linux/io.sqarvo.Sqarvo.metainfo.xml
cat > tools/git <<'GIT'
#!/bin/bash
case " $* " in
  *" status "*) if [[ -n "${FIXTURE_DIRTY:-}" ]]; then echo '?? dirty'; fi ;;
  *" rev-parse --verify "*) printf '%040d\n' 0 ;;
  *" log -1 --format=%ct "*) echo 1 ;;
  *) exit 1 ;;
esac
GIT
chmod +x tools/git
cat > fixture.c <<'C'
#include <stdio.h>
#include <string.h>
int main(int argc, char **argv) {
    if (argc != 2) return 2;
    if (!strcmp(argv[1], "--version")) printf("%s 0.0\n", strrchr(argv[0], '/') + 1);
    else if (!strcmp(argv[1], "--build-info")) printf("{\"build_version\":\"0.0\",\"source_commit\":\"%040d\"}\n", 0);
    else return 2;
    return 0;
}
C
gcc fixture.c -Wl,--no-as-needed -l:libgtk-4.so.1 -l:libadwaita-1.so.0 -l:libgtksourceview-5.so.0 \
  -o frontend/linux/target/release/sqarvo-desktop
gcc fixture.c -Wl,--no-as-needed -l:libodbc.so.2 -o backend/target/release/sqarvo-backend
cp backend/target/release/sqarvo-{backend,mcp}

reject() {
  if "$@" > failure.log 2>&1; then echo "Unexpected success: $*" >&2; exit 1; fi
}
deb=packaging/linux/build-deb.sh
tarball=packaging/linux/build-tar.sh
reject env FIXTURE_DIRTY=1 "$deb"
reject env SQARVO_EXPECTED_SOURCE_COMMIT=unknown "$tarball"
reject env SQARVO_BUILD_VERSION=0.1 "$tarball"
reject env VERSION=0.0 SQARVO_BUILD_VERSION=0.1 "$deb"
reject env BUILD=2 "$tarball"
packaging/linux/stage.sh "$testdir/stage"
export SQARVO_STAGE_DIR="$testdir/stage"
echo 'PASS fixture staging and source rejection'
reject env ARCH='bad!' "$deb"
"$tarball"
name=sqarvo-0.0-linux-x86_64
(cd dist && sha256sum -c "$name.tar.gz.sha256")
for dir in empty 'with spaces'; do
  mkdir "$dir"
  tar -xzf "dist/$name.tar.gz" -C "$dir"
  (cd "$dir/$name" && sha256sum -c "$SQARVO_STAGE_DIR/payload.sha256")
done
# Exercise the template's package() file layout without Arch or system installation.
(
  hash=$(sha256sum "dist/$name.tar.gz" | cut -d ' ' -f1)
  sed "s/@VERSION@/0.0/g;s/@RELEASE@/1/g;s/@SHA256@/$hash/g" packaging/linux/arch/PKGBUILD.in > PKGBUILD
  srcdir="$PWD/with spaces"
  pkgdir="$PWD/arch fixture"
  source ./PKGBUILD
  [[ "${source[0]}" == "https://github.com/jacketzc/Sqarvo/releases/download/v0.0/$name.tar.gz" ]]
  [[ "${sha256sums[0]}" == "$hash" && "${provides[0]}" == sqarvo=0.0 && "${conflicts[0]}" == sqarvo ]]
  package
  (cd "$pkgdir/usr" && sha256sum -c "$SQARVO_STAGE_DIR/payload.sha256")
  cmp "$pkgdir/usr/share/licenses/sqarvo-bin/THIRD-PARTY-NOTICES" THIRD-PARTY-NOTICES
)
echo 'PASS Arch template layout (no makepkg)'
reject env ARCH=aarch64 "$tarball"
reject packaging/linux/verify-tar.sh "dist/$name.tar.gz" 0.0 "$(printf '%040d' 1)"
grep -q '构建信息不匹配' failure.log
"$deb"
dpkg-deb -x dist/sqarvo_0.0_amd64.deb extracted
(cd extracted/usr && sha256sum -c "$SQARVO_STAGE_DIR/payload.sha256")
cmp extracted/usr/share/doc/sqarvo/THIRD-PARTY-NOTICES "empty/$name/THIRD-PARTY-NOTICES"
echo "PASS fixture channel isolation and identical payloads"
# Verify the metadata functions on independent copies of the same staged evidence.
(
  source "$here/candidate.sh"
  SQARVO_EXPECTED_SOURCE_COMMIT=$(printf '%040d' 0)
  SQARVO_BUILD_VERSION=0.0
  GITHUB_REF=refs/tags/v0.0
  GITHUB_RUN_ID=123
  cd dist
  cp ../stage/{payload.sha256,abi.log} .
  echo notes > release-notes.md
  echo gate > release-check.log
  for attempts in '1 1 1' '1 2 1' '1 1 2' '2 2 2'; do
    read -r build deb_attempt tar_attempt <<< "$attempts"
    GITHUB_RUN_ATTEMPT=$build
    candidate_build v0.0 object "$SQARVO_EXPECTED_SOURCE_COMMIT" 0.0 docs/releases/v0.0.md > shared.txt
    for channel in deb tar; do
      if [[ "$channel" == deb ]]; then
        package=sqarvo_0.0_amd64.deb
        GITHUB_RUN_ATTEMPT=$deb_attempt
      else
        package="$name.tar.gz"
        GITHUB_RUN_ATTEMPT=$tar_attempt
      fi
      cp shared.txt candidate.txt
      echo "$channel $GITHUB_RUN_ATTEMPT" > install-check.log
      candidate_verified "$channel" "$package"
      for field in tag=v0.0 tag_object=object commit="$SQARVO_EXPECTED_SOURCE_COMMIT" \
          product_version=0.0 release_notes=docs/releases/v0.0.md run_id=123 run_attempt="$build" \
          build_version=0.0 channel="$channel" verification_run_id=123 verification_run_attempt="$GITHUB_RUN_ATTEMPT"; do
        [[ $(grep -Fxc "$field" candidate.txt) == 1 ]]
      done
      [[ $(wc -l < candidate.txt) == 17 ]]
      sha256sum "$package" release-notes.md release-check.log install-check.log payload.sha256 abi.log |
        cmp - <(tail -6 candidate.txt)
      reject candidate_verified "$channel" "$package"
    done
    echo "PASS candidate attempts (build deb tar) $attempts"
  done
  cp shared.txt candidate.txt
  GITHUB_REF=refs/heads/main
  reject candidate_verified tar "$package"
  cmp shared.txt candidate.txt
)
echo tampered >> stage/bin/sqarvo-backend
reject "$tarball"
reject "$deb"
reject packaging/linux/arch/generate.sh "dist/$name.tar.gz" "$(printf '%064d' 0)" invalid
echo 'PASS fixture tampering rejected'

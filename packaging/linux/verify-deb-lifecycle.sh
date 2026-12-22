#!/usr/bin/env bash
# Only for a fresh disposable Ubuntu runner. The old package is a synthetic fixture.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$here/version.sh"
source "$here/payload.sh"
deb=$(realpath -e "${1:?expected .deb}")
version=${2:?expected version}
commit=${3:?expected full SHA}
[[ "${RUNNER_ENVIRONMENT:-}" == github-hosted && "$GITHUB_ACTIONS" == true ]]
if dpkg-query -W sqarvo >/dev/null 2>&1; then echo "Expected a clean runner" >&2; exit 1; fi
work=$(mktemp -d "$RUNNER_TEMP/upgrade.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
echo 'Simulated DEB upgrade using the candidate payload and a lower control version'
dpkg-deb -R "$deb" "$work/old"
older="$version~fixture"
dpkg --compare-versions "$older" lt "$version"
sed -i "s/^Version: .*/Version: $older/" "$work/old/DEBIAN/control"
dpkg-deb --root-owner-group --build "$work/old" "$work/old.deb"
sudo apt-get install -y "$work/old.deb"
[[ "$(dpkg-query -W -f='${Version}' sqarvo)" == "$older" ]]
"$here/verify-deb.sh" "$deb" "$version" "$commit"
sudo apt-get remove -y sqarvo
for file in "${PAYLOAD[@]}" share/doc/sqarvo/{copyright,changelog.Debian.gz,NOTICE,THIRD-PARTY-NOTICES}; do
  [[ ! -e "/usr/$file" ]]
done
echo 'Simulated DEB upgrade and removal passed'

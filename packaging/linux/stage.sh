#!/usr/bin/env bash
# Create a new common input for both formats, outside the tracked tree.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"
stage=${1:?expected a new staging directory}
make_work_dir
mkdir "$stage"
prepare_payload "$stage"
record_abi "$stage" > "$stage/abi.log"
payload_hashes "$stage" > "$stage/payload.sha256"
assert_source

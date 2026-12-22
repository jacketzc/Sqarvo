#!/usr/bin/env bash
# Read NUL-delimited paths so a rename out of the package is visible too.
set -euo pipefail
if [[ "$1" == workflow_dispatch || "$2" == refs/tags/* ]]; then
  echo true
  exit
fi
run=false
seen=false
while IFS= read -r -d '' path; do
  seen=true
  case "$path" in
    docs/assets/brand/sqarvo-logo.svg|docs/ui-specification/metrics.toml|docs/licenses.md) run=true ;;
    website/*|.github/workflows/website*.yml|.github/workflows/pages*.yml|docs/*|*.md|scripts/check-*.py|scripts/check-*.sh) ;;
    *) run=true ;;
  esac
done
if [[ "$seen" == false ]]; then run=true; fi
echo "$run"

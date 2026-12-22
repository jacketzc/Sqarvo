# shellcheck shell=bash
# Only called after the stable tag, source and release gates have passed.
candidate_build() {
  local tag=$1 object=$2 commit=$3 version=$4 notes=$5
  printf 'tag=%s\ntag_object=%s\ncommit=%s\nproduct_version=%s\n' "$tag" "$object" "$commit" "$version"
  printf 'release_notes=%s\n' "$notes"
  printf 'run_id=%s\nrun_attempt=%s\n' "${GITHUB_RUN_ID:?}" "${GITHUB_RUN_ATTEMPT:?}"
}

# Each channel restores its own copy of the original build manifest, even on a retry.
candidate_verified() {
  local channel=$1 package=$2
  case "$channel" in
    deb) [[ "$package" == "sqarvo_${SQARVO_BUILD_VERSION}_amd64.deb" ]] || return 1 ;;
    tar) [[ "$package" == "sqarvo-$SQARVO_BUILD_VERSION-linux-x86_64.tar.gz" ]] || return 1 ;;
    *) return 1 ;;
  esac
  [[ -s candidate.txt && "$GITHUB_REF" == "refs/tags/v$SQARVO_BUILD_VERSION" ]] || return 1
  grep -Fxq "commit=$SQARVO_EXPECTED_SOURCE_COMMIT" candidate.txt || return 1
  if grep -Eq '^(build_version|channel|verification_run_id|verification_run_attempt)=' candidate.txt; then
    echo 'Candidate already contains channel verification fields' >&2
    return 1
  fi
  {
    printf 'build_version=%s\nchannel=%s\n' "$SQARVO_BUILD_VERSION" "$channel"
    printf 'verification_run_id=%s\nverification_run_attempt=%s\n' "${GITHUB_RUN_ID:?}" "${GITHUB_RUN_ATTEMPT:?}"
    sha256sum "$package" release-notes.md release-check.log install-check.log payload.sha256 abi.log
  } >> candidate.txt
}

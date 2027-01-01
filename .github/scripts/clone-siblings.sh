#!/usr/bin/env bash
# Clones the sibling repositories into <dir>, trying again when the network or our proxy fails.
#
#   clone-siblings.sh <dir> <branch-or-tag> [repo...]     (none named: all five)
#
# OR_DEV=1 clones `dev` of a repository that has no such branch.
set -euo pipefail

dir=$1 want=$2
shift 2
[ $# -gt 0 ] || set -- libfreemkv freemkv-engine freemkv-keysources freemkv-i18n freemkv-unlock

# Exit 2 is an answer, not a failure: ls-remote found no such branch.
tries() {
  local wait st
  for wait in 5 15 45 0; do
    st=0
    "$@" || st=$?
    if [ "$st" = 0 ] || [ "$st" = 2 ] || [ "$wait" = 0 ]; then return "$st"; fi
    echo "::warning::'$1 $2' failed ($st), trying again in $wait s" >&2
    sleep "$wait"
  done
}

for repo in "$@"; do
  url="https://github.com/freemkv/$repo.git" ref=$want
  if [ -n "${OR_DEV:-}" ]; then
    st=0
    tries git ls-remote --exit-code --heads "$url" "refs/heads/$want" >/dev/null || st=$?
    case $st in 0) ;; 2) ref=dev ;; *) exit "$st" ;; esac
  fi
  echo "$repo: $ref"
  tries git clone -q --depth 1 --branch "$ref" "$url" "$dir/$repo"
done

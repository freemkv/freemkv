#!/usr/bin/env bash
# gh-here.sh: brings GitHub's command line tool to a Linux machine that has none, as our own do. Ubuntu's
# package is too old for `gh api --slurp`. Elsewhere it does nothing.
set -euo pipefail
command -v gh >/dev/null && exit 0
version=2.108.0
case "$(uname -m)" in
  aarch64) arch=arm64 sum=46bb1b078dc84ce817b6a14dc1eeb3e1d7c7e6c16f61a84b73ed8a2f4466df02 ;;
  x86_64) arch=amd64 sum=09e70fd99387e52be0194131aafbac111d3404970ccc0a936f77654bba5f691e ;;
esac
name="gh_${version}_linux_$arch"
curl -fsSL --retry 3 -o "$RUNNER_TEMP/gh.tgz" "https://github.com/cli/cli/releases/download/v$version/$name.tar.gz"
echo "$sum  $RUNNER_TEMP/gh.tgz" | sha256sum -c -
tar -xzf "$RUNNER_TEMP/gh.tgz" -C "$RUNNER_TEMP"
echo "$RUNNER_TEMP/$name/bin" >> "$GITHUB_PATH"

#!/usr/bin/env bash
# python-here.sh: Python 3.12 in this job's own folder, for jobs that run directly on our Macs, whose own Python is
# 3.9. Elsewhere it does nothing.
set -euo pipefail
[ "$(uname -s)" = Darwin ] || exit 0
version=0.9.18
case "$(uname -m)" in
  arm64) arch=aarch64 sum=dc3bee4abbb3bac267a3985a23ea7617d19d41ff381dbaf560ba415ad65af68f ;;
  x86_64) arch=x86_64 sum=f86836c637333c65bbc7902acc9c49888eef9fbd15dccbc1946b10e30b041073 ;;
esac
cd "$RUNNER_TEMP"
curl -fsSL --retry 3 -o uv.tgz "https://github.com/astral-sh/uv/releases/download/$version/uv-$arch-apple-darwin.tar.gz"
echo "$sum  uv.tgz" | shasum -a 256 -c -
tar -xzf uv.tgz
export UV_CACHE_DIR="$RUNNER_TEMP/uv-cache" UV_PYTHON_INSTALL_DIR="$RUNNER_TEMP/uv-python"
"uv-$arch-apple-darwin/uv" venv -q --seed --managed-python --python 3.12 python-here
echo "$RUNNER_TEMP/python-here/bin" >> "$GITHUB_PATH"

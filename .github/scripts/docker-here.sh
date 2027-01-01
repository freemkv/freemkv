#!/usr/bin/env bash
# docker-here.sh: makes the machine's Docker usable for a job's steps, here and on GitHub's machines.
#
#   docker-here.sh        puts docker, buildx and folders that containers can see in place for the later steps
#   docker-here.sh open   lets containers write to what the job has put into those folders so far
#
# On our own Linux machines a job is root in a container of its own, next to a Docker daemon that is not root. That
# daemon's client is not on PATH, it cannot see /root (where cargo and rustup live by default), and a container
# sees the job's files as another user's.
set -euo pipefail
ours=/var/ci-docker
work=$(dirname "$RUNNER_TEMP")

setup() {
  if ! command -v docker >/dev/null 2>&1; then
    [ -x "$ours/bin/docker" ] || { echo "::error title=No Docker::this machine has no docker client"; exit 1; }
    echo "$ours/bin" >> "$GITHUB_PATH"
    export PATH="$ours/bin:$PATH"
  fi
  if ! docker buildx version >/dev/null 2>&1 && [ -d "$ours/cli-plugins" ]; then
    plugins="${DOCKER_CONFIG:-$HOME/.docker}/cli-plugins"
    mkdir -p "$plugins"
    ln -sf "$ours"/cli-plugins/* "$plugins/"
  fi
  if [ "$(id -u)" = 0 ] && [ -z "${CARGO_HOME:-}" ]; then
    mkdir -p "$RUNNER_TEMP"/rust/{cargo,rustup,xargo}
    { echo "CARGO_HOME=$RUNNER_TEMP/rust/cargo"; echo "RUSTUP_HOME=$RUNNER_TEMP/rust/rustup"
      echo "XARGO_HOME=$RUNNER_TEMP/rust/xargo"; } >> "$GITHUB_ENV"
  fi
  docker version --format 'docker {{.Client.Version}}, daemon {{.Server.Version}}'
}

open() {
  # Only root owns files there that a container cannot write; elsewhere the daemon is root itself.
  [ "$(id -u)" = 0 ] || return 0
  find "$work" ! -type l \( ! -perm -006 -o -type d ! -perm -007 \) -exec chmod a+rwX {} +
}

case "${1:-setup}" in
  setup) setup ;;
  open) open ;;
  *) echo "usage: docker-here.sh [setup|open]" >&2; exit 2 ;;
esac

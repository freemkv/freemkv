#!/usr/bin/env bash
# in-image.sh: runs a job's steps in the Linux image they are written for.
#
#   in-image.sh setup <image> [user]   once, as an ordinary step, after the checkout
#   shell: in-image.sh {0}             then, on each step that belongs in the image
#
# `container:` would say the same, but our own Linux machines cannot start such a job: the runner finds no docker
# there. With `user` the steps run as a normal user who has sudo, as on GitHub's ubuntu machines, and a machine that
# already is that Ubuntu runs them itself. Without it they run as root in a fresh container. The container sees the
# workspace, the temporary and tool folders under their own paths, and the environment of the step.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
work=$(dirname "$RUNNER_TEMP")

setup() {
  local image=$1 user=${2:-} id
  echo "$here" >> "$GITHUB_PATH"
  if [ -n "$user" ] && [ "$(id -u)" != 0 ] && [ "$image" = "$(. /etc/os-release && echo "$ID:$VERSION_ID")" ]; then
    echo "IN_IMAGE=here" >> "$GITHUB_ENV"
    echo "this machine is $image"
    return
  fi
  bash "$here/docker-here.sh"
  export PATH="$PATH:/var/ci-docker/bin"
  for try in 1 2 3; do docker pull -q "$image" && break; [ "$try" != 3 ] || exit 1; sleep 10; done
  id=$(docker run -d --init -v "$work:$work" "$image" sleep infinity)
  if [ -n "$user" ]; then
    docker exec -e DEBIAN_FRONTEND=noninteractive -e NEW="$user" "$id" bash -euo pipefail -c '
      apt-get -o Acquire::Retries=3 update -qq
      apt-get -o Acquire::Retries=3 install -y -qq --no-install-recommends \
        sudo ca-certificates curl wget git jq file unzip xz-utils zstd python3 >/dev/null
      useradd --create-home --shell /bin/bash "$NEW"
      echo "$NEW ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/job'
  fi
  { echo "IN_IMAGE=$id"; echo "IN_IMAGE_USER=${user:-root}"; } >> "$GITHUB_ENV"
  docker exec "$id" sh -c '. /etc/os-release; echo "steps run in $PRETTY_NAME"'
}

run() {
  local script=$1 name p path="" args=()
  : "${IN_IMAGE:?no image: run in-image.sh setup first}"
  if [ "$IN_IMAGE" = here ]; then exec bash --noprofile --norc -eo pipefail "$script"; fi
  bash "$here/docker-here.sh" open
  # The step's environment, without what describes the machine instead of the job. An -e without a value takes the
  # one from here, so none shows up in a process list.
  while read -r name; do
    case "$name" in
      PATH|HOME|USER|LOGNAME|SHELL|PWD|OLDPWD|SHLVL|HOSTNAME|TMPDIR|MAIL|LS_COLORS|_|BASH*|DOCKER_*|XDG_*|DBUS_*) ;;
      *_PROXY|*_proxy|CURL_CA_BUNDLE|SSL_CERT_*|NODE_EXTRA_CA_CERTS|DENO_CERT|*_CA_BUNDLE|*_CAINFO) ;;
      *) args+=(-e "$name") ;;
    esac
  done < <(compgen -e)
  # Tools that earlier steps put on PATH, where the container has them too.
  while IFS= read -r -d : p; do
    case "$p" in "$work"/*) path+="$p:" ;; esac
  done <<<"$PATH:"
  exec docker exec "${args[@]}" -e IN_IMAGE_PATH="$path" \
    -e GIT_CONFIG_COUNT=1 -e GIT_CONFIG_KEY_0=safe.directory -e GIT_CONFIG_VALUE_0='*' \
    -u "${IN_IMAGE_USER:-root}" -w "$PWD" "$IN_IMAGE" \
    bash --noprofile --norc -c 'export PATH="$IN_IMAGE_PATH$PATH"; export HOME=$(getent passwd "$(id -u)" | cut -d: -f6); exec bash --noprofile --norc -eo pipefail "$0"' "$script"
}

case "${1:-}" in
  setup) shift; [ $# -ge 1 ] || { echo "usage: in-image.sh setup <image> [user]" >&2; exit 2; }; setup "$@" ;;
  '') echo "usage: in-image.sh setup <image> [user] | in-image.sh <script>" >&2; exit 2 ;;
  *) run "$1" ;;
esac

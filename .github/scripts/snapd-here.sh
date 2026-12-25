#!/usr/bin/env bash
# snapd-here.sh: brings snapd to a Linux machine that has none, as our own do. Elsewhere it does nothing.
set -euo pipefail
command -v snap >/dev/null && exit 0
sudo apt-get update -qq
sudo apt-get install -y -qq snapd >/dev/null
sudo systemctl start snapd.socket snapd.service
sudo timeout 120 snap wait system seed.loaded
# snapd refuses a home that is a link; the user's is one there.
home=$(getent passwd "$(id -un)" | cut -d: -f6)
if [ -L "$home" ]; then
  sudo rm "$home"
  sudo install -d -o "$(id -u)" -g "$(id -g)" "$home"
fi
echo "HOME=$home" >> "$GITHUB_ENV"
echo /snap/bin >> "$GITHUB_PATH"

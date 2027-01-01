#!/usr/bin/env bash
# Builds, checks and packages the FreeBSD CLI. freebsd.yml runs it as root in its virtual machine.
#   freebsd-cli.sh <asset> [cargo build option...]
set -euxo pipefail
asset=$1
shift
root=$PWD
# The runner's files named by these are not in the virtual machine.
unset GITHUB_ENV GITHUB_OUTPUT GITHUB_PATH GITHUB_STEP_SUMMARY
export CARGO_TERM_COLOR=never CARGO_TARGET_DIR=/var/tmp/target

bash .github/scripts/exact-toolchain.sh install Cargo.toml
. "$HOME/.cargo/env"
RUSTUP_TOOLCHAIN=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml | head -1)
export RUSTUP_TOOLCHAIN
bash .github/scripts/exact-toolchain.sh assert-env x86_64-unknown-freebsd
cargo build --release --bin freemkv "$@"
bin=/var/tmp/freemkv
cp "$CARGO_TARGET_DIR/release/freemkv" "$bin"
chmod 755 "$bin"

# Only the base system's libraries: nothing a user would have to install.
ldd "$bin"
if ldd "$bin" | grep /usr/local; then echo "::error::the CLI needs a package's library"; exit 1; fi

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
"$bin" --version | grep -F "$version"
FREEMKV_BIN=$bin bash tests/cli-parity.sh check
FMKV_BIN=$bin bash tests/cli-integration.sh

# A virtual CD drive: ctl(4) plays a CD-ROM drive with an image in it, and CAM attaches pass(4)
# and cd(4) as to any other. No proof for a real drive: no unlock commands, AACS or USB bridge.
work=$(mktemp -d /var/tmp/disc.XXXXXX)
chmod 755 "$work"
mkdir "$work/files"
dd if=/dev/random of="$work/files/data.bin" bs=1m count=8 2>/dev/null
mkisofs -quiet -udf -V FREEMKV_TEST -o "$work/disc.iso" "$work/files"
kldload -n ctl
ctladm create -b block -t 5 -S VIRT0001 -o file="$work/disc.iso" -o vendor=FREEMKV
ctladm port -o on -p "$(ctladm portlist -q -f camsim | awk 'NR == 1 { print $1 }')"
for _ in $(seq 30); do
  if camcontrol devlist | grep FREEMKV; then break; fi
  sleep 1
done
node=$(camcontrol devlist | sed -n 's/.*FREEMKV.*(.*\(cd[0-9][0-9]*\).*/\1/p')
[ -n "$node" ] || { camcontrol devlist -v; echo "::error::the virtual drive did not appear"; exit 1; }

"$bin" info disc://
"$bin" info "disc:///dev/$node"
"$bin" "disc:///dev/$node" "iso://$work/copy.iso"
cmp "$work/disc.iso" "$work/copy.iso"

# A normal user is told what to allow.
if su -m nobody -c "HOME=/tmp '$bin' info disc://" > "$work/denied.txt" 2>&1; then
  cat "$work/denied.txt"
  echo "::error::a normal user opened the drive"
  exit 1
fi
cat "$work/denied.txt"
grep E1001 "$work/denied.txt"
grep 'devfs rule' "$work/denied.txt"

cd "$root"
cp "$bin" "$asset"
sha256sum "$asset" > "$asset.sha256"
cat "$asset.sha256"

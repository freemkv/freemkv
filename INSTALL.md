# Installing freemkv

freemkv ships as two builds of the same program, both installed as `freemkv`:

| Build | What you get | `freemkv` with no arguments | `freemkv <args>` |
|-------|--------------|-----------------------------|------------------|
| **App** | Desktop window **and** the full CLI | opens the window | the CLI |
| **CLI** | Command line only, no UI libraries | prints usage (exit 2) | the CLI |

Pick one. **Install only one build at a time**: both put a `freemkv` command
on your `PATH`, and the packages replace each other (the Debian packages and
the Homebrew cask/formula conflict by design).

`freemkv gui` also opens the window in the app build. On Linux, a bare
`freemkv` from the app build prints usage when no display is available
(e.g. over SSH).

Every release is at <https://github.com/freemkv/freemkv/releases/latest>, and
each asset has a matching `<asset>.sha256`. Assets use stable names, so
`https://github.com/freemkv/freemkv/releases/latest/download/<asset>` always
points at the newest release.

## Assets

| Platform | App | CLI |
|----------|-----|-----|
| macOS Apple Silicon | `freemkv-aarch64-macos.zip` | `freemkv-cli-aarch64-macos` |
| macOS Intel | `freemkv-x86_64-macos.zip` | `freemkv-cli-x86_64-macos` |
| Windows x86_64 | `freemkv-x86_64-windows-setup.exe` (installer), `freemkv-x86_64-windows.zip` (portable) | `freemkv-cli-x86_64-windows.exe` |
| Windows ARM64 | `freemkv-aarch64-windows-setup.exe` (installer), `freemkv-aarch64-windows.zip` (portable) | `freemkv-cli-aarch64-windows.exe` |
| Linux x86_64 | `freemkv-amd64.deb`, `freemkv-x86_64-linux.AppImage`, `freemkv-x86_64-linux.flatpak`, `freemkv-amd64.snap` | `freemkv-cli-amd64.deb`, `freemkv-cli-x86_64-linux` |
| Linux arm64 (Raspberry Pi OS 64-bit) | `freemkv-arm64.deb`, `freemkv-aarch64-linux.AppImage` | `freemkv-cli-arm64.deb`, `freemkv-cli-aarch64-linux` |
| Linux armv7 (Raspberry Pi OS 32-bit) | — | `freemkv-cli-armhf.deb`, `freemkv-cli-armv7-linux` |
| FreeBSD 15 x86_64 (experimental) | — | `freemkv-cli-x86_64-freebsd` |
| Server (Docker) | `ghcr.io/freemkv/freemkv-library` for linux/amd64, linux/arm64 and linux/arm/v7 | |

The Linux CLI binaries are static (musl) and need no shared libraries. There
is no 32-bit ARM desktop app: GTK 4.10+ cannot be built and tested on any
hosted 32-bit runner, so armv7 gets the CLI and the server image. The
macOS app is ad-hoc signed, not notarized (see [macOS](#macos) for the first
launch).

The CLI binaries are also still published under their old names
(`freemkv-x86_64-linux`, `freemkv-aarch64-linux`, `freemkv-x86_64-macos`,
`freemkv-aarch64-macos`, `freemkv-x86_64-windows.exe`), so existing download
scripts keep working. These names are deprecated and a later release will drop
them: use the `freemkv-cli-*` names.

## macOS

**App.** Unzip `freemkv-<arch>-macos.zip` and drag `freemkv.app` to
Applications, or:

```bash
brew install --cask freemkv/tap/freemkv
```

The app is not notarized, so macOS blocks its first launch. Open it once, then
allow it under System Settings → Privacy & Security → **Open Anyway**, or clear
the download quarantine yourself:

```bash
xattr -dr com.apple.quarantine /Applications/freemkv.app
```

The cask also links the `freemkv` command. With the `.zip`, link it yourself:

```bash
sudo ln -sf /Applications/freemkv.app/Contents/MacOS/freemkv /usr/local/bin/freemkv
```

**CLI.**

```bash
brew install freemkv/tap/freemkv-cli
```

Or download the binary directly (Apple Silicon shown):

```bash
ASSET=freemkv-cli-aarch64-macos
curl -sLO "https://github.com/freemkv/freemkv/releases/latest/download/${ASSET}"
curl -sLO "https://github.com/freemkv/freemkv/releases/latest/download/${ASSET}.sha256"
shasum -a 256 -c "${ASSET}.sha256"
chmod +x "${ASSET}"
sudo mv "${ASSET}" /usr/local/bin/freemkv
freemkv --version
```

### Native Library service

A binary built with `--features server` can run Library directly on macOS,
including access to USB optical drives. To install its login service from
this checkout:

```bash
macos/install-library-service.sh /absolute/path/to/freemkv
```

The installer uses `~/Library/Application Support/freemkv-library` by default
(`AUTORIP_DIR` and `PORT` can be set for a new installation). It preserves an
existing service's environment and Library settings. Use `--no-start` to only
write the configuration. An already-running service is never restarted by the
installer; log out and back in after its jobs finish to apply an update.

**Reboot library** (System page) relies on this service: the server exits and
launchd's `KeepAlive` starts it again. The installer sets `KeepAlive` to true on
a new install. Reboot trusts only the job launchd has loaded (`launchctl print`),
not the plist file: the loaded job must have `KeepAlive` true, or a condition
that restarts it after a successful exit. A plist edited but not yet loaded
(`launchctl bootout` and `bootstrap` it) does not count. Otherwise, and for a
server started by hand, the reboot is refused with a 409; stop and start it
yourself instead.

The installer also sets `ExitTimeOut` to 130 s, longer than the server's own
116 s stop limit, so launchd does not kill a stop that is still draining. After
re-running the installer over an existing service, log out and back in (or
`launchctl bootout` and `launchctl bootstrap` the job) for launchd to apply it.

The LaunchAgent sets `ProcessType` to `Interactive` so macOS gives Library
app-level resource limits. Leaving this unspecified can throttle SMB moves:
a same-file, same-destination test measured about 11 MiB/s with the default
service policy versus 46 MiB/s with the app policy. Copy chunk size was unchanged.

## Windows

Use the `aarch64` assets on Windows on ARM (Snapdragon, Surface Pro X) and the
`x86_64` ones everywhere else; the x86_64 build also runs emulated on ARM.

**App (installer).** Run `freemkv-<arch>-windows-setup.exe`. It installs for
the current user (no administrator rights) into
`%LOCALAPPDATA%\Programs\freemkv`, adds a Start menu shortcut, and puts the
folder on your user `PATH`. Uninstall from Settings → Apps.

**App (portable).** Unzip `freemkv-<arch>-windows.zip` and keep its two files
together:

- `freemkv.exe` — double-click to open the window.
- `freemkv.com` — the console entry point. Typing `freemkv` in cmd or
  PowerShell runs it (Windows tries `.com` before `.exe`), so commands print
  to the terminal. A bare `freemkv` opens the window and returns the prompt.

Add the folder to your `PATH` to run `freemkv` from anywhere.

**CLI.** Download `freemkv-cli-<arch>-windows.exe`, rename it to
`freemkv.exe`, and place it on your `PATH`.

## Linux

**App — Debian/Ubuntu** (Ubuntu 24.04, Linux Mint 22 or newer; needs GTK 4.10+
and libadwaita 1.4+):

```bash
curl -sLO https://github.com/freemkv/freemkv/releases/latest/download/freemkv-amd64.deb
sudo apt install ./freemkv-amd64.deb
```

On 64-bit ARM (Raspberry Pi OS 64-bit, Ubuntu arm64) use `freemkv-arm64.deb`.

This installs the package `freemkv` and replaces `freemkv-cli` if present.

**App — AppImage:**

```bash
curl -sLO https://github.com/freemkv/freemkv/releases/latest/download/freemkv-x86_64-linux.AppImage
chmod +x freemkv-x86_64-linux.AppImage
./freemkv-x86_64-linux.AppImage
```

On 64-bit ARM use `freemkv-aarch64-linux.AppImage`.

**App — Flatpak:**

```bash
curl -sLO https://github.com/freemkv/freemkv/releases/latest/download/freemkv-x86_64-linux.flatpak
flatpak install --user ./freemkv-x86_64-linux.flatpak
flatpak run org.freemkv.FreeMKV
```

**App — Snap (direct download):**

```bash
curl -sLO https://github.com/freemkv/freemkv/releases/latest/download/freemkv-amd64.snap
curl -sLO https://github.com/freemkv/freemkv/releases/latest/download/freemkv-amd64.snap.sha256
sha256sum -c freemkv-amd64.snap.sha256
sudo snap install --dangerous ./freemkv-amd64.snap
sudo snap connect freemkv:optical-drive
sudo snap connect freemkv:optical-write
```

`--dangerous` installs a snap that is not signed by the Snap Store, so it does
not auto-update: install each new release the same way until the store listing
exists. The snap also provides the CLI, as `freemkv <args>` or, for the CLI's
behaviour on a bare launch, `freemkv.freemkv-cli`
(`sudo snap alias freemkv.freemkv-cli freemkv-cli` names it `freemkv-cli`).

**App — Snap Store** (once published):

```bash
sudo snap install freemkv
```

The snap is strictly confined. freemkv opens the drive for read and write
(its SCSI commands need both), so it needs the `optical-write` plug even just
to read a disc; the read-only `optical-drive` plug alone is not enough. For a
store install, the Snap Store must first allow that connection for freemkv,
and the store listing will not exist before it does; once allowed it
connects automatically. The direct download above connects with
`snap connect` because `--dangerous` installs skip store policy. Connect
`freemkv:removable-media` to save to drives under `/media` or `/mnt`, and
`freemkv:hardware-observe` if drives are not listed. Output is limited to your
home directory (not its hidden folders) and removable media. The snap keeps
its settings and key database under `~/snap/freemkv/current/`, so the
`keydb.cfg` the app reads is there too: **Settings** shows its full path. On the
command line, give that path with `--keydb` (see
[Decryption keys](#decryption-keys)).

**CLI — Debian/Ubuntu:**

```bash
curl -sLO https://github.com/freemkv/freemkv/releases/latest/download/freemkv-cli-amd64.deb
sudo apt install ./freemkv-cli-amd64.deb
```

This installs the package `freemkv-cli` (no dependencies) and replaces the
`freemkv` app package if present. Use `freemkv-cli-arm64.deb` on 64-bit ARM and
`freemkv-cli-armhf.deb` on 32-bit Raspberry Pi OS.

**CLI — static binary** (x86_64 shown; use `freemkv-cli-aarch64-linux` on arm64,
`freemkv-cli-armv7-linux` on 32-bit ARM such as Raspberry Pi OS 32-bit):

```bash
ASSET=freemkv-cli-x86_64-linux
curl -sLO "https://github.com/freemkv/freemkv/releases/latest/download/${ASSET}"
curl -sLO "https://github.com/freemkv/freemkv/releases/latest/download/${ASSET}.sha256"
sha256sum -c "${ASSET}.sha256"
chmod +x "${ASSET}"
sudo mv "${ASSET}" /usr/local/bin/freemkv
freemkv --version
```

### Reading the optical drive without root

On Linux freemkv reads the drive via SCSI generic (`/dev/sr0` / the matching
`/dev/sg*`). Membership in the `cdrom` group is normally enough:

```bash
sudo usermod -aG cdrom "$USER"
# log out / back in (or `newgrp cdrom`) for the group to take effect
```

If your distro doesn't grant the `cdrom` group access to the SCSI generic
node, install a udev rule (see autorip's INSTALL.md for the rule text).

## FreeBSD (experimental)

The command line only, for FreeBSD 15.1 or later on x86_64. It is new and **not yet tried on a
real drive**: CI builds it and copies a disc image from a virtual CD drive. Drive unlocking, AACS
and USB enclosures are untested there. Please report how your drive does.

```sh
ASSET=freemkv-cli-x86_64-freebsd
fetch "https://github.com/freemkv/freemkv/releases/latest/download/${ASSET}"
fetch "https://github.com/freemkv/freemkv/releases/latest/download/${ASSET}.sha256"
sha256sum -c freemkv-cli-x86_64-freebsd.sha256
su root -c "install -m 755 ${ASSET} /usr/local/bin/freemkv"
freemkv --version
```

It needs nothing but the base system. To build it yourself: `pkg install rust git`, then
`cargo build --release`.

freemkv reads the drive through its `pass` device (`disc:///dev/cd0` works too), which only root
may open. To let a normal user in, add to `/etc/devfs.rules`:

```
[localrules=10]
add path 'pass*' mode 0660 group operator
```

Then, as root, turn the rule on and add the user to the group; log out and back in afterwards:

```sh
sysrc devfs_system_ruleset=localrules
service devfs restart
pw groupmod operator -m your-user-name
```

The rule covers the `pass` devices of hard disks too, so allow only users you trust with the
whole machine. `/dev/cd*` and `/dev/xpt0` need no rule.

## Using it

Every operation is `freemkv <source> <dest>` over stream URLs:

```bash
freemkv disc:// mkv://Movie.mkv             # Disc → MKV
freemkv disc:// m2ts://Movie.m2ts            # Disc → raw transport stream
freemkv m2ts://Movie.m2ts mkv://Movie.mkv    # Remux m2ts → MKV
freemkv info disc://                         # Show disc info
```

### Decryption keys

- **DVD (CSS):** works out of the box, no setup.
- **Blu-ray + UHD (AACS):** require a `keydb.cfg`. The command line reads the one
  next to the `freemkv` program itself, or the one `--keydb PATH` names. Fetch one
  and drop it there, or point `update-keys` at a URL:

  ```bash
  freemkv update-keys --url <keydb-url>
  ```

  Where you cannot write next to the program (a `.deb`, the snap, a macOS app
  bundle), give `--keydb PATH` to `update-keys` and to every rip.

  The app reads the path shown in **Settings**, by default `keydb.cfg` in
  `~/Library/Application Support/freemkv` (macOS), `%APPDATA%\freemkv` (Windows)
  or `$XDG_DATA_HOME/freemkv` (Linux).

## Building from source

```bash
cargo build --release --bin freemkv                  # CLI
cargo build --release --bin freemkv --features gui   # app
```

The Linux app build needs the GTK4 and libadwaita development packages
(`libgtk-4-dev libadwaita-1-dev` on Debian/Ubuntu). On Windows, drop
`--bin freemkv` from the app build to also get `freemkv-gui.exe`: the release
ships it as `freemkv.exe`, beside the console image renamed to `freemkv.com`.

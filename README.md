[![Sponsor](https://img.shields.io/badge/Sponsor-%E2%9D%A4-ea4aaa?logo=github-sponsors)](https://github.com/sponsors/MattJackson)
[![Website](https://img.shields.io/badge/website-freemkv.org-2ea44f)](https://freemkv.org)
[![Discord](https://img.shields.io/badge/Discord-join%20chat-5865F2?logo=discord&logoColor=white)](https://discord.gg/yu7xMGTyek)
[![Translation status](https://hosted.weblate.org/widget/freemkv/svg-badge.svg)](https://hosted.weblate.org/engage/freemkv/)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![CI](https://github.com/freemkv/freemkv/actions/workflows/ci.yml/badge.svg)](https://github.com/freemkv/freemkv/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/freemkv/freemkv?label=latest&color=brightgreen)](https://github.com/freemkv/freemkv/releases/latest)
[![codecov](https://codecov.io/gh/freemkv/freemkv/branch/dev/graph/badge.svg)](https://codecov.io/gh/freemkv/freemkv)
[![OpenSSF Best Practices](https://www.bestpractices.dev/projects/14740/badge)](https://www.bestpractices.dev/projects/14740)
[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/freemkv/freemkv/badge)](https://scorecard.dev/viewer/?uri=github.com/freemkv/freemkv)
[![REUSE status](https://api.reuse.software/badge/github.com/freemkv/freemkv)](https://api.reuse.software/info/github.com/freemkv/freemkv)
[![MSRV](https://img.shields.io/badge/MSRV-1.98.1-blue.svg)](#minimum-supported-rust-version)

# freemkv

Open source 4K UHD / Blu-ray / DVD backup tool. It comes as a command-line tool, a native desktop app for macOS, Windows and Linux, and a server with a web UI. On the command line you give a source and a destination; stream URLs let you rip, remux and transfer between any combination of disc, file and network. In the desktop app you pick titles and tracks, choose a format and press Rip. All three use the same engine.

Two builds ship, both installed as `freemkv`: the **app** (the window, plus the full CLI) and the **CLI** (command line only, no UI libraries). Install one or the other.

DVDs (CSS) need no setup. Blu-ray and UHD (AACS) require a `keydb.cfg` supplying disc-specific volume unique keys.

## Quick Start

### 1. Install

**App:** download from the [latest release](https://github.com/freemkv/freemkv/releases/latest) —
`freemkv-<arch>-macos.zip` on macOS, `freemkv-<arch>-windows-setup.exe` (x86_64 or aarch64) on Windows,
`freemkv-amd64.deb` / `freemkv-arm64.deb`, AppImage, Flatpak or Snap (`freemkv-amd64.snap`) on Linux. On macOS: `brew install --cask freemkv/tap/freemkv`.

**CLI:**

```bash
# macOS
brew install freemkv/tap/freemkv-cli

# Linux x86_64 (static; freemkv-cli-aarch64-linux on arm64, freemkv-cli-armv7-linux on 32-bit Raspberry Pi)
curl -fsSLO https://github.com/freemkv/freemkv/releases/latest/download/freemkv-cli-x86_64-linux
curl -fsSLO https://github.com/freemkv/freemkv/releases/latest/download/freemkv-cli-x86_64-linux.sha256
sha256sum -c freemkv-cli-x86_64-linux.sha256
mv freemkv-cli-x86_64-linux freemkv && chmod +x freemkv && sudo mv freemkv /usr/local/bin/

# Windows: download freemkv-cli-x86_64-windows.exe (freemkv-cli-aarch64-windows.exe on ARM),
# rename to freemkv.exe, put it on PATH

# FreeBSD 15 x86_64 (experimental, not yet tried on a real drive): freemkv-cli-x86_64-freebsd, see INSTALL.md
```

See [INSTALL.md](INSTALL.md) for every asset, the `freemkv-cli` `.deb`, checksum
verification, and per-platform steps.

### 2. Set up decryption keys (Blu-ray and UHD)

**DVD:** No setup needed. CSS decryption works out of the box.

**Blu-ray and UHD (AACS):** these need a `keydb.cfg` with the disc keys. No AACS keys are compiled in. The command line reads the `keydb.cfg` next to the `freemkv` program itself, or the one `--keydb PATH` names. Save one there, or download it from a URL:

```bash
freemkv update-keys --url <keydb-url>
```

Without `--keydb PATH`, `update-keys` also writes next to the program. Where you cannot write there (a `.deb`, the snap, a macOS app bundle), give `--keydb PATH` to `update-keys` and to every rip. The app reads the path shown in **Settings** instead: by default `keydb.cfg` in `~/Library/Application Support/freemkv` (macOS), `%APPDATA%\freemkv` (Windows) or `$XDG_DATA_HOME/freemkv` (Linux).

An online key service (`--key-url`, or the one set in Settings) is asked for a disc whose keys your keydb does not have. freemkv sends it what it asks for: samples of the encrypted content, the disc's key files, the Volume ID, and the BD+ files of the disc (`BDSVM/*.svm`, unchanged). The BD+ files can be more than 100 MB. They are sent once per disc, in the background, also when the service has no key for it.

If freemkv cannot unlock a drive's firmware, an AACS disc in it also needs a host certificate. It comes from the same place as the keys: the keydb, the online key service, or both in that order.

### 3. Rip

```bash
freemkv disc:// mkv://Movie.mkv            # Disc to MKV
freemkv disc:// m2ts://Movie.m2ts           # Disc to raw transport stream
freemkv m2ts://Movie.m2ts mkv://Movie.mkv   # Remux m2ts to MKV
freemkv info disc://                        # Show disc info
```

## Desktop app

The app opens a disc, an ISO or a disc folder, lists its titles, and rips the ones you choose.

- **Open:** pick a drive on the start screen, or use File > Open Folder... (Ctrl+Shift+O, Cmd+Shift+O on macOS) for a disc folder, the same source as `dir://`.
- **Titles:** the Titles choice is Automatic, Longest title, All titles or None. Kind (Auto, Movie or TV) decides what Automatic takes: the main feature for a Movie, the episodes for a TV series. While Kind is Auto, it guesses between the two. Audio and Subtitles are chosen the same way, and Settings can remember these choices across restarts.
- **Naming:** Name and Year, plus Season, Disc and First episode unless Kind is Movie; they number the files when the disc is ripped as a TV series. "Saves as" shows the file name before you rip. The filename template in Settings takes `{title}`, `{year}` and `{n}` (the title number), and "Organize into Movies/TV folders" files rips as `Title (Year)/` and `Show (Year)/Season NN/`.
- **TMDB (optional):** add the short "API Key" from [your TMDB account](https://www.themoviedb.org/settings/api) in Settings, on the Output tab, and press Test TMDB key. A disc is then looked up when it opens, and a sure match names its files and episodes. If the match is missing or wrong, use Search TMDB… beside it, or correct Name and Year. A match only names files: picking a result yourself also sets Kind, and nothing else changes which titles are ticked. Turn off "Look discs up on TMDB when they open" to contact TMDB only when you search. This product uses the TMDB API but is not endorsed or certified by TMDB.
- **Progress:** when several titles are ripped, the top bar follows the title being read and restarts for each title. The bottom bar covers the whole job.
- **Linux:** the disc page puts the title tree first, with Kind, Titles, Audio and Subtitles in one row above it. The output folder, format, Eject and Rip Now share one line under it, and the log sits under a draggable divider. The start screen lists each drive as a row and updates as discs come and go.

`freemkv gui` also opens the window from the app build.

## Server and Library

The server build adds `freemkv server`: unattended disc capture, a web UI, and
Library workflows for matching, remuxing and delivering films and episodes.
The container image is `ghcr.io/freemkv/freemkv-library:latest`, with versioned
`vX.Y.Z` tags for reproducible deployments. It supports Linux amd64, arm64 and
arm/v7; the desktop and CLI downloads remain separate.

Start with [the Docker Compose example](docker/docker-compose.example.yml).
Set the host output and staging paths, retain `/config` across upgrades, then
open `http://localhost:8080`. Configure ripping, keys and library destinations
in the web UI. Existing autorip configuration directories remain supported.

The files it makes belong to root unless `PUID` and `PGID` name a user and group;
`UMASK` sets their permissions. The Compose example shows all three.

A source build enables the server with `--features server`; launch it with
`freemkv server`. The `gui` feature enables the desktop shell. With neither
feature, the binary provides the CLI only.

## How It Works

Every operation is `freemkv <source> <dest>`. Sources and destinations are stream URLs.

### Streams

| Stream | Input | Output | URL |
|--------|-------|--------|-----|
| Disc | Yes | -- | `disc://` or `disc:///dev/sg4` |
| ISO | Yes | Yes | `iso://path.iso` |
| Folder | Yes | Yes | `dir://path/`, a decrypted file tree (`VIDEO_TS` / `BDMV`) |
| MKV | Yes | Yes | `mkv://path` |
| M2TS | Yes | Yes | `m2ts://path` |
| MP4 | Yes | Yes | `mp4://path` |
| MPG | Yes | Yes | `mpg://path.mpg`, an MPEG program stream (DVD `.VOB`/`.mpg`); writes MPEG-1/2 video |
| Network | Yes (listen) | Yes (connect) | `network://host:port` |
| Stdio | Yes (stdin) | Yes (stdout) | `stdio://` |
| Null | -- | Yes | `null://` |

Extraction sinks write parts of a title rather than a container: `demux://`
(every track as elementary streams), `video://`, `audio://`, `sub://`,
`chapters://` (Matroska XML), `json://` (title structure) and `fvi://` (a
per-picture video index).

All URLs use the `scheme://path` format. Bare paths are not accepted.

## Examples

### Rip a disc

```bash
freemkv disc:// mkv://Movie.mkv                     # Main feature (the default since 1.6.0)
freemkv disc:// mkv://Movie.mkv -t 1                # Title 1 explicitly
freemkv disc:// mkv://out.mkv -t 1 -t 3             # Titles 1 and 3: out_t1.mkv and out_t3.mkv beside out.mkv
freemkv disc:// mkv://out/ -t all                   # Every title
freemkv disc:// mkv://out/ -t all --source-names    # Every title, named <name>_<source>: disc_00024.mkv, ...
freemkv disc:// iso://Disc.iso                      # Full disc to ISO (decrypted)
freemkv disc:// iso://Disc.iso --raw                # Full disc to ISO (encrypted)
freemkv disc:///dev/sg4 mkv://Movie.mkv -t 1        # Specific drive
freemkv disc:// iso://Disc.iso --multipass          # Sweep with a mapfile; re-run to patch bad sectors
```

### Rip from ISO image

```bash
freemkv iso://Disc.iso mkv://Movie.mkv              # ISO to MKV
freemkv iso://Disc.iso mkv://Movie.mkv -t 1         # Title 1 from ISO
freemkv iso://Disc.iso dir://Movie/                 # Extract the decrypted file tree
freemkv dir://Movie/ mkv://Movie.mkv                # Disc folder to MKV
```

### Remux between formats

```bash
freemkv m2ts://Movie.m2ts mkv://Movie.mkv           # m2ts to MKV
freemkv mkv://Movie.mkv m2ts://Movie.m2ts           # MKV to m2ts
```

### Network streaming (two machines)

Rip on a machine with a disc drive and remux on a faster one:

```
                           TCP
  [Ripper]  ──────────────────────►  [Transcoder]
  disc drive                          fast CPU
  freemkv disc://                     freemkv network://
    network://192.0.2.10:9000            0.0.0.0:9000 mkv://Movie.mkv
```

**On the transcoder** (start it first, it listens):
```bash
freemkv network://0.0.0.0:9000 mkv://Movie.mkv
```

**On the ripper** (connects and streams):
```bash
freemkv disc:// network://192.0.2.10:9000
```

The metadata header is sent first: labels, languages, duration and stream layout. The receiving machine does not need the disc.

### Pipe to other tools

```bash
freemkv disc:// stdio:// | ffmpeg -i pipe:0 -c copy output.mkv
cat raw.m2ts | freemkv stdio:// mkv://Movie.mkv
```

### Benchmark read speed

```bash
freemkv disc:// null://
```

### Inspect metadata

```bash
freemkv info disc://                                # Disc info
freemkv info m2ts://Movie.m2ts                       # File metadata
freemkv info mkv://Movie.mkv                         # MKV track info
```

### Disc info

```
$ freemkv info disc://

Disc: Sample Film
Format: 4K UHD (2L, 90.7 GB)
AACS: Encrypted

Titles

   1. 00800.mpls      2h 35m   88.8 GB  1 clip

      Video:     HEVC 2160p HDR10 BT.2020
                 HEVC 1080p Dolby Vision BT.2020 Dolby Vision EL

      Audio:     English TrueHD 5.1
                 English DD 5.1
                 French DD 5.1
                 German TrueHD 5.1
                 Italian TrueHD 5.1
                 Spanish DD 5.1

      Subtitle:  English
                 French
                 German
```

### DVD disc info

```
$ freemkv info disc://

Disc: Greenland
Format: DVD (1L, 6.3 GB)
CSS: Encrypted

Titles

   1. VTS_02_3.VOB    1h 59m    5.8 GB  0 clips

      Video:     MPEG-2 480i 29.97fps

      Audio:     English DD
                 English DD
                 English DD

      Subtitle:  English
                 Spanish
```

## Select audio and subtitle tracks

Use the one-based numbers shown by `freemkv info` to keep particular tracks:

```sh
freemkv iso://disc.iso mkv://movie.mkv -a 1,3 -s 2
freemkv iso://disc.iso mkv://movie.mkv -a 2 -s eng
```

Audio and subtitles have separate numbering for each title. Subtitle numbering
includes forced tracks. Lists may contain numbers or languages, but cannot mix
them; ranges and zero are invalid. Duplicates are ignored and retained tracks
stay in source order. `all`, `none`, and the default of keeping all still work.
Numeric choices do not influence automatic title selection. For a batch, every
requested number must exist on every selected title; an invalid choice stops
before any media is written. This applies to scanned discs, ISO images and disc
folders with outputs that support stream selection.

## Presentation language and retained audio

Some discs carry the main movie more than once, for example a German and an English
version that share most of their content. To rip the German version while retaining
all of its audio:

```sh
freemkv iso://disc.iso mkv://movie.mkv --presentation-language de --audio all
```

The desktop **Presentation language** preference and server/Library
`presentation_language` setting express the same content preference. Set the desktop
preference before opening the disc. It is independent of **Audio All** and of the
interface-language setting (`--language`); UI locale never chooses disc content.
With no explicit presentation preference, requested audio languages (`-a de`) are the
fallback. Audio All keeps every track in the selected title, not tracks from other
versions. Explicit title choices take precedence.

The main movie is the disc's first title unless another version of it carries more of
the wanted languages. Another version qualifies only when the content it shares with
the first title plays in the same order in both and is more than half of each. This is
the same rule for DVD, Blu-ray, UHD and HD DVD. An extended cut built from the same
scenes qualifies. Trailers that share a logo, single episodes of a play-all, reordered
decoy playlists and separate full copies do not, so the first title is kept. A language
the disc doesn't match also keeps the first title; a tag that is not a language is
refused when you enter it.

## Stream Labels

freemkv also reads the BD-J authoring files on a disc, not just the MPLS playlist data (language code and codec). From them it identifies:

- **Audio purpose:** commentary, descriptive audio, score
- **Codec detail:** TrueHD, Dolby Atmos, DTS-HD MA
- **Forced subtitles:** narrative and foreign-language tracks
- **Language variants:** US vs UK English, Castilian vs Latin Spanish

Labels are kept in the output: MKV track names and M2TS metadata headers carry them.

## Flags

```
-t, --title N       Select title (1-based, repeatable). Default: the main
                    title only; use `-t all` for every title.
    --source-names  When several titles make several files, name each after
                    its title's own source: `00024.mpls` gives
                    `<name>_00024.mkv` instead of `<name>_t<N>.mkv`. A title
                    with no source name, or one that shares it with another
                    selected title, keeps `<name>_t<N>`.
-a, --audio TRACKS  Keep these audio tracks (numbers or languages), or all/none
-s, --subtitles TRACKS
                    Keep these subtitle tracks (numbers or languages), or
                    all/none
    --default-audio-language CODE
                    Default audio track of an MKV, by language. Default: the
                    disc's own default track.
    --presentation-language CODE
                    Prefer the version of the movie in this language
    --keydb PATH    KEYDB.cfg path for Blu-ray / UHD AACS keys
    --key-url URL   Online key service (https only). With --keydb, the
                    keydb is tried first.
    --key-auth TOKEN
                    Bearer token for the key service
    --log-level N   Write a diagnostic log: 1 = warnings, 2 = info,
                    3 = debug, 4 = trace. Off by default.
    --log-file PATH Where to write the log (default: ./log.txt)
-q, --quiet         Suppress output
    --language CODE Interface language, e.g. `de`, `pt-BR`, or `auto` to follow
                    the environment. `--lang` is an accepted alias.
    --raw           Skip decryption (raw encrypted output)
    --multipass     Write and update a mapfile for multipass recovery
    --force         Extract into a non-empty dir:// target
    --share         Submit the drive profile (with info disc://, iso:// or
                    dir://). On a rip, -s means --subtitles.
-m, --mask          Mask serial numbers (with --share)
```

`freemkv help` prints the same list. `freemkv info -v` also takes `--keydb`,
`--key-url` and `--key-auth`. Exit codes: 0 success, 1 failure, 2 usage error,
3 a damaged but usable `disc://` to `iso://` copy, 130 a second Ctrl-C.

## Getting a debug log (for bug reports)

**Desktop app:** choose **Help ▸ Show Log File** (also in **Settings ▸ Advanced**). If there is no log yet, it offers to turn on Debug: accept, repeat what went wrong, and choose it again. The file is `log.txt` in `~/Library/Application Support/freemkv` (macOS), `%LOCALAPPDATA%\freemkv` (Windows) or `$XDG_DATA_HOME/freemkv` (Linux). When it passes 8 MB, the next start keeps it as `log.old.txt` and begins a new one.

**Command line:** no log is written unless you ask. If something fails or hangs, re-run with `--log-level 3`. The log goes to
`log.txt` in the folder you run the command from, or to the file named by `--log-file`.
Nothing is written to the terminal, so stdout stays clean for piping.
`RUST_LOG` overrides `--log-level` if set. Lines about a disc's file system, titles and encryption
have names of their own in it: `RUST_LOG=freemkv=debug,udf=debug,titles=debug,css=debug,aacs=debug`.

```bash
freemkv --log-level 3 --log-file freemkv-debug.log disc:// mkv://"Movie.mkv"
```

Level 3 (debug) is enough for most reports. Use `--log-level 4` (trace) only
when a maintainer asks: it logs every sector and can reach gigabytes on a long
rip. If the rip hangs, wait about 30 seconds, press Ctrl-C and attach the log.
Keys are never written to logs.

## Multi-language

All output, including errors, status and labels, follows your locale. freemkv ships with 29 translations: Catalan, Czech, Danish, Dutch, English, Finnish, French, German, Greek, Hungarian, Indonesian, Italian, Japanese, Korean, Norwegian, Polish, Portuguese (European and Brazilian), Romanian, Russian, Simplified and Traditional Chinese, Slovak, Spanish (European and Latin American), Swedish, Turkish, Ukrainian, and Vietnamese. The catalogs live in [freemkv-i18n](https://github.com/freemkv/freemkv-i18n), which explains how to add a language.

Translations are managed on [Weblate](https://hosted.weblate.org/engage/freemkv/): fix or finish a language in your browser, no code or git needed, and Weblate opens a pull request with your changes.

[![Translation status](https://hosted.weblate.org/widget/freemkv/multi-auto.svg)](https://hosted.weblate.org/engage/freemkv/)

## Building from Source

freemkv isn't on crates.io; install straight from a release tag:
```bash
cargo install --locked --git https://github.com/freemkv/freemkv --tag vX.Y.Z freemkv                   # CLI
cargo install --locked --git https://github.com/freemkv/freemkv --tag vX.Y.Z --features gui freemkv    # app
```

Or clone and build:
```bash
git clone https://github.com/freemkv/freemkv
cd freemkv
cargo build --release                   # CLI
cargo build --release --features gui    # app (Linux: needs libgtk-4-dev libadwaita-1-dev)
```

## Supported Drives

Works with LG, ASUS, HP, and other MediaTek-based BD-RE drives on Linux, macOS, and Windows. FreeBSD is new and not yet tried on a real drive. Run `freemkv info disc://` to check. Supported Pioneer/Renesas drives also have runtime unlock support. Support depends on the drive and firmware; detection alone does not establish that a drive can be unlocked.

## Contributing

Run `freemkv info disc:// --share` to submit your drive's profile and help expand hardware support.

## Project quality

freemkv pursues the [OpenSSF Best Practices](https://www.bestpractices.dev/projects/14740)
badge. Quality is enforced in CI on every change: `cargo fmt --check`,
`cargo clippy --all-targets -D warnings`, the test suite, `cargo-deny` dependency
scanning, and code coverage via [Codecov](https://codecov.io/gh/freemkv/freemkv).
The coverage target is at least 90%; consult Codecov for the measured result.
Coverage includes the server feature and runs the GTK widget gate under a
virtual display alongside unit and integration tests.

Licensing metadata lives in [REUSE.toml](REUSE.toml), with license texts in
[LICENSES](LICENSES). Validate it with `reuse lint`, against the current
[REUSE Specification 3.3](https://reuse.software/spec/).
Every release asset has a SHA-256 checksum file. See
[CONTRIBUTING.md](CONTRIBUTING.md), [GOVERNANCE.md](GOVERNANCE.md),
[ROADMAP.md](ROADMAP.md), and [SECURITY.md](SECURITY.md).

### Media validation

QA runs fixed synthetic media through the CLI on Linux, macOS and Windows.
It checks decoded content, frame/sample counts, timestamps, track metadata and
PGS display/replacement/clear events against committed answers, then compares
platform results. A small DVD image also exercises disc parsing and decoding.
The full DVD/BD/UHD/HD-DVD suite is opt-in through QA's `run_media` input.

With FFmpeg installed, run `python3 tests/media_kat.py --binary target/release/freemkv`.
Run validator regression tests with `python3 -m unittest discover -s tests -p 'test_media*.py'`.
Fixtures contain only generated pixels/audio/subtitles. `--generate` explicitly
rebuilds their answers from authored inputs and FFmpeg, never freemkv output;
normal validation never rewrites them. Review regenerated answers before committing.

### Packaging builds

Flatpak packaging is generated from the current QA candidate and from matching
version tags for releases. The `Flatpak` workflow builds offline, checks the
installed version and GUI startup, and retains the manifest, vendored sources,
lockfile and commit provenance. Stable releases also carry the `.flatpak` and
an offline build package; Flathub acceptance is not required for these builds.

The `Snap` workflow builds the snap for each release candidate (a push to `qa`),
each release tag and each pull request that changes it, installs it and checks the
version, CLI mode, GUI startup and declared interfaces. Stable releases carry
`freemkv-amd64.snap`; store publishing is described in
[packaging/snap/README.md](packaging/snap/README.md).

## Minimum Supported Rust Version

The minimum supported Rust version (MSRV) is **1.98.1**, declared as
`rust-version` in [`Cargo.toml`](Cargo.toml) and enforced in CI on every change.

## License

MIT. Built on [libfreemkv](https://github.com/freemkv/libfreemkv).


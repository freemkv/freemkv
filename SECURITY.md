# Security Policy

## Supported versions

| Version | Supported |
| ------- | --------- |
| 1.8.x   | Yes       |
| < 1.8   | No        |

Only the current 1.8.x line receives security fixes.

## Reporting a vulnerability

Report vulnerabilities privately through GitHub Security Advisories:
https://github.com/freemkv/freemkv/security/advisories/new

Do not open a public issue for a security report. Include the affected
version, steps to reproduce, and the impact you believe the issue has.

## Response time

You will get an initial response within 7 days. Reporters are credited in the
resulting advisory and CHANGELOG unless they ask not to be.

## Assurance case

A short argument for why freemkv is acceptably secure to use, and the evidence
behind each claim:

- **Claim: freemkv does not expose users to unsafe network content.**
  It makes a network call only for something you set up or ask for:
  - **Update check** (app): when you choose it from the menu, GitHub is asked
    for the newest version.
  - **Keydb download:** from the address you give, when you ask for it. The
    server also repeats it once a day. The file is verified before it is saved.
  - **Key service** (`--key-url`, or the service set in Settings): used when a
    disc needs a key. It is told which disc it is and is sent what it asks for:
    samples of the encrypted content, the disc's key files, its Volume ID when
    that is known, and the files of its BD+ copy protection (`BDSVM/*.svm`,
    unchanged, which can be more than 100 MB). Your token goes with it if you
    set one. The BD+ files are sent in the background, also when the service
    has no key for the disc. Nothing is sent when your keydb has the keys. When
    the drive needs a host certificate and the keydb, if it is used, has none
    that works, the service is asked for one with the token alone. Only
    `https://` addresses are accepted.
  - **TMDB:** only with an API key set. The disc label or the name you typed
    goes to `api.themoviedb.org` with that key, and posters come from
    `image.tmdb.org`. The app looks a disc up by itself when it opens, unless
    "Look discs up on TMDB when they open" is off; the server looks up the
    discs it scans and the ISOs it remuxes.
  - **`freemkv info --share`:** posts your drive's profile to GitHub, and only
    after you answer yes to its question.
  - **Server:** webhooks, and other Library servers you connect it to.
  - **`network://` streams** (command line, and the server's network output): the
    video goes to, or is accepted from, the address you give, over plain TCP without
    encryption or a password. Use it only on a network you trust.

  TLS connections go through `ureq`/`rustls`, which validates certificates by
  default (`info --share` uses the system's `curl`). Answers are treated as
  untrusted data and their size is limited. No code is downloaded or executed
  from the network.
- **Claim: released binaries are what the project built.**
  Releases are built by the CI release pipeline from the tagged commit, and each
  download has a SHA-256 checksum beside it that shows a damaged or altered
  download. The checksum comes from the same place as the file, so it does not
  protect against someone who can replace both. The macOS builds are
  not signed with a Developer ID and not notarized; the app has only an ad-hoc
  signature, which does not say who built it. See [INSTALL.md](INSTALL.md#macos)
  for the first launch.
- **Claim: the codebase resists common defects.**
  It is written in Rust (memory safety outside a thin, audited platform-FFI
  layer). Every change must pass `cargo fmt --check`, `cargo clippy
  --all-targets -D warnings`, and the test suite in CI; dependencies are scanned
  with `cargo-deny`, and CI includes leak-, identity-, and comment-guard checks.
- **Claim: secrets are not leaked.**
  No credentials are committed; a leak-guard CI workflow scans changes for
  secrets.
- **Known limitation.** The project is single-maintainer today; see
  [GOVERNANCE.md](GOVERNANCE.md) for the continuity plan and
  [ROADMAP.md](ROADMAP.md) for the effort to add a second maintainer and
  two-person review. The keydb URL may be user-configured to a plain-HTTP
  endpoint; prefer an `https://` source.
- **Known limitation: the Library server (`freemkv server`) has no
  authentication.** Its web pages and API answer anyone who can reach the
  port. State-changing requests are refused when their Origin/Referer names
  another host, but a web page using DNS rebinding sends matching headers, so
  a page the operator visits could change settings or reboot the server.
  Reboots are refused within a minute of a start or of the last request, so
  such a page can reboot it at most once a minute, not hold it in a restart
  loop. Run the Library only
  on a network you trust, and do not expose its port to the internet.

This assurance case is revisited as the threat model and the code change.

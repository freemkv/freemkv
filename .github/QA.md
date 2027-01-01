# The `qa` gate

`dev` → **`qa`** → `main`. Every public freemkv repo follows this.

`dev` is for committing often. `ci.yml` runs every check but full-disc media on
every push — fmt, clippy and unit tests on three platforms, release-profile
tests, CLI integration, the GUI gate, key drift — and the package and release rehearsals
run beside it, so a mistake surfaces on dev while it is still cheap to fix.

`qa` is the release candidate: `promote.yml` moves it to a `dev` whose checks are
green, so `ci.yml` does not run again there. A push to `qa` runs what `dev` did
not: `hash-matrix.yml`, the Snap and Flatpak builds, and `qa.yml`, which is
the full-disc media sign-off and one request to the key server. It reuses green
evidence for the rip-affecting inputs, or stays pending (red) until the one sign-off per release,
`gh workflow run qa.yml --ref qa -f sign_off=true`, rips the full discs. A green
`qa` is the claim "this is production worth".

`main` only ever receives a `qa` that is green: `release-orchestrate.yml` advances
it to the release commit after the tags. [RELEASE.md](../RELEASE.md) has the steps.

When `qa` fails: fix on `dev`, get `dev` green, promote again. Never patch
`qa` directly — a fix that never passed the fast gate has skipped a step, and
`dev` stops being the branch that reflects what is being released.

## Release candidates

Every push to `qa` that starts `qa.yml` stamps `v<version>-rc<N>`, N incrementing.
That answers "which build is on qa, and is it the one I tested?" without anyone
having to remember. When `main` advances, the plain `v<version>` tag is what
ships, and the rc history says how many candidates it took.

The tag is stamped whether the run goes green or red, deliberately — a red
candidate needs a name more than a green one does. `release.yml` excludes
`v*-rc*`, so a candidate never publishes a release.

## Every script that used to be run by hand

The point of this gate is that "did I remember to run that?" stops being a
question. Current state of each:

| script | what it proves | now runs |
|---|---|---|
| `scan-secrets.sh` (private, via `scan-public.sh`) | no private info in any public repo | `promote.yml` + `release-orchestrate.yml` gates, daily `leak-scan.yml` |
| `precommit.sh` — fmt, clippy | style + lint on the CI toolchain | `ci.yml`, every push |
| `precommit.sh` — `cargo test` | the unit suite | `ci.yml`, every push |
| `precommit.sh` — `test --release` | release-profile behaviour | `ci.yml`, every push |
| `precommit.sh` — Linux cross-clippy | cfg-gated code lints on its own target | `ci.yml`, every push: clippy runs on Linux, macOS and Windows |
| `tests/cli-integration.sh` | the whole CLI file surface, ffprobe-verified | `ci.yml`, every push |
| `prerelease.sh` phase 1 (static) | secret scan across public repos | `leak-guard.yml` |
| `prerelease.sh` phase 2 (gate) | per-crate fmt/clippy/test | each repository's `ci.yml` |
| `prerelease.sh` phase 3 (contract) | CLI contract + exit codes | **still manual** |
| `prerelease.sh` phase 4 (media) | real-media rips end to end | `qa.yml` `cli-matrix`, on the sign-off |
| `cli-acceptance.sh` | real-ISO acceptance, ~96 checks | `qa.yml` `cli-matrix`, on the sign-off |

`precommit.sh` stays useful as the *local* fast loop — it is the same gate, run
before you push rather than after. It is no longer the thing standing between a
mistake and a release.

One still-manual row is the honest remainder: the CLI contract check. The media
rows are no longer manual — they run on our own Linux machine against full-size
disc images in R2, described under "the real-media gate" below.

## What runs where, and why

"Every push" below is every push to `dev`, except one that changes only documentation
(the `paths-ignore` lists), and every pull request.

| check | where | trigger |
|---|---|---|
| fmt / clippy / unit tests, on Linux, macOS and Windows | GitHub Actions (`ci.yml`) | every push |
| leak, identity and comment guards | GitHub Actions (`leak-guard.yml`, `identity-guard.yml`, `comment-guard.yml`) | every push, documentation included |
| the CHANGELOG's front-end tags | GitHub Actions (`changelog.yml`, and `promote.yml` for the candidate) | a push that changes the CHANGELOG; every promotion |
| **release-profile tests**, run on Linux and macOS, built on Windows | GitHub Actions (`ci.yml`) | every push |
| **CLI integration, end to end** | GitHub Actions (`ci.yml`, `freemkv`) | every push |
| **cross-platform output parity** | GitHub Actions (`hash-matrix.yml`) | push to `qa` + manual |
| **real-media acceptance, full-size** | our own machine (linux) | `qa` sign-off dispatch — see below |
| **GUI gate** | GitHub Actions (`ci.yml`, linux + windows) | every push |
| mutation runs (~12k mutants, ~1 h) | EC2, sharded | pre-release only |

Mutation testing is deliberately NOT per-push: an hour and real money per run
buys nothing on a commit that only touches a comment. It is a release gate.

## Why `qa.yml` checks siblings out at `qa`, not `dev`

This is not a monorepo. Every job checks out the sibling repos it needs, and
`ci.yml` has always taken them from `dev`. For a `qa` run that is wrong: it
would validate the release candidate against unreleased dev tips, so a green
result would describe a combination that is not the one shipping — the exact
mismatch this branch model exists to prevent.

`qa.yml` pins siblings to `qa`. `ci.yml` runs on `dev` and on pull requests, and
takes them from `dev` (the `checkout-siblings` action picks the branch).

**Consequence: the repos must move to `qa` together.** A crate whose siblings
have not reached `qa` yet cannot resolve them. `promote.yml` moves them all, in
the order a release tags them: `freemkv-unlock` → `libfreemkv` →
`freemkv-keysources` → `freemkv-i18n` → `freemkv-engine` → `bdemu` → `freemkv`.

## Why release-profile tests are a separate gate

The debug suite runs on every dev push. Release is a *different build*:
overflow checks are off, `debug_assert!` is compiled out, and inlining changes
what the optimiser can prove. A test that only passes in debug never guarded
the binary anyone actually ships.

## Two traps the parity job exists to avoid re-learning

1. **`MUX_APP` is written into every MKV.** `libfreemkv/src/mux/mkv.rs` writes
   `MuxingApp`/`WritingApp` = `freemkv <version> (g<sha>)`, and the sha comes
   from **libfreemkv's** `build.rs`. Two runs built from different libfreemkv
   commits produce different output bytes while being functionally identical.
   The job asserts the shas match before it compares hashes, so a red result
   means a real divergence rather than a version stamp.
2. **ffmpeg differs per platform.** Generating the media on each runner bakes
   that runner's encoder into the input. The media is generated once and
   shared as an artifact.

Both produce a red build that looks like a defect and is not one.

## What the GUI gate covers

`ci.yml`'s `gui-gate` starts the Linux app (on a virtual display) and the Windows
app. The app checks itself over a synthetic Blu-ray folder: the title tree, the
Settings paths and every dropdown must show whole, in English, German and Arabic,
at 100% and at 150% (Windows) or 200% (Linux). It also captures every screen for the
`ui-screenshots` gallery.

It does not click through the app from outside, and there is no macOS leg: on
macOS the app is linted and its tests run, but no window is opened. Both would
need a logged-in desktop, which the hosted runners do not give us.

## The real-media gate

`disc://` and real `iso://` need media no hosted runner has: hosted runners
ship ~14 GB of disk against a 34 GB Blu-ray and a 53 GB UHD. So `qa.yml` runs
the acceptance suite on **our own Linux machine** against full-size disc images
held in a private R2 bucket. The question it answers is "does Linux make the same
hashes as the last release": Windows is covered by the hosted `ci.yml` and
`windows-app.yml` jobs.

| job | what it does |
|---|---|
| `build-cli` | builds the one static CLI every leg runs, and records its hash |
| `disc (dvd)`, `(hddvd)`, `(bd)`, `(uhd)` | one after another: runs `cli-acceptance.sh` with this disc alone and hashes every output |
| `cli-matrix (linux)` | puts the four answers together and compares them with the pinned release manifests |

**One leg per disc.** An image and its rip together need up to 110 GB, more than
a machine can lend. A leg copies a DVD or HD DVD image, but reads a Blu-ray or UHD
image in place over the network (`open-disc.sh`), so that only the rip is on disk, and ends itself before it uses too much of it
(`disk-watch.sh`). The suite names every check it skips for a missing disc;
`media_history.py` accepts a leg only if it skipped exactly the other discs'
checks, so together the legs skip nothing. The checks without a disc run in every
leg and must give the same answer in each.

**Fixtures — one per family**, in the bucket named by the `FMKV_DISCS_BUCKET` secret:
`dvd.iso` (CSS), `bd.iso` (AACS v1), `uhd.iso` (AACS 2.0), `hddvd.iso`
(MPEG-PS/VC-1). ~110 GiB. Their sizes and ETags are pinned in
`tests/media-gate-policy.json`; an object that differs is refused. The legs hold a
key that can only read this bucket; only `publish-media-history` can write to it.

**Keys — BOTH sources, because neither covers everything.**
`FMKV_KEY_URL` / `FMKV_KEY_AUTH` (repo secrets) point at the online key
service, the one autorip ships with by default; `keydb.cfg` is fetched from
the fixtures bucket alongside the discs. That pairing is what a real user has,
and it is also what the fixtures require:

- the online service had **no key for the Blu-ray fixture** — the first run
  got through the whole DVD and then died on `E7022 No key source has a
  decryption key for this disc (id: 20312DAD...)`. The keydb holds it.
- the keydb has **no entry for the UHD fixture** — a keydb holds VUKs only for
  discs it has already seen. The service serves it.

So each family also exercises a different key path, which one source alone
would not. With a service configured the suite treats a skip as a FAILURE
(`EXPECTED_SKIPS` is emptied), so a key gap can no longer hide as a skip.

**The host certificate.** The last step of `plan-media` asks the real key server for a host
certificate (`tests/live_host_cert.rs`), through the same sources a drive's scan asks, and
runs the login's own checks on the answer: length, type, AACS LA signature, private key. It
makes one request per `qa.yml` run, as each costs quota, and prints neither the certificate
nor the URL or token. A failure names the check or the HTTP status, and no disc is read
after one. No drive takes part, so a drive that refuses the certificate (a revoked one,
say) is not covered. Every push to `qa` runs it.
`gh workflow run qa.yml --ref dev` runs it earlier, without a disc, but `media-verdict` is
red there and `promote.yml` then refuses that `dev` commit.

**The sign-off is asked for.** Nothing touches real media until a person
dispatches it, and promote only moves qa to dev shas whose `ci.yml` (lint, unit
and release-profile suites, the Windows build, CLI integration, the GUI gate)
is green. The legs start after `plan-media` and `build-cli`, on the qa sign-off
dispatch, never on a push. `trial=true` (qa or dev) runs them without recording
evidence, history or tags, all of them or some:
`gh workflow run qa.yml --ref dev -f trial=true -f discs='["dvd"]'`. With
`-f machine=ubuntu-24.04` (or `ubuntu-24.04-arm`) a trial runs on GitHub's machines.
The legs run the arm64 CLI; the pinned answers were made with the x86_64 one, so a
green comparison also says that the two agree.

**Release comparisons run the candidate once.** `tests/media-baseline.json`
pins SHA-256 digests for the historical manifests in the same bucket as the
disc fixtures (`media-history/v1/<version>/<target>/<sha256>.json`). `cli-matrix`
downloads those small manifests, verifies their bytes, fixture pins,
harness, toolchain and hash method, then compares the candidate output against
every listed released version: media files on their stream content and timing
(ffmpeg `framecrc` plus stream and chapter metadata), other files byte for byte,
and any difference must be listed with both hashes and a reason. Routine QA
never rebuilds or rerips history. Each green
QA run also writes immutable candidate manifests under
`media-history/v1/candidates/<version>/<run>/<target>/<sha256>.json` for use as
the next release's historical answer. When preparing 1.8.6, add the approved
1.8.5 Linux manifest digest to `media-baseline.json` while retaining
1.8.4, so both previous releases are checked. An incompatible toolchain or
fixture set requires a new explicitly pinned history epoch; it cannot silently
pass by comparing unlike inputs.

After a fixture replacement the reference has to be made again: build the pinned
release, run each leg with it (`media_history.py --record-baseline`), publish the
manifest and pin its SHA-256 digest in `media-baseline.json`. No workflow does this
at present.

### What this gate does NOT cover

CI and QA use Ubuntu 24.04 explicitly and install dependencies through the main
Ubuntu HTTPS archive instead of the slow Azure mirror. Installation has a five-minute
deadline and bounded network retries.

If the hosted key-service canary fails only at the transport layer, QA requires
a fresh run of the discs, even if older media evidence exists. The acceptance
suite must prove the service and decrypted outputs there. An HTTP
authentication error, wrong key, or malformed response still fails preflight.

Media hash collection
processes up to sixteen files at a time with the same hash method, and reads each
media file once for both of its hashes.

**macOS, on full-size media.** Not run. macOS is compared on hosted runners by `hash-matrix.yml`, against synthetic media and a
35 MB DVD fixture — so the mux and the UDF walk are proven there; what is not
proven on macOS is full-size, multi-family real media.

**Seamlessly branched titles.** The UHD fixture is a single-clip title. The
suite previously defaulted to a branched one specifically to exercise the
multi-clip seam join; swapping `uhd.iso` for a branched disc restores that
coverage without any CI change.

**3D folders as `dir://` inputs.** The Blu-ray fixture has `BDMV/STREAM/SSIF`.
The folder backup is checked for exact file parity, valid navigation, and
libbluray recognition on Linux, but freemkv's synthetic UDF reader explicitly
rejects 3D folders with E9061 because it cannot represent the shared SSIF
extents. The QA gate asserts that refusal rather than claiming a keyless
`dir://` title rip succeeded. It still compares source and decrypted ISO title
content, and requires folder title parity for fixtures without SSIF.

Both are stated here rather than left implicit, because a green `qa` should
mean a known thing. The two most recent shipped defects — multi-clip A/V
drift, and a CSS false-positive that silently destroyed a DVD's title table —
were both invisible to every hardware-free check, which is what this gate
exists for.

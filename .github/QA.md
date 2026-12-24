# The `qa` gate

`dev` → **`qa`** → `main`. Every public freemkv repo follows this.

`dev` is for committing often. `ci.yml` runs every check but full-disc media on
every push — fmt, clippy and unit tests on three platforms, release-profile
tests, CLI integration, the GUI gate, key drift — and the package and release rehearsals
run beside it, so a mistake surfaces on dev while it is still cheap to fix.

`qa` is the release candidate: `promote.yml` moves it to a `dev` whose checks are
green, so `ci.yml` does not run again there. A push to `qa` runs what `dev` did
not: `hash-matrix.yml`, the Snap and Flatpak builds, and `qa.yml`, which is only
the full-disc media sign-off. It reuses green evidence for the rip-affecting
inputs, or stays pending (red) until the one sign-off per release,
`gh workflow run qa.yml --ref qa -f sign_off=true`, runs the EC2 matrix. A green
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
rows are no longer manual — they run on ephemeral EC2 runners against full-size
disc images in S3, described under "the real-media gate" below.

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
| **real-media acceptance, full-size** | ephemeral EC2 (linux) | `qa` sign-off dispatch — see below |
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
at 100% and 150%. It also captures every screen for the `ui-screenshots` gallery.

It does not click through the app from outside, and there is no macOS leg: on
macOS the app is linted and its tests run, but no window is opened. Both would
need a logged-in desktop, which the hosted runners do not give us.

## The real-media gate

`disc://` and real `iso://` need media no hosted runner has: hosted runners
ship ~14 GB of disk against a 34 GB Blu-ray and a 53 GB UHD. So `qa.yml` runs
the acceptance suite on **one ephemeral Linux EC2 runner** against full-size
disc images held in S3. The question it answers is "does Linux make the same
hashes as the last release": Windows is covered by the hosted `ci.yml` and
`windows-app.yml` jobs, not by a second EC2 leg.

| job | what it does |
|---|---|
| `launch` | mints a single-use registration token and starts one EC2 instance |
| `cli-matrix (linux)` | builds the CLI, fetches the fixtures, runs `cli-acceptance.sh`, hashes every output and compares it with the pinned release manifests |

**Instance store.** The policy's Linux types all carry local NVMe
(`c6id`/`m6id`), and `user-data-linux.sh` mounts it as the runner's work dir,
so the fixtures, the build and the suite's outputs never touch the EBS root.
That volume (gp3, 500 MB/s) capped the fetch and every full-disc rip. A type
without instance store falls back to the root volume.

**Fixtures — one per family**, in the bucket named by the `FMKV_FIXTURES_BUCKET` secret:
`dvd.iso` (CSS), `bd.iso` (AACS v1), `uhd.iso` (AACS 2.0), `hddvd.iso`
(MPEG-PS/VC-1). ~110 GiB, held for the whole run rather than fetched per rip,
because the format, selection and `dir://` groups revisit them.

**Keys — BOTH sources, because neither covers everything.**
`FMKV_KEY_URL` / `FMKV_KEY_AUTH` (repo secrets) point at the online key
service, the one autorip ships with by default; `keydb.cfg` is fetched from
the fixtures bucket alongside the discs. That pairing is what a real user has,
and it is also what the fixtures require:

- the online service had **no key for the Blu-ray fixture** — the first EC2 run
  got through the whole DVD and then died on `E7022 No key source has a
  decryption key for this disc (id: 20312DAD...)`. The keydb holds it.
- the keydb has **no entry for the UHD fixture** — a keydb holds VUKs only for
  discs it has already seen. The service serves it.

So each family also exercises a different key path, which one source alone
would not. With a service configured the suite treats a skip as a FAILURE
(`EXPECTED_SKIPS` is emptied), so a key gap can no longer hide as a skip.

The job checks both secrets are set BEFORE fetching 121 GiB, because otherwise
the run gets six minutes in, rips the DVD fine (CSS needs no key) and only then
reports a key error that reads like a media defect.

**Teardown — independent mechanisms**, because each can fail alone:
`--ephemeral` de-registers the runner after one job; `shutdown` against
`InstanceInitiatedShutdownBehavior=terminate` deletes the instance and its
volume; the in-instance 90-min self-destruct stops a hung box; and the `launch`
job's `if: always()` Tear down step at the end of qa.yml terminates every
instance tagged `launched-by=<run id>` (success, failure or cancel). There is no
scheduled sweeper.

**Cost control is the sign-off.** Nothing touches real media until a person
dispatches it, and promote only moves qa to dev shas whose `ci.yml` (lint, unit
and release-profile suites, the Windows build, CLI integration, the GUI gate)
is green, so a typo cannot burn a two-hour rip. The EC2 matrix starts right
after `plan-media`, on the qa sign-off dispatch, never on a push. A single
explicit dev dispatch can record a new historical fixture epoch, and
`trial=true` (qa or dev) times the leg without recording evidence, history or
tags: `gh workflow run qa.yml --ref dev -f trial=true`.

**Release comparisons run the candidate once.** `tests/media-baseline.json`
pins SHA-256 digests for the historical manifests in the same S3 bucket as the
disc fixtures (`media-history/v1/<version>/<target>/<sha256>.json`). The EC2
leg downloads those small manifests, verifies their bytes, fixture pins,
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

To create a deliberate 1.8.4 reference epoch after a fixture replacement, dispatch
`qa.yml` from `dev` with `record_baseline=true` (this forces a fresh EC2 media run).
The Linux leg rebuilds the exact six pinned 1.8.4 revisions and saves only its
reference manifest. The workflow publishes those manifests immutably
under the normal versioned history keys. This mode skips candidate media evidence
and the release verdict; it cannot certify a candidate. After the manifests are
published, update `media-baseline.json` with its SHA-256 digest, land that
pin update on dev, then promote normally. Routine QA leaves `record_baseline=false`
and remains candidate-only.

### What this gate does NOT cover

CI and QA use Ubuntu 24.04 explicitly and install dependencies through the main
Ubuntu HTTPS archive instead of the slow Azure mirror. Installation has a five-minute
deadline and bounded network retries.

If the hosted key-service canary fails only at the transport layer, QA requires
a fresh EC2 media run, even if older media evidence exists. The acceptance
suite must prove the service and decrypted outputs there. An HTTP
authentication error, wrong key, or malformed response still fails preflight.

A runner that stops before taking its media job is replaced once using the same
launch path, a fresh registration token, and a refreshed launch record. This
keeps a transient bootstrap failure from failing the run. Media hash collection
processes up to sixteen files at a time with the same hash method, and reads each
media file once for both of its hashes.

**macOS, on full-size media.** EC2 Mac requires a Dedicated Host with a
24-hour minimum allocation, which is not worth it per qa push. macOS is still
compared on hosted runners by `hash-matrix.yml`, against synthetic media and a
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

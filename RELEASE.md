# Releasing freemkv

For the maintainer. A release is two GitHub Actions runs with a sign-off between
them. Nothing is tagged, or pushed to `qa` or `main`, by hand, and there is no
release script: the steps live in [`promote.yml`](.github/workflows/promote.yml) and
[`release-orchestrate.yml`](.github/workflows/release-orchestrate.yml).

All crates are released together under one version, in this order:
`freemkv-unlock`, `libfreemkv`, `freemkv-keysources`, `freemkv-i18n`,
`freemkv-engine`, `bdemu`, `freemkv`. They depend on each other by git tag;
nothing is published to crates.io.

| Branch | What it is |
|--------|------------|
| `dev`  | where work lands |
| `qa`   | the candidate; `promote.yml` moves it, and a release adds its version commit |
| `main` | the last release; only `release-orchestrate.yml` moves it |

Never commit to `qa` or `main` yourself: the workflows refuse when either has a
commit that `dev` does not have.

## 1. Prepare on `dev`

- `CHANGELOG.md` in every repository that has one: a `## [X.Y.Z] — UNRELEASED`
  section with content. The release puts the date in. In this repository each line
  names the front ends it covers; `promote.yml` checks that.
- [`.github/release-notes/X.Y.Z.md`](.github/release-notes) here: the notes for
  users. The release publishes them on the website.
- The same version in every repository's `Cargo.toml`. It may still be the last
  one: the release sets the new version, the dependency tags and the lock files.
- CI green on `dev` in every repository, and here also the package builds: `Release`,
  `Debian package`, `AppImage`, `RPM package`, `Arch Linux package` and `Windows app`.
  They run on `dev` only. `promote.yml` does not wait for the first three, but the
  release refuses without them.

## 2. Promote `dev` to `qa`

```bash
gh workflow run promote.yml --repo freemkv/freemkv --ref dev                    # checks only
gh workflow run promote.yml --repo freemkv/freemkv --ref dev -f dry_run=false   # moves qa
```

`--ref dev` uses the workflow as it is on `dev`; without it GitHub runs the copy on
`main`, which is the last release's. The workflow checks every repository first and
moves none if one is not ready. A push that changed only documentation has no CI run of
its own; the last commit that CI ran on counts then. Afterwards it starts `qa`
again where a dependency has moved.

## 3. Sign off on `qa`

A push to `qa` starts [`qa.yml`](.github/workflows/qa.yml),
[`hash-matrix.yml`](.github/workflows/hash-matrix.yml) and the Snap and Flatpak
builds. `qa.yml` stays red until there is evidence from full-size discs for this
code. If that is why it is red, and everything else is green, on `dev` too, sign off:

```bash
gh workflow run qa.yml --repo freemkv/freemkv --ref qa -f sign_off=true
```

It reuses evidence from an earlier run if nothing that affects a rip has changed,
and otherwise rips the discs on our own Linux machine.
[`.github/QA.md`](.github/QA.md) says what it covers.

If something is wrong, fix it on `dev` and go back to step 2.

## 4. Release

```bash
gh workflow run release-orchestrate.yml --repo freemkv/freemkv --ref dev -f version=X.Y.Z                    # prints the steps
gh workflow run release-orchestrate.yml --repo freemkv/freemkv --ref dev -f version=X.Y.Z -f dry_run=false   # releases
```

Before the first tag it checks that `qa` is green in every repository, that `main`
and `dev` have nothing `qa` lacks, that the media evidence belongs to these
commits, and that the changelogs and release notes are there. Do not push to `dev`
or `qa` while it runs. Then it

1. sets the version, commits and tags each repository, in the order above. The tag
   on `freemkv` starts the builds and the GitHub release;
2. waits until every download and every install channel has the new version;
3. moves `main`, `qa` and `dev` to the release commit;
4. updates the website, checks its download links, and announces the release last.

## If it stops partway

Fix the cause, then start `release-orchestrate.yml` again **with the same
version**. It works out how far it got: a repository that is already tagged is
skipped, one whose version commit was pushed without its tag is judged by the
commit before it, and once `freemkv` is tagged only the remaining steps run.

- Do not commit to `dev` or `qa` in between. A tag that is no longer where `qa` is
  makes it refuse.
- Never move or delete a tag that is public. If the released code is wrong, fix it
  on `dev` and release the next version.
- If it stopped twice, on different days, before `freemkv` itself was tagged, it
  can refuse to go on: the second day's date is a second commit.
- "cannot read …" means GitHub did not answer. It refuses rather than guess; start
  it again.
- If a download is missing after the tag, re-run the failed job of the tag's run.
  `deb.yml`, `rpm.yml` and `arch.yml` can also add their packages to a published
  release: start them with its tag as the `tag` input.

## Release candidates

Each push to `qa` that starts `qa.yml` is tagged `vX.Y.Z-rcN` and gets a server
image with that tag. No downloads are published for it.

# Release checklist

How to release RDA. All published crates share one version and are released
together; a release is started by hand and nothing is published automatically.

## What gets published

The crates with `publish = false` in their `Cargo.toml` are never uploaded:
examples, benchmarks and internal tools. `cargo xtask publish-check` lists
the crates that are published, in the order they must be uploaded (each
crate after the crates it depends on). For 0.1.0 that is:

1. `rda-base`
2. `rda-macros`
3. `rda-model`
4. `rda-rt`
5. `rda-store`
6. `rda-cache`
7. `rda-http`
8. `rda-postgres`
9. `rda-voice`
10. `rda-cli`
11. `rda-gateway`
12. `rda-lavalink`
13. `rda-kafka`
14. `rda-nats`
15. `rda-redis`
16. `rda`
17. `rda-proxy`
18. `rda-test`

A new crate joins this list in its first release: add the package
metadata, copy `LICENSE-MIT` and `LICENSE-APACHE` from the workspace root
into its directory (and
`THIRD-PARTY-NOTICES.md` if it has generated code), and add it to
`release-plz.toml` with `version_group = "rda"`. `cargo xtask publish-check`
reports anything that is missing.

## One-time setup (before the first release)

- [ ] **Crate names are still free** on crates.io: open
      `https://crates.io/crates/<name>` for every crate above. If a name is
      taken, stop and rename before releasing anything.
- [ ] **`crates-io` environment** exists in the repository settings
      (Settings > Environments), with the maintainer as a required reviewer
      and deployments limited to the `main` branch.
- [ ] **Trusted Publishing is configured** on crates.io for every published
      crate (crate settings > Trusted Publishing > GitHub): owner `rda-rs`,
      repository `rda`, workflow `release.yml`, environment `crates-io`.
      If crates.io only allows this for crates that already exist, publish
      0.1.0 with a token instead:
      1. Create an API token on crates.io with the `publish-new` and
         `publish-update` scopes, limited to the crate names above, with a
         short expiry.
      2. Store it as the `CARGO_REGISTRY_TOKEN` secret of the `crates-io`
         environment.
      3. Run the publish step below with **use-api-token** checked.
      4. Delete the secret, revoke the token, then configure Trusted
         Publishing for every crate.
- [ ] **Actions are pinned**: in `.github/workflows/release.yml`, replace the
      version tags of `release-plz/action` and `rust-lang/crates-io-auth-action`
      with full commit SHAs (keep the tag as a comment).
- [ ] **A second owner** is added on crates.io after the first publish
      (`cargo owner --add github:rda-rs:owners <crate>` for every crate), so
      publishing never depends on one account.

## Before every release

- [ ] **CI is green on `main`**, including the MSRV, wasm32, packaging and
      publish-check jobs. Pushes test on Linux only: start **Actions > CI >
      Run workflow** on `main` for the Windows, macOS and full MSRV tests
      (they also run nightly), and wait for it to pass.
- [ ] **Canary**: the canary bot has run the release commit for at least
      24 hours without new errors, disconnect loops or unexpected rate limits.
- [ ] **No benchmark regression** against the previous release (once
      benchmarks exist).
- [ ] **All examples compile**:
      `cargo clippy -p rda-examples -p rda-bench --all-targets -- -D warnings`
- [ ] **CHANGELOG reviewed**: the notes under "Unreleased" are complete,
      user-facing and grouped (Breaking, Security, Discord API, Features,
      Fixes). Rename the section to `## [X.Y.Z] - YYYY-MM-DD` and start a new
      empty "Unreleased" section. `git cliff --unreleased` drafts the list of
      user-visible commits to compare against.
- [ ] **Migration note** written for every breaking change (not needed for
      0.1.0).
- [ ] **Compatibility matrix current** in `README.md` and
      `docs/guide/compatibility.md`: Rust version, Tokio, Discord API version,
      compression modes, platforms and wasm32 crates, features.
- [ ] **README status** matches the release (for 0.1.0: remove the "not
      released yet, don't depend on it" note, and depend on `rda = "0.1"`
      instead of the git repository in "A first bot").
- [ ] **Local checks pass**:

      ```sh
      cargo xtask check-layers
      cargo xtask publish-check
      cargo package -p rda-base -p rda-macros -p rda-model -p rda-rt \
        -p rda-store -p rda-cache -p rda-http -p rda-postgres -p rda-voice \
        -p rda-cli -p rda-gateway -p rda-lavalink -p rda-kafka -p rda-nats \
        -p rda-redis -p rda -p rda-proxy -p rda-test
      ```

      `cargo package` builds each crate from its packaged sources and uploads
      nothing. Package the crates in one command: packaging a single crate
      fails while its internal dependencies are not on crates.io yet.

## Releasing

All steps run from **Actions > Release > Run workflow** on `main`.

1. **Release pull request** (mode `release-pr`). release-plz bumps the
   versions of all published crates together, based on the conventional
   commits since the last release, and opens a pull request. Review the new
   version, commit the CHANGELOG edits from the checklist above to the same
   branch and merge it. For 0.1.0 the versions are already `0.1.0` and
   release-plz may open no pull request; merge the CHANGELOG edits normally.
   Pull requests opened by the workflow do not trigger CI by themselves; push
   an empty commit or re-run CI on them before merging.
2. **Dry run** (mode `dry-run`). Runs `publish-check` and
   `cargo publish --dry-run` for every published crate. Nothing is uploaded.
3. **Publish** (mode `publish`). Approve the `crates-io` environment when
   asked. release-plz uploads every unpublished version in dependency order,
   runs cargo-semver-checks against the previous release, pushes the
   `vX.Y.Z` tag and creates a draft GitHub release.

## After releasing

- [ ] Every crate shows the new version on crates.io and its docs.rs build
      succeeded.
- [ ] Paste the version's "Highlights" from CHANGELOG.md into the draft GitHub
      release (its generated body only links the changelog, since the full
      section is longer than GitHub allows) and publish it.
- [ ] After the first release: remove `continue-on-error` from the semver job
      in `.github/workflows/ci.yml`, so breaking changes fail CI from now on.
- [ ] If a token was used, it is revoked and Trusted Publishing is configured.

## If a publish fails halfway

crates.io never accepts the same version twice and a published version cannot
be deleted, only yanked. If the publish step stops after some crates were
uploaded, fix the cause on `main` without changing the crates that were
already uploaded and run the publish step again: release-plz skips the
versions that are already on crates.io and continues with the rest. If an
uploaded crate itself needs a fix, release a new patch version of the whole
train instead.
Never yank a crate that other published crates of the same release depend on.

Without the workflow, the same upload can be done by hand from a clean
checkout of the release commit (one command, in dependency order):

```sh
cargo publish -p rda-base -p rda-macros -p rda-model -p rda-rt \
  -p rda-store -p rda-cache -p rda-http -p rda-gateway -p rda -p rda-test
```

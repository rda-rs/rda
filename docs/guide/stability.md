# Versions and stability

RDA is at 0.x. What that means for your bot:

- **Patch releases** (0.1.0 to 0.1.1) do not break your code. They add
  features, fix bugs and follow changes on Discord's side.
- **Minor releases** (0.1 to 0.2) can break it. The
  [changelog](../../CHANGELOG.md) lists every breaking change with what to
  write instead, and [Upgrade from 0.1.1](upgrading.md) has the common ones.
- **Only the latest release** gets fixes, including security fixes.
- `rda = "0.1"` in `Cargo.toml` takes patch releases and never a minor one,
  so nothing changes until you decide to.
- The minimum Rust version is 1.95. A patch release does not raise it.

Every release is checked against the last one with
[`cargo-semver-checks`](https://github.com/obi1kenobi/cargo-semver-checks).
Use the `rda` crate alone where you can; if you also depend on `rda-http`
or another crate directly, keep all of them on the same version.

To report a vulnerability, see [SECURITY.md](../../.github/SECURITY.md).

## What may change at any time

- Features named `unstable-*`, items hidden from the documentation, and the
  test kit `rda-test`.
- The wording of logs and error messages. Match on error kinds and codes,
  never on text.
- Default timeouts, retry counts, cache sizes and similar values. Set one
  yourself if your bot depends on it.

## When Discord changes something

New fields and values do not break your bot: types can grow, and a value
RDA does not know yet arrives as `Unknown`. When Discord announces that it
removes something, RDA marks it as deprecated, and the note says until when
it works and what to use instead. The bot also logs a warning the first
time it uses a deprecated endpoint or field, and counts each use in the
metric `rda_deprecated_usage_total`.

## After 1.0

From 1.0 on, only major releases (1.x to 2.0) can break your code, at most
once a year and after a deprecation. The full rules, prepared for that
release, are in [The 1.0 promise](stability-1.0.md).

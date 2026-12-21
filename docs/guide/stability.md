# Stability and support

What RDA promises about its API from 1.0 on, what it leaves out, how
changes on Discord's side reach your bot, and which releases receive
fixes. RDA has not reached 1.0 yet; until then the rules in
[Before 1.0](#before-10) apply.

## What 1.0 means

From 1.0.0 on, RDA follows [semantic versioning](https://semver.org/) for
every published crate:

- **Patch releases** (1.4.0 to 1.4.1) fix bugs and add what Discord adds
  (fields, enum values, endpoints, events). They never break code that
  compiled against the previous patch.
- **Minor releases** (1.4 to 1.5) add API, deprecate API, may raise the
  minimum Rust version (see [MSRV](#minimum-rust-version-msrv)) and may
  change defaults listed under [Not covered](#what-is-not-covered). They
  never remove or change a covered item.
- **Major releases** (1.x to 2.0) are the only place where covered items
  are removed or changed. There is at most one major release a year, and
  every removal is announced by a deprecation in an earlier minor release
  (see [Deprecations](#deprecations)).

All crates of the workspace share one version and are released together;
they pin each other's exact versions. Depending only on `rda` keeps them in
step for you. If you depend on lower-level crates (`rda-http`,
`rda-gateway`, ...) directly, upgrade them all to the same version at once.

Every pull request and every release is checked with
[`cargo-semver-checks`](https://github.com/obi1kenobi/cargo-semver-checks)
against the last release, so an accidental breaking change fails the build
instead of reaching you.

## What is covered

- Every public item (module, type, trait, function, method, field,
  constant, macro) that you can reach without an `unstable-*` feature and
  that is shown in the API documentation.
- Feature flags: their names and what they enable. Features are additive:
  enabling one never removes or changes what another provides. The
  default feature set only grows by features that change nothing for code
  that did not ask for them.
- Metric names and label names in `rda::metrics` (`rda_base::metrics`):
  dashboards and alerts written against them keep working.
- The `commands.lock` and `skus.lock` file formats.
- The command-line interfaces of the `rda` and `rda-proxy` tools:
  subcommands, flags, environment variables and exit codes.
- Data RDA writes to a store (Redis and Postgres keys and tables, the
  `LocalStore` file, job records, session snapshots) and to an event
  broker (event envelopes; Redis stream, NATS stream and subject, and
  Kafka topic names): a 1.x release reads what earlier 1.x releases wrote,
  so workers and gateway proxies of different 1.x releases work together
  during a rolling upgrade.

## What is not covered

These may change in any release, including a patch release:

- **`unstable-*` features** and everything they enable, on `rda` and on the
  lower-level crates: today `unstable-event-source` on `rda`,
  `unstable-broker` on `rda-redis`, and `unstable-event-source` and
  `unstable-conformance` on `rda-gateway`. They are stabilized under a
  name without the prefix when they are ready; the old name then stays as
  an alias until the next major release. A stable feature of `rda` never
  exposes an unstable API in `rda`'s own items. The worker features
  (`broker`, `nats`, `kafka`) turn the gateway's event source layer on
  internally; what that makes reachable in the lower-level crates (for
  example `rda::redis::broker`, or `rda-nats` and `rda-kafka` used through
  the gateway's log trait) stays unstable, while `rda::broker` and the
  settings of `rda-nats` and `rda-kafka` are covered.
- **`rda-test`**: the testing toolkit (`TestBot`, the fake gateway, mock
  Discord, replay). It follows the workspace version, but its API may
  change in a minor release while it grows; breaking changes are listed in
  the changelog. Pin a minor version (`rda-test = "~1.4"`) if this matters
  to you.
- **Hidden items**: anything marked `#[doc(hidden)]` and the `__private`
  module of `rda`. They exist for the code RDA's macros generate; calling
  them yourself is not supported.
- **Text meant for people**: log and tracing messages, span names and
  fields, `Debug` output, and the wording of error messages. Match on error
  kinds and variants, never on message text.
- **Tuning values**: default timeouts, retry counts, budgets, cache sizes,
  buffer sizes and similar limits may be adjusted in a minor release when
  Discord's behaviour or real-world use calls for it. Set a value
  explicitly if your bot depends on it.
- **Performance characteristics**: memory use, allocation counts and
  timing.
- **The Helm chart** in `deploy/helm` has its own version and changelog.

## Discord-driven changes

Most of RDA's types and endpoints are generated from Discord's OpenAPI
description, which changes every few weeks. RDA is built so that most of
those changes are not breaking:

- Response types are `#[non_exhaustive]`, so a new field is a patch
  release. Build them with their constructors, not struct literals, and
  match them with `..`.
- Enums are `#[non_exhaustive]` and keep values RDA does not know yet in
  an `Unknown` variant, so a new value is a patch release and never fails
  parsing. Always have a wildcard arm.
- New endpoints, events and request fields are patch releases.
- A change that breaks parsing of what Discord sends today (for example a
  field that became optional) is released as a patch at once, even when it
  changes a field's type, because the previous release cannot work.
- Protocol changes Discord enforces by a date (such as a new voice
  encryption scheme) may change behaviour in a patch release.

New Discord fields and endpoints arrive in a batched release at most once
a month; a change that breaks parsing gets an immediate patch.

### Deprecations

When Discord announces that it will remove an endpoint or a request field,
RDA marks it `#[deprecated]` in the next release. The note says when
Discord removes it, what to use instead and where it was announced:

```text
warning: use of deprecated method `...`: Discord: removal 2027-03-01 · use stickers · https://discord.com/developers/docs/change-log#...
```

Code built with `#[allow(deprecated)]`, or a dependency's code, does not
see that warning, so RDA also reports uses at runtime: the first time a
client calls a deprecated endpoint or sends a deprecated field, it logs a
warning with the announcement date, the removal date, the replacement and
the link, and every use is counted in the `rda_deprecated_usage_total`
metric, labelled with the item. An alert on that metric tells you before
the removal date which deprecated items your bot still uses.

The item keeps working until Discord removes it; after that date,
requests that use it fail with Discord's error. RDA removes the item
itself in the next major release. RDA's own deprecations follow the same rule: a deprecated item
stays at least until the next major release, always with a replacement
named in the note.

### API versions

RDA 1.x speaks version 10 of Discord's REST API and gateway. When Discord
publishes a new API version, RDA adds it behind an `unstable-api-v11`
(or similar) feature first; moving the default to it is a major release.

## Minimum Rust version (MSRV)

- RDA 1.0 needs Rust **1.95** (edition 2024).
- The MSRV is raised only in minor releases, never in a patch release, and
  the raise is noted in the changelog.
- It stays at least four stable Rust releases behind the newest one.
- CI builds and tests with the MSRV, the current stable and beta.

## Dependencies in the public API

- Third-party types appear in RDA's public API only from crates that are
  1.0 or later, such as Tokio 1.x and serde 1.x. `futures_core::Stream` is
  the one exception.
- Integrations with crates that are still 0.x sit behind a feature named
  after that crate's version, such as `worker-09` or `tokio-postgres-07`.
  A new major version of such a crate gets a new feature (`worker-10`);
  the old one stays until the next RDA major release.
- Tokio 1.x is the supported async runtime.

## Supported releases

| Release line | Receives |
|---|---|
| Latest 1.x minor | Bug fixes, security fixes, Discord-driven fixes |
| Previous 1.x minor | Security fixes and Discord-driven fixes |
| Older 1.x minors | Nothing: upgrade (no code changes needed within 1.x) |
| Last 1.x minor, once 2.0 is out | Security fixes for 6 months after 2.0.0 |
| 0.x releases | Nothing once 1.0 is out |

Fixes land on `main` first and are backported to the supported release
branches. Routine patch releases come at most once a month; security
fixes and fixes for Discord changes that break parsing are released
immediately. To report a vulnerability, see
[SECURITY.md](../../.github/SECURITY.md).

Before a release, the examples and guide code compile, a canary bot runs
the release candidate against Discord, benchmarks show no regression and
the changelog names every breaking change with its migration.

## Before 1.0

Until 1.0.0, RDA uses 0.x versions. A minor release (0.4 to 0.5) may
contain breaking changes, each listed under "Breaking" in the
[changelog](../../CHANGELOG.md) with what to change; a patch release
(0.4.1 to 0.4.2) does not break. Only the latest release receives fixes.
[Migrating to 1.0](migrating-to-1.0.md) lists the changes from the 0.x
API to 1.0.

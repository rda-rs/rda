# Contributing to RDA

Thanks for your interest in RDA. The project is in early development, so the
fastest way to help right now is to open an issue before starting larger work.

## Setup

- Rust **1.95** or newer (the minimum supported version), edition 2024.
- The default TLS backend needs a C toolchain (on Windows, the MSVC build tools).

```sh
cargo build --workspace
cargo test --workspace
```

## Before opening a pull request

Every change must pass:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

and build with the minimum supported Rust version (`cargo +1.95 build --workspace`).

## Guidelines

- **Keep pull requests small**: about 400 lines of hand-written code at most
  (generated code does not count). Split larger work into steps.
- **Tests come with the code.** Bug fixes include a test that fails without the fix.
- **Document everything public.** RDA is a library: every public module, type,
  trait, function, method and field needs a rustdoc comment that explains what it
  does, when to use it and how it behaves, including edge cases. Write the docs
  with the code, as long as they need to be. Comment internal code where the
  reason for a decision is not obvious.
  - Add an `# Examples` section with a runnable example when usage is not
    obvious; examples are compiled and run as doctests.
  - Functions that return `Result` document their failures in `# Errors`;
    functions that can panic say when in `# Panics`.
  - Missing docs and broken doc links fail the build.
- **Follow the [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/)**
  for naming and API shape. Use full words (`message`, not `msg`) and Discord's
  own terms for Discord concepts.
- **Error messages** say what went wrong and, where possible, what to do about
  it (for example, which Developer Portal setting to enable).
- **Changelog.** User-visible changes get an entry under "Unreleased" in
  [CHANGELOG.md](../CHANGELOG.md).
- **One logical change per commit.** Commit messages follow the conventional
  style, in the imperative: `feat(http): add retry budget`,
  `fix(gateway): resume after close code 4000`. Add a body that explains what
  changed and why.
- **Discord facts** (limits, close codes, payload shapes) come from the official
  Discord documentation or the OpenAPI schema, never from memory. Mark them in
  code with a `// discord: <source>` comment.
- **Library code** does not read the system clock or sleep directly; it uses the
  `Clock` abstraction. It does not use `unsafe`.
- **New dependencies** need a maintainer's approval. Explain why in the pull request.
- **Public API changes** are discussed in an issue first.
  [Stability and support](../docs/guide/stability.md) says what counts as
  a breaking change; a change to a covered item needs a deprecation with a
  replacement first, and anything new that may still change goes behind an
  `unstable-*` feature.

## Scope

- RDA supports bot tokens and OAuth2 bearer tokens only. Contributions that
  automate user accounts (self-bots) are not accepted.
- RDA does not depend on other Discord libraries. You may read them for
  reference, but do not copy their code.

## AI-assisted contributions

AI-assisted contributions are welcome. You are responsible for every line you
submit: you must understand it, be able to explain it in review, and make sure
it passes the checks above. Respect the AI policies of other projects when
contributing to them.

## Contributor License Agreement

All contributions are made under the
[Contributor License Agreement](CLA.md) (CLA). There is nothing to sign:
**by opening a pull request, you accept the CLA** for your contribution, and
you confirm this by ticking the CLA box in the pull request description. A
pull request without that confirmation is not merged. If you contribute as
part of your job, make sure your employer allows it; organizations can also
sign the [Entity CLA](CLA-ENTITY.md).

**What it means for you**

- You keep the copyright in your contribution and may use it anywhere else.
- You give the project a broad license to it, including the right to offer
  RDA under other or additional licenses in the future, and a patent license.
- You confirm that the work is yours to give, that it does not copy other
  Discord libraries, and that you stand behind any AI-assisted parts.

**Why RDA uses a CLA**

A CLA lets the project change its license when needed, offer additional
licenses, or move to a foundation, without having to reach every past
contributor. Without one, a single contributor who cannot be reached can
block such a change.

**What it does not allow**

The CLA contains a binding commitment: every contribution stays available
under an [OSI-approved](https://opensource.org/licenses) open source license,
and always under the license RDA used when it was contributed. RDA cannot be
turned into closed-source software.

## Code of conduct and governance

Everyone taking part follows the [Code of Conduct](CODE_OF_CONDUCT.md). How
decisions are made, and how to become a maintainer, is described in
[GOVERNANCE.md](GOVERNANCE.md). For use of the RDA name, see
[TRADEMARKS.md](TRADEMARKS.md).

## License

RDA is licensed under either of the MIT and Apache-2.0 licenses, at your
option, as described in the [README](../README.md#license). Contributions are
accepted under the terms of the [CLA](CLA.md).

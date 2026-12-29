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

### Code shared between threads

Queues and counters that threads share without waiting have tests in modules
named `loom_tests`. [loom](https://docs.rs/loom) runs each of them once for
every order in which the threads can take turns:

```sh
RUSTFLAGS="--cfg rda_loom" LOOM_MAX_PREEMPTIONS=3 \
  cargo test -p rda-http -p rda-gateway -p rda --lib loom_tests
```

### Performance gate

CI counts the instructions of the gateway and cache hot paths (peek,
decompression, event parsing, member updates, permissions and more) under
Valgrind and fails a pull request that makes one of them more than 3% slower
than the committed baseline, `benches/micro/baseline.json`. To run the gate
yourself you need Linux (WSL works) with Valgrind and the gungraun runner:

```sh
sudo apt-get install valgrind
cargo install gungraun-runner --version 0.20.2 --locked
cargo xtask bench-gate
```

If a change makes code faster, or a slowdown is intended, update the baseline
with `cargo xtask bench-gate --update` and commit it with the change, saying
why in the pull request. Counts depend on the compiler and the C library, so
measure on Ubuntu 26.04 with Rust 1.95.0 (what CI uses), or take the counts
from the `bench-gate` artifact of the CI run. See `benches/README.md` for
details.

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
- **Error codes.** Every error kind has a stable code and a page in
  `docs/guide/errors/` (published at
  `rda.rs/v/<major>.<minor>/e/<code>`). A new variant of an error enum gets
  its code in the enum definition (`Variant => "the-code"`), a page made from `docs/guide/errors/_template.md`, and an entry in the
  released list of `tools/guide-check/tests/error_pages.rs`; CI fails if one
  is missing. Released codes never change: a code that is no longer
  emitted is moved to the retired list and keeps its page.
- **Guide examples are compiled.** Every ```` ```rust ```` block in
  `docs/guide` builds in CI (`cargo test -p rda-guide-check`). Put setup a
  reader does not need on lines starting with `# `: they are compiled but
  hidden on the site.
- **Guide pages answer one question.** Start with working code, then say
  what it does; edge cases belong into the API documentation. A new page is
  listed in `docs/guide/guide.toml`, which also sets how many words a page
  may have. When a page or a heading goes away, add its address to the
  `moved` table there so old links keep working.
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
  [Stability and support](https://rda.rs/guide/stability.html) says what counts as
  a breaking change. Before 1.0 only a new minor version (0.x) may have one;
  where it is possible, the old item is deprecated with a replacement first.
  Anything new that may still change goes behind an
  `unstable-*` feature. CI compares every published crate with its latest
  release (`cargo semver-checks`); a breaking change only passes together
  with the version bump that allows it (`0.1.x` to `0.2.0` in the workspace
  `Cargo.toml`), and gets a migration note in the changelog.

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

## Code of conduct and governance

Everyone taking part follows the [Code of Conduct](CODE_OF_CONDUCT.md). How
decisions are made, and how to become a maintainer, is described in
[GOVERNANCE.md](GOVERNANCE.md). For use of the RDA name, see
[TRADEMARKS.md](TRADEMARKS.md).

## License

RDA is licensed under either of the MIT and Apache-2.0 licenses, at your
option, as described in the [README](../README.md#license).

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in RDA by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.

When you open a pull request, you also confirm that the work is yours to
give, that it does not copy code from other Discord libraries, and that any
third-party material is identified with its source and license. If you
contribute as part of your job, make sure your employer allows it.

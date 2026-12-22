# Fuzz targets

Everything RDA reads from the network, from users or from files, fed with
made-up input. The same checks run with damaged samples in every `cargo test`
(`hostile_input`, `hostile_text` and `rda_voice::fuzzing`); set
`RDA_HOSTILE_ROUNDS` to run them longer.

| Target | Reads |
| --- | --- |
| `gateway` | gateway messages and what a broker delivers |
| `compressed` | zlib and zstd connections, cut anywhere |
| `text` | command arguments, mentions, links, times, Markdown |
| `voice` | messages of the voice server and packets of other members |
| `audio` | audio files; needs `--release` |

They need a nightly toolchain and
[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz):

```text
cargo install --locked cargo-fuzz
cargo +nightly fuzz run gateway -- -max_total_time=60
```

CI runs each target every night. A finding is stored in `fuzz/artifacts`;
turn it into a test next to the code that is fixed.

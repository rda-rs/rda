# rda-cli

The command-line tool for bots built with
[RDA](https://github.com/rda-rs/rda), the Rust Discord API library.

```sh
cargo install rda-cli
```

The command it installs is `rda`:

```sh
rda new my-bot
cd my-bot
cp .env.example .env   # then fill in the bot token and your test server
rda dev
```

- `rda new` creates a project from a template: a small bot, moderation,
  community features, music, a bot that runs on HTTP interactions
  (Cloudflare Workers), one for production with several processes, or a
  plugin to share.
- `rda dev` runs the bot and restarts it when a file changes.
- `rda commands` compares the bot's commands with Discord's and syncs them.
- More commands handle permissions and invite links, translations, test
  entitlements, webhook events, background jobs and traffic recordings.

Every command prints its options with `--help`. The
[guide](https://rda.rs/guide/cli.html) describes them all.

## License

Licensed under either of the
[Apache License, Version 2.0](https://github.com/rda-rs/rda/blob/main/LICENSE-APACHE)
or the [MIT license](https://github.com/rda-rs/rda/blob/main/LICENSE-MIT) at
your option.

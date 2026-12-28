# Translate your bot

With the `i18n` feature, commands and replies can be translated from
[Fluent](https://projectfluent.org) files. Make one folder per Discord
locale, named exactly like Discord's locale tags:

```text
locales/
  en-US/main.ftl
  de/main.ftl
```

```ftl
# locales/en-US/main.ftl
rolled = { $user } rolled a { $number }.
```

```ftl
# locales/de/main.ftl
cmd-roll-name = wuerfeln
cmd-roll-desc = Wirf einen Wuerfel
cmd-roll-opt-sides-desc = Anzahl der Seiten
rolled = { $user } hat eine { $number } geworfen.
```

The English name and description of a command are in its code, so only the
other languages have `cmd-` keys. A complete bot is in the cookbook:
[A bot in two languages](recipe-translations.md).

`rda::i18n!` reads the folder at compile time and generates a `msg`
module: one struct per message, with one field per `$variable`, and
`msg::locales()`, which builds every file into the binary.

```rust,ignore
rda::i18n!("locales");

let client = Client::from_env()?
    .commands(roll)
    .locales(msg::locales()?)
    .build()?;
```

- **Commands** get their translations from keys that follow their shape:
  `cmd-<command>-name` and `-desc`, `cmd-<command>-opt-<option>-name` and
  `-desc`, `cmd-<command>-opt-<option>-choice-<value>` for a choice, and
  `cmd-<command>-<subcommand>-...` inside groups. Context menus and entry
  points have keys of their own, so they never share one with a slash
  command of the same name: `user-cmd-<menu>-name` for a user menu,
  `msg-cmd-<menu>-name` for a message menu and `entry-cmd-<command>-name`
  and `-desc` for an entry point. Names with spaces use `-`
  (`user-cmd-report-user-name` for the `Report user` menu). Missing keys are
  fine; translations set in code win. `build()` checks translated names
  against Discord's rules, so a capital letter in a translated name is
  caught before the bot starts.
- **Replies** use `ctx.t(msg::Key { .. })`. A misspelled key or a missing
  argument does not compile:

  ```rust,ignore
  ctx.reply(ctx.t(msg::Rolled { user: &name, number: 4 })).await?;
  ```

  It picks the user's language, falls back to `es-ES` for `es-419` and
  then to the default locale, and returns the key itself when nothing
  matches, so a gap shows in the reply. `ctx.t_key("rolled", &[..])`
  takes a key known only at run time. `ctx.locale()` is the user's
  language and `ctx.guild_locale()` the server's, for messages everyone in
  a channel reads; both are a `Locale` (`Locale::De`, ...), and
  `Locale::value()` gives the tag (`"de"`).

The key of every reply must exist in the default locale (`en-US`, or
`i18n!("locales", default = "en-GB")`); one that only a translation has is
a compile error. Keys of commands (`cmd-..`) and of
[RDA's own texts](#rdas-own-texts) may be missing there.

Cargo rebuilds when a file changes; after adding a new
file, touch the source file that calls `i18n!`. To read the folder at
start-up instead, use `Locales::from_dir("locales", "en-US")?` with
`ctx.t_key`. A [Worker](workers.md#registering-commands) registers its
translated commands with `export_commands_with`.

## RDA's own texts

RDA answers some interactions itself: a cooldown, a missing permission,
"Something went wrong". Each of these texts has a key starting with
`rda-` (the full list is in the `rda::texts` docs). Put
the key in a locale's `.ftl` file and users with that language see your
text. RDA picks the first text it finds in this order:

1. your text in the user's language (or a related one, `es-ES` for
   `es-419`);
2. your text in your default locale;
3. RDA's built-in translation for the user's language (German);
4. the built-in English.

So a text you override in your default locale replaces RDA's built-in
German too, and the bot keeps one voice. Add a `de` text as well if you
want German users to read German.

```ftl
# locales/de/rda.ftl
rda-missing-bot-permissions = Mir fehlt hier die Berechtigung { $permissions }.
rda-something-went-wrong = Etwas ist schiefgelaufen (Referenz { $reference }).
```

## Checking translations in CI

The compiler only checks the default locale. `rda i18n check` (from the
`rda-cli` crate) checks every language and is made for CI:

```sh
rda i18n check                       # reads ./locales, default locale en-US
rda i18n check bot/locales --default en-GB --strict
rda i18n check --format json         # for CI annotations and dashboards
```

It fails (exit code 1) for files that are not valid Fluent (with file and
line), a folder that cannot be read, folders that are not Discord locales, a missing default locale
folder, keys defined twice, keys the default locale does not have, and
`$variables` a translation uses that the default text does not (callers
never pass them). Two things are warnings: a key missing from a
translation, since the default text is shown instead, and an `.ftl` file
outside a locale folder, such as `locales/de.ftl`, which the bot does not
read. `--strict` makes every warning an error. Command keys
(`cmd-...`) need not be in the default locale, because the default command
texts are in code. Exit code 2 means a wrong command line.

```yaml
# .github/workflows/ci.yml
- run: rda i18n check --strict   # the rda binary of the rda-cli crate
```

`--format json` prints one line: `version` (1), `dir`,
`default_locale`, `strict`, `passed`, a `summary` with `locales`, `files`,
`keys`, `errors` and `warnings`, the same counts per entry of `locales`,
and `findings`, each with `severity` (`error` or `warning`), `code`
(`parse-error`, `unknown-locale`, `missing-default-locale`,
`duplicate-key`, `unknown-key`, `unknown-variable`, `missing-key`,
`stray-file`),
`locale`, `file` (relative to `dir`), `line`, `key`, `variable` and a
`message`. Fields that do not apply are `null`.

# Security policy

## Supported versions

RDA is before 1.0. Only the **latest release** receives security fixes;
fixes are not backported to older 0.x releases. Upgrade to the newest
version to get them.

| Version | Supported |
|---|---|
| Latest 0.x release | Yes |
| Older releases | No |
| Unreleased `main` branch | Best effort |

From 1.0 on, the latest two minor releases receive security fixes, and the
last 1.x minor keeps receiving them for six months after 2.0; see
[Stability and support](https://rda.rs/guide/stability.html#supported-releases).

## Reporting a vulnerability

Please **do not** report security problems in public issues, pull
requests or discussions.

Report them privately through GitHub's private vulnerability reporting:
open the [Security tab of the `rda-rs/rda` repository](https://github.com/rda-rs/rda/security)
and choose **Report a vulnerability**, or go directly to
<https://github.com/rda-rs/rda/security/advisories/new>.

Please include:

- the affected crate(s) and version or commit,
- what an attacker can do, and under which conditions,
- steps or a small program to reproduce it, if you have one.

Never include a real bot token in a report. If a token was exposed while
you investigated, reset it in the Discord Developer Portal.

What to expect:

- We acknowledge the report as soon as we can.
- We keep you informed while we work on a fix, and agree on a disclosure
  date with you.
- Once a fix is released, we publish a GitHub security advisory and, with
  your agreement, credit you for the report.

The project is maintained by volunteers, so response times are best
effort.

## Scope

In scope: the crates in this repository, including how they handle tokens
and other secrets, parse data from Discord, and validate what they send.

Out of scope: vulnerabilities in Discord itself (report those to Discord),
in bots built with RDA (unless the cause is in RDA), and in third-party
dependencies (report those upstream; tell us if RDA needs to react).

## Keeping your bot token safe

A bot token gives full control over the bot account. RDA helps you keep it
secret:

- `Token`'s `Debug` output is redacted, and errors about a missing or
  malformed token name the variable that was read, never the value.
- `Token::from_env` reads the token from `RDA_TOKEN`, from a file named by
  `RDA_TOKEN_FILE` (for container secrets), or from `DISCORD_TOKEN`, so it
  never needs to be in your source code.

What you should do:

- Never commit a token. Keep local secret files such as `.env` in
  `.gitignore`, and use your platform's secret store in production.
- Do not paste tokens into issues, chats, logs or screenshots.
- Give the bot only the permissions it needs in its invite link.
- If a token leaks, reset it at once on the **Bot** page of the Discord
  Developer Portal.

RDA supports bot accounts only. Automating a user account with its token
("self-bot") is against Discord's terms and not supported.

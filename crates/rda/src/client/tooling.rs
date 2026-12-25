//! Hooks for the `rda` command-line tool, which runs a bot's own binary:
//!
//! - [`EXPORT_COMMANDS_ENV`]: `rda commands` and `rda invite` read the
//!   bot's commands from the binary instead of guessing them from the
//!   source. With the variable set to a file path, [`Client::run`] and its
//!   variants write the [command manifest](Client::command_manifest) there
//!   and return at once, without connecting to Discord.
//! - [`STOP_ON_STDIN_EOF_ENV`](crate::signals::STOP_ON_STDIN_EOF_ENV):
//!   `rda dev` restarts the bot after each build. A portable graceful stop (Windows has no `SIGTERM` to send to
//!   another process) is to close the bot's standard input: with the
//!   variable set, [`Client::run`] shuts down gracefully, as on Ctrl-C,
//!   when its standard input ends, so the next start can resume the
//!   saved sessions.
//!
//! - `RDA_JOBS_REQUEST` and `RDA_JOBS_RESPONSE`: `rda jobs` manages the
//!   bot's jobs through the bot's own store; see `jobs_tool`.
//! - `RDA_RESHARD_REQUEST` and `RDA_RESHARD_RESPONSE`: `rda reshard` shows
//!   or requests a shard generation in the bot's store; see
//!   `reshard_tool`.
//! - `RDA_FATAL_REQUEST` and `RDA_FATAL_RESPONSE`: `rda fatal` shows or
//!   deletes the crash-loop marker in the bot's store; see `fatal_tool`.
//!
//! They are read only when set; a bot run normally never sees them.

#[cfg(doc)]
use super::Client;
#[cfg(doc)]
use crate::manifest::EXPORT_COMMANDS_ENV;

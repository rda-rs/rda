//! Requests a guild's shard answers with an event:
//! [`Client::request_channel_info`] and
//! [`Client::request_soundboard_sounds`].

use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use rda_gateway::shard::command::{ChannelInfoRequest, SoundboardSoundsRequest};
use rda_gateway::shard::control::ShardHandle;
use rda_model::id::GuildId;

use super::Client;
use crate::error::Result;

/// How long the answer may take.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// How many guilds one soundboard request names, so that it stays below
/// the size limit of a gateway command (4096 bytes) with the longest IDs.
const GUILDS_PER_REQUEST: usize = 150;

/// The opcode of Request Channel Info in a `RATE_LIMITED` event.
// discord: discord-api-docs developers/topics/opcodes-and-status-codes.mdx,
// "Gateway Opcodes".
const REQUEST_CHANNEL_INFO: u32 = 43;

/// A request sent over the gateway was not answered.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GatewayRequestError {
    /// The client is not running, so there is no shard to ask.
    NotRunning,
    /// Discord refused the request because too many were sent.
    #[non_exhaustive]
    RateLimited {
        /// How long to wait before the next one.
        retry_after: Duration,
    },
    /// No answer came within 10 seconds. Discord does not answer for a
    /// guild the bot is not in.
    TimedOut,
}

impl fmt::Display for GatewayRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => f.write_str(
                "the client has no running shard for this guild; send the request while it runs",
            ),
            Self::RateLimited { retry_after } => write!(
                f,
                "Discord rate limited the gateway request; try again in {retry_after:?}"
            ),
            Self::TimedOut => f.write_str(
                "Discord did not answer the gateway request; check that the bot is in the guild and try again",
            ),
        }
    }
}

impl std::error::Error for GatewayRequestError {}

/// The number of the shard among `shards` that `guild` belongs to.
fn shard_of(guild: GuildId, shards: &[ShardHandle]) -> Result<usize> {
    let total = u32::try_from(shards.len())
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or(GatewayRequestError::NotRunning)?;
    Ok(usize::try_from(guild.shard_id(total)).map_err(|_| GatewayRequestError::NotRunning)?)
}

impl Client {
    /// The voice status and the start of the current call of the channels
    /// of `guild`, asked over the gateway.
    ///
    /// Discord sends both only on request: a guild's channels carry neither
    /// when they arrive or are fetched over REST. Afterwards the events
    /// [`VoiceChannelStatusUpdate`](crate::event::VoiceChannelStatusUpdate)
    /// and
    /// [`VoiceChannelStartTimeUpdate`](crate::event::VoiceChannelStartTimeUpdate)
    /// report changes. The answer also reaches handlers of
    /// [`ChannelInfo`](crate::event::ChannelInfo).
    ///
    /// In a split deployment the answer goes to the worker that handles the
    /// guild's events, so ask from there; elsewhere this times out.
    ///
    /// # Errors
    ///
    /// A [`GatewayRequestError`] when the client does not run, Discord
    /// refuses the request for its rate, or no answer comes within 10
    /// seconds; a [`GatewayCommandError`](super::GatewayCommandError) when
    /// the shard is not connected or too many commands wait.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda::client::Client;
    /// # use rda_model::id::GuildId;
    /// # async fn run(client: Client, guild: GuildId) -> rda::Result {
    /// let info = client.request_channel_info(guild).await?;
    /// for channel in &info.channels {
    ///     if let Some(start) = channel.voice_start_time {
    ///         println!("the call in {} started at {start}", channel.id);
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn request_channel_info(
        &self,
        guild: GuildId,
    ) -> Result<Arc<rda_model::gateway::ChannelInfo>> {
        let shards = self.shard_handles();
        let shard = &shards[shard_of(guild, &shards)?];
        let states = self.inner.router.states();
        let waiters = states.get::<crate::event::EventWaiters>()?;
        // Registered before sending, so the answer cannot be missed.
        let mut answers = waiters
            .register_many(move |info: &crate::event::ChannelInfo| info.guild_id == guild)?;
        let mut limited = waiters.register_many(move |limited: &crate::event::RateLimited| {
            limited.opcode == REQUEST_CHANNEL_INFO
                && match &limited.meta {
                    rda_model::gateway::RateLimitMetadata::RequestGuildMembers(meta) => {
                        meta.guild_id == guild
                    }
                    // Metadata without a guild: it can only be about a
                    // request like this one.
                    _ => true,
                }
        })?;
        shard
            .request_channel_info(&ChannelInfoRequest::new(guild))
            .await?;
        tokio::select! {
            answer = answers.recv() => match answer {
                Some(answer) => Ok(answer.into_payload()),
                None => Err(GatewayRequestError::NotRunning.into()),
            },
            limited = limited.recv() => match limited {
                Some(limited) => Err(GatewayRequestError::RateLimited {
                    retry_after: Duration::try_from_secs_f64(limited.retry_after.max(0.0))
                        .unwrap_or(ANSWER_TIMEOUT),
                }
                .into()),
                None => Err(GatewayRequestError::NotRunning.into()),
            },
            () = self.inner.clock.sleep(ANSWER_TIMEOUT) => {
                Err(GatewayRequestError::TimedOut.into())
            }
        }
    }

    /// Asks for the soundboard sounds of `guilds` over the gateway, for
    /// example to fill a cache at the start. The answers arrive as one
    /// [`SoundboardSounds`](crate::event::SoundboardSounds) event per
    /// guild; this completes once the requests are sent.
    ///
    /// Each shard asks for its own guilds, up to 150 with one request, so
    /// this is much cheaper than REST for many guilds. For one guild,
    /// listing the sounds over REST gives the answer directly.
    ///
    /// # Errors
    ///
    /// [`GatewayRequestError::NotRunning`] when the client does not run; a
    /// [`GatewayCommandError`](super::GatewayCommandError) when a shard is
    /// not connected or too many commands wait. Requests of other shards
    /// may have been sent by then.
    pub async fn request_soundboard_sounds(
        &self,
        guilds: impl IntoIterator<Item = GuildId>,
    ) -> Result {
        let shards = self.shard_handles();
        let mut by_shard: BTreeMap<usize, Vec<GuildId>> = BTreeMap::new();
        for guild in guilds {
            by_shard
                .entry(shard_of(guild, &shards)?)
                .or_default()
                .push(guild);
        }
        for (shard, guilds) in by_shard {
            for part in guilds.chunks(GUILDS_PER_REQUEST) {
                let request = SoundboardSoundsRequest::new(part.iter().copied());
                shards[shard].request_soundboard_sounds(&request).await?;
            }
        }
        Ok(())
    }
}

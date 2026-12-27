//! Tells a guild the bot was just added to from one that was only loaded.
//!
//! Discord sends the same `GUILD_CREATE` in both cases (and for a guild
//! that comes back after an outage). The difference is in what came before:
//! `READY` lists every guild the shard's bot user is in, so a guild that is
//! neither in that list nor known from an earlier event was joined since.
//!
//! A wrong "joined" is worse than a missed one (a bot would greet a server
//! again), so a guild is only reported when that is certain. Nothing is
//! reported on a shard whose guild list is not known, nor for an event that
//! a restart repeats.
// discord: developers/events/gateway-events.mdx, "Guild Create" (its three
// scenarios) and "Ready" (`guilds`: the guilds the user is in).

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rda_gateway::dispatch::{Dispatch, Envelope, Overflow, Payload};
use rda_model::gateway::{DispatchEvent, EventKind, GuildCreate, Ready, UnavailableGuild};
use rda_model::id::GuildId;
use tokio::sync::mpsc;

use crate::departures::Note;

/// The guilds the bot is in, as far as this run of the client was told.
#[derive(Debug, Default)]
pub(crate) struct KnownGuilds {
    state: Mutex<State>,
    /// Who keeps the guilds in the store, if anybody does.
    stored: Option<mpsc::UnboundedSender<Note>>,
}

#[derive(Debug, Default)]
struct State {
    /// Every guild a session listed or sent and the bot has not left. One
    /// set for all shards: while the bot reshards, two shards hold a guild,
    /// and only one of them passes its join on.
    known: HashSet<GuildId>,
    /// The shards whose guild list is known, by generation and number.
    shards: HashMap<(u64, u32), Listed>,
}

/// What a shard whose guild list is known still expects.
#[derive(Debug, Default)]
struct Listed {
    /// The listed guilds that have not arrived yet.
    awaited: HashSet<GuildId>,
    /// Guilds that arrived while the shard's generation was held back:
    /// whether one was a join is for the serving generation to say.
    withheld: HashSet<GuildId>,
}

impl State {
    /// `READY` arrived on `shard` of `generation`.
    fn ready(&mut self, generation: u64, shard: u32, ready: &Ready) {
        let listed: HashSet<_> = ready.guilds.iter().map(|guild| guild.id).collect();
        // A guild of this shard that is not listed was left while the shard
        // was away. Without the shard count nothing is certain; keeping a
        // guild only means that joining it again is not noticed.
        if let Some([number, total]) = ready.shard
            && let Some(total) = NonZeroU32::new(total)
        {
            self.known
                .retain(|guild| guild.shard_id(total) != number || listed.contains(guild));
        }
        self.known.extend(&listed);
        // An older generation is still needed while a new one takes over.
        self.shards
            .retain(|(of, _), _| of.saturating_add(1) >= generation);
        let listed = Listed {
            awaited: listed,
            withheld: HashSet::new(),
        };
        self.shards.insert((generation, shard), listed);
    }

    /// `payload` arrived on a shard whose events are held back.
    fn withheld(&mut self, generation: u64, shard: u32, payload: &Payload) {
        let Some(listed) = self.shards.get_mut(&(generation, shard)) else {
            return;
        };
        match payload {
            Payload::Event(DispatchEvent::GuildCreate(guild)) => {
                let id = guild.id();
                if !listed.awaited.remove(&id) {
                    listed.withheld.insert(id);
                }
            }
            Payload::Event(DispatchEvent::GuildDelete(guild)) if has_left(guild) => {
                listed.awaited.remove(&guild.id);
                listed.withheld.remove(&guild.id);
            }
            _ => {}
        }
    }

    /// Whether `payload` is the arrival of a guild the bot just joined.
    /// `repeated` is whether the event may have been handled before.
    fn joined(&mut self, generation: u64, shard: u32, payload: &Payload, repeated: bool) -> bool {
        let listed = self.shards.get_mut(&(generation, shard));
        match payload {
            Payload::Event(DispatchEvent::GuildCreate(guild)) => {
                let id = guild.id();
                let certain = !repeated
                    && match listed {
                        // Waited for: a guild that is only loaded, even if
                        // another shard saw the bot leave it meanwhile.
                        Some(listed) => {
                            !listed.awaited.remove(&id) && !listed.withheld.contains(&id)
                        }
                        None => false,
                    };
                match &**guild {
                    GuildCreate::Available(_) => self.known.insert(id) && certain,
                    // Joined during an outage: reported when it arrives.
                    _ => {
                        if !certain {
                            self.known.insert(id);
                        }
                        false
                    }
                }
            }
            Payload::Event(DispatchEvent::GuildDelete(guild)) if has_left(guild) => {
                if let Some(listed) = listed {
                    listed.awaited.remove(&guild.id);
                    listed.withheld.remove(&guild.id);
                }
                self.known.remove(&guild.id);
                false
            }
            _ => false,
        }
    }
}

/// Whether a `GUILD_DELETE` means that the bot left or was removed, rather
/// than an outage of the guild.
// discord: developers/events/gateway-events.mdx, "Guild Delete":
// `unavailable` is set for an outage and missing otherwise.
fn has_left(guild: &UnavailableGuild) -> bool {
    guild.unavailable != Some(true)
}

impl KnownGuilds {
    /// Also tells `notes` which guilds the bot is in.
    pub(crate) fn stored(notes: mpsc::UnboundedSender<Note>) -> Self {
        Self {
            state: Mutex::default(),
            stored: Some(notes),
        }
    }

    /// Passes on what `payload` says about the bot's guilds.
    fn note(&self, payload: &Payload) {
        let Some(stored) = &self.stored else {
            return;
        };
        let note = match payload {
            Payload::Event(DispatchEvent::Ready(ready)) => {
                let Some([shard, total]) = ready.shard else {
                    return;
                };
                let Some(total) = NonZeroU32::new(total) else {
                    return;
                };
                Note::Listed {
                    shard,
                    total,
                    guilds: ready.guilds.iter().map(|guild| guild.id).collect(),
                }
            }
            Payload::Event(DispatchEvent::GuildCreate(guild)) => Note::Present(guild.id()),
            Payload::Event(DispatchEvent::GuildDelete(guild)) if has_left(guild) => {
                Note::Left(guild.id)
            }
            _ => return,
        };
        // It is gone when the client shuts down.
        let _ = stored.send(note);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // The lock guards plain data and runs no user code.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `shard` of `generation` continues the session of an earlier process,
    /// so it gets no `READY`; `guilds` are the guilds that process knew.
    #[cfg(all(feature = "persist", feature = "cache"))]
    pub(crate) fn restore(
        &self,
        generation: u64,
        shard: u32,
        guilds: impl IntoIterator<Item = GuildId>,
    ) {
        let mut state = self.lock();
        state.known.extend(guilds);
        state.shards.insert((generation, shard), Listed::default());
    }

    /// Notes what `envelope`, from a shard of `generation`, says about the
    /// bot's guilds, and marks it when the bot was just added to one.
    /// `held` is whether the generation's events are held back from the
    /// handlers, because another one still serves.
    fn observe(&self, generation: u64, held: bool, envelope: &mut Envelope) {
        let shard = envelope.shard;
        // What a held generation sees does not reach the handlers, so a
        // guild that is left then stays stored until the serving one, or the
        // next start, tells them.
        let left = matches!(
            envelope.payload,
            Payload::Event(DispatchEvent::GuildDelete(_))
        );
        if !(held && left) {
            self.note(&envelope.payload);
        }
        match &envelope.payload {
            Payload::Event(DispatchEvent::Ready(ready)) => {
                self.lock().ready(generation, shard, ready);
            }
            // A new session whose list could not be read.
            Payload::ParseError(failed) if failed.kind == EventKind::Ready => {
                self.lock().shards.remove(&(generation, shard));
            }
            _ if held => self.lock().withheld(generation, shard, &envelope.payload),
            // An event offered again is marked already, and its guild known.
            Payload::Event(DispatchEvent::GuildCreate(_) | DispatchEvent::GuildDelete(_))
                if !envelope.joined =>
            {
                let repeated = envelope
                    .seq_token
                    .as_ref()
                    .is_some_and(|token| token.is_replay());
                envelope.joined =
                    self.lock()
                        .joined(generation, shard, &envelope.payload, repeated);
            }
            _ => {}
        }
    }
}

/// A [`Dispatch`] that shows a generation's events to [`KnownGuilds`]
/// before handing them on.
pub(crate) struct Observed {
    pub(crate) guilds: Arc<KnownGuilds>,
    pub(crate) generation: u64,
    /// Whether the generation's events are held back now.
    pub(crate) held: Box<dyn Fn() -> bool + Send + Sync>,
    pub(crate) inner: Arc<dyn Dispatch>,
}

impl Dispatch for Observed {
    fn try_dispatch(&self, mut envelope: Envelope) -> Result<(), Overflow> {
        let joins = matches!(
            &envelope.payload,
            Payload::Event(
                DispatchEvent::Ready(_)
                    | DispatchEvent::GuildCreate(_)
                    | DispatchEvent::GuildDelete(_)
            ) | Payload::ParseError(_)
        );
        if joins {
            self.guilds
                .observe(self.generation, (self.held)(), &mut envelope);
        }
        self.inner.try_dispatch(envelope)
    }

    fn abandon_heaviest_key(&self) -> usize {
        self.inner.abandon_heaviest_key()
    }
}

#[cfg(test)]
mod tests;

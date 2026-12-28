//! Cooldowns and limits of a command.

use std::sync::Arc;
use std::time::Duration;

use super::{Ctx, State};
use crate::error::{Error, Result};

impl Ctx {
    /// Records a use against `cooldown`, keyed by this interaction's user,
    /// server and channel as the cooldown's scope says.
    ///
    /// A [shared](crate::interaction::cooldown::Cooldown::shared) cooldown is counted
    /// in the client's [`Store`](crate::store::Store) under its
    /// [name](crate::interaction::cooldown::Cooldown::named), or the command's name
    /// when it has none (`user/` or `message/` before the name of a
    /// context menu command, so it does not share the count of a slash
    /// command with the same name). In a click or a submitted form it is
    /// named after what was used instead: `component/` or `modal/` and the
    /// handler's custom ID prefix, `flow/` and the flow's name, or `view/`
    /// and the View's type. In a click a handler waited for there is
    /// nothing to name it after (`unnamed`), so give such a cooldown a
    /// name. A cooldown declared on a command
    /// (`#[command(cooldown = ..)]`) is also named after the command's
    /// Rust type, so a group and its subcommands are counted apart; that
    /// name changes when the command's function is renamed or moved to
    /// another module, which starts its counts afresh. Without a store, or when the store
    /// fails, the use is counted in this process and a warning is logged.
    ///
    /// # Errors
    ///
    /// A user error of kind
    /// [`ErrorKind::Cooldown`](crate::error::ErrorKind::Cooldown) when the
    /// allowance is used up; the error of the function given to
    /// [`Cooldown::limit_by`](crate::interaction::cooldown::Cooldown::limit_by) when it
    /// fails.
    pub async fn check_cooldown(
        &self,
        cooldown: &crate::interaction::cooldown::Cooldown,
    ) -> Result {
        self.check_cooldown_for(cooldown, self.cooldown_key(cooldown))
            .await
    }

    /// [`check_cooldown`](Self::check_cooldown) against a key of your
    /// choice instead of the one the cooldown's scope makes: another
    /// user's, or [`CooldownKey::Custom`](crate::interaction::cooldown::CooldownKey)
    /// for a role, a category or anything else with a number.
    ///
    /// # Errors
    ///
    /// As for [`check_cooldown`](Self::check_cooldown).
    // The limit is chosen for this interaction's user, whatever the key.
    pub async fn check_cooldown_for(
        &self,
        cooldown: &crate::interaction::cooldown::Cooldown,
        key: crate::interaction::cooldown::CooldownKey,
    ) -> Result {
        match cooldown.held(self).await? {
            Some(held) => self.check_cooldown_held(cooldown, held, key).await,
            None => Ok(()),
        }
    }

    /// Records a use of `key` against `cooldown` with the limit `held`.
    async fn check_cooldown_held(
        &self,
        cooldown: &crate::interaction::cooldown::Cooldown,
        held: crate::interaction::cooldown::Held,
        key: crate::interaction::cooldown::CooldownKey,
    ) -> Result {
        if let Some((store, name)) = self.shared_cooldown(cooldown) {
            let checked = cooldown.check_shared_held(held, &**store.kv(), &name, key);
            match checked.await {
                Ok(checked) => return checked.map_err(Error::cooldown),
                Err(error) => cooldown.fell_back(&error),
            }
        }
        cooldown
            .check_held(held, key, self.http().clock().mono())
            .map_err(Error::cooldown)
    }

    /// How long this interaction's user has to wait before `cooldown`
    /// allows another use; [`Duration::ZERO`] when it does now. Counts
    /// nothing, so it can tell before anything is done.
    ///
    /// # Errors
    ///
    /// An error when a [shared](crate::interaction::cooldown::Cooldown::shared)
    /// cooldown cannot be read from the store, or the function given to
    /// [`Cooldown::limit_by`](crate::interaction::cooldown::Cooldown::limit_by) fails.
    pub async fn cooldown_left(
        &self,
        cooldown: &crate::interaction::cooldown::Cooldown,
    ) -> Result<Duration> {
        match cooldown.held(self).await? {
            Some(held) => self.cooldown_left_held(cooldown, held).await,
            None => Ok(Duration::ZERO),
        }
    }

    /// [`cooldown_left`](Self::cooldown_left) with the limit `held`.
    async fn cooldown_left_held(
        &self,
        cooldown: &crate::interaction::cooldown::Cooldown,
        held: crate::interaction::cooldown::Held,
    ) -> Result<Duration> {
        let key = self.cooldown_key(cooldown);
        if let Some((store, name)) = self.shared_cooldown(cooldown) {
            let left = cooldown.time_left_shared_held(held, &**store.kv(), &name, key);
            return left.await.map_err(Error::from);
        }
        Ok(cooldown.time_left_held(held, key, self.http().clock().mono()))
    }

    /// Gives this interaction's user their whole allowance of `cooldown`
    /// back, one checked with [`check_cooldown`](Self::check_cooldown).
    /// For the cooldown a command declares, use
    /// [`reset_cooldowns`](Self::reset_cooldowns).
    ///
    /// # Errors
    ///
    /// An error when a [shared](crate::interaction::cooldown::Cooldown::shared)
    /// cooldown cannot be reset in the store.
    pub async fn reset_cooldown(
        &self,
        cooldown: &crate::interaction::cooldown::Cooldown,
    ) -> Result {
        let key = self.cooldown_key(cooldown);
        cooldown.reset_key(key);
        if let Some((store, name)) = self.shared_cooldown(cooldown) {
            let reset = cooldown.reset_shared(&**store.kv(), &name, key).await;
            reset.map_err(Error::from)?;
        }
        Ok(())
    }

    /// Resets all cooldowns this command declares (`cooldown = ..` on it
    /// and on the group above it), so that the user may try again at once:
    /// for a use that led to nothing, such as one with nothing to claim.
    ///
    /// The whole allowance comes back, also the uses before this one. The
    /// key is that of the cooldown's scope: with `per_guild`, the whole
    /// server may use the command again.
    ///
    /// # Errors
    ///
    /// As for [`reset_cooldown`](Self::reset_cooldown).
    ///
    /// # Examples
    ///
    /// ```
    /// # async fn restock() -> Option<u32> { None }
    /// use rda::prelude::*;
    ///
    /// /// Claims today's gift
    /// #[command(cooldown = per_user(hours(24)))]
    /// async fn gift(ctx: Ctx) -> Result {
    ///     let Some(number) = restock().await else {
    ///         ctx.reset_cooldowns().await?;
    ///         ctx.reply("No gifts left, try again later.").ephemeral().await?;
    ///         return Ok(());
    ///     };
    ///     ctx.reply(format!("You got gift {number}!")).await?;
    ///     Ok(())
    /// }
    /// ```
    pub async fn reset_cooldowns(&self) -> Result {
        let counted = self
            .invoker
            .cooldowns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cooldown in counted {
            self.reset_cooldown(&cooldown).await?;
        }
        Ok(())
    }

    /// Counts a use against the cooldowns the command declares and remembers
    /// them for [`reset_cooldowns`](Self::reset_cooldowns). With several, all
    /// are looked at first: a use that one of them refuses costs nothing in
    /// the others.
    pub(crate) async fn count_uses(
        &self,
        declared: &[Arc<crate::interaction::cooldown::Cooldown>],
    ) -> Result {
        let mut held = Vec::with_capacity(declared.len());
        for cooldown in declared {
            if let Some(limit) = cooldown.held(self).await? {
                held.push((cooldown, limit));
            }
        }
        if held.len() > 1 {
            let mut longest = Duration::ZERO;
            for (cooldown, limit) in &held {
                match self.cooldown_left_held(cooldown, *limit).await {
                    Ok(left) => longest = longest.max(left),
                    // The store fails: the use is counted in the process.
                    Err(error) => cooldown.fell_back(&error),
                }
            }
            if !longest.is_zero() {
                return Err(Error::cooldown(longest));
            }
        }
        for (cooldown, limit) in held {
            let key = self.cooldown_key(cooldown);
            self.check_cooldown_held(cooldown, limit, key).await?;
            self.invoker
                .cooldowns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(Arc::clone(cooldown));
        }
        Ok(())
    }

    /// What a use by this interaction counts against in `cooldown`.
    fn cooldown_key(
        &self,
        cooldown: &crate::interaction::cooldown::Cooldown,
    ) -> crate::interaction::cooldown::CooldownKey {
        cooldown.key(
            self.user_id(),
            self.maybe_guild_id(),
            Some(self.channel_id()),
        )
    }

    /// The store a shared cooldown is counted in and its name there;
    /// `None` for one counted in this process, also because the client has
    /// no store.
    fn shared_cooldown(
        &self,
        cooldown: &crate::interaction::cooldown::Cooldown,
    ) -> Option<(State<crate::store::Store>, String)> {
        if cooldown.cooldown_store() != crate::interaction::cooldown::CooldownStore::Shared {
            return None;
        }
        let Ok(store) = self.states().get::<crate::store::Store>() else {
            cooldown.fell_back(&"the client has no store");
            return None;
        };
        let name = match cooldown.name() {
            Some(name) => name.to_owned(),
            None => self.cooldown_name(),
        };
        Some((store, name))
    }

    /// Takes a slot in `limit` for this interaction's user, server and
    /// channel, as the limit's scope says; waits for one if the limit
    /// queues. Keep the permit while the work runs.
    ///
    /// # Errors
    ///
    /// The user error [`ALREADY_RUNNING`](crate::interaction::concurrency::ALREADY_RUNNING)
    /// when the limit is full and does not queue.
    pub async fn acquire(
        &self,
        limit: &crate::interaction::concurrency::Concurrency,
    ) -> Result<crate::interaction::concurrency::ConcurrencyPermit> {
        let permit = limit.acquire(self.concurrency_key(limit)).await;
        permit.ok_or_else(already_running)
    }

    /// What this use counts against in `limit`.
    fn concurrency_key(
        &self,
        limit: &crate::interaction::concurrency::Concurrency,
    ) -> crate::interaction::cooldown::CooldownKey {
        limit.key(
            self.user_id(),
            self.maybe_guild_id(),
            Some(self.channel_id()),
        )
    }

    /// [`acquire`](Self::acquire) for a limit declared on a handler. This
    /// use never waits for itself there (a group and its subcommand may
    /// share the limit), nor for a form its user closed. A handler that
    /// takes slots itself may want several, so it gets one each time.
    pub(crate) async fn acquire_declared(
        &self,
        limit: &crate::interaction::concurrency::Concurrency,
    ) -> Result<crate::interaction::concurrency::ConcurrencyPermit> {
        let clock = self
            .interaction()
            .map(|interaction| interaction.responder.clock());
        let key = self.concurrency_key(limit);
        let permit = limit
            .acquire_for(key, self.this_use(), self.user_id(), clock)
            .await;
        permit.ok_or_else(already_running)
    }

    /// [`acquire`](Self::acquire) for the limit a command declared with
    /// the `concurrency` key; `id` names the command.
    pub(crate) async fn command_concurrency(
        &self,
        id: std::any::TypeId,
        make: impl FnOnce() -> crate::interaction::concurrency::Concurrency,
    ) -> Result<crate::interaction::concurrency::ConcurrencyPermit> {
        let limits = self
            .states()
            .get::<crate::interaction::concurrency::CommandConcurrency>()?;
        let limit = limits.get(id, make);
        self.acquire_declared(&limit).await
    }

    /// [`count_uses`](Self::count_uses) for the cooldowns a command declared
    /// with the `cooldown` key; `id` names the command.
    ///
    /// An unnamed shared cooldown is named after the command and its type
    /// (`type_name`), so a group and each of its subcommands keep counts
    /// of their own even though they share the top-level command's name.
    /// The second one of a command gets a number as well.
    pub(crate) async fn command_cooldowns(
        &self,
        id: std::any::TypeId,
        type_name: &'static str,
        make: impl FnOnce() -> Vec<crate::interaction::cooldown::Cooldown>,
    ) -> Result {
        let cooldowns = self
            .states()
            .get::<crate::interaction::cooldown::CommandCooldowns>()?;
        let declared = cooldowns.get(id, || {
            let mut declared = make();
            for (index, cooldown) in declared.iter_mut().enumerate() {
                if cooldown.name().is_none()
                    && cooldown.cooldown_store()
                        == crate::interaction::cooldown::CooldownStore::Shared
                {
                    let mut name = format!("{}/{type_name}", self.cooldown_name());
                    if index > 0 {
                        name = format!("{name}/{}", index + 1);
                    }
                    cooldown.set_name(name);
                }
            }
            declared
        });
        self.count_uses(&declared).await
    }
}

/// The error of a use over a limit that does not queue.
fn already_running() -> Error {
    Error::user_text(
        crate::texts::ALREADY_RUNNING,
        crate::interaction::concurrency::ALREADY_RUNNING,
    )
}

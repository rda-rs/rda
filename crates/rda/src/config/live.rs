//! Live configuration: the client re-reads its [`Config`] on
//! [`Reload`](crate::event::Reload) and hands it to [`ConfigWatch`]es.

use std::fmt;

use tokio::sync::watch;

use super::load::Config;
#[cfg(feature = "config-file")]
use super::load::ConfigError;
#[cfg(feature = "config-file")]
use rda_model::json::DeserializeOwned;

/// A live view of a running client's [`Config`]: the latest one, and a
/// way to wait for the next. Get one from
/// [`Client::config_watch`](crate::client::Client::config_watch), or as
/// `State<ConfigWatch>` in a handler of a client given a configuration
/// with [`ClientBuilder::config`](crate::client::ClientBuilder::config).
///
/// On every [`Reload`](crate::event::Reload) (`SIGHUP`, or
/// [`Client::reload`](crate::client::Client::reload)) the client reads the
/// file and the environment again, before the `Reload` handlers run, so
/// they already see the new configuration. A configuration that no longer
/// loads (a syntax error, an unknown key) is logged and the previous one
/// stays. RDA's own settings (the token, the shards, the dev guild, the
/// log settings) keep the values the client started with; a change to
/// them is logged as a warning and takes effect at the next start. Only
/// the bot's sections change live.
///
/// # Examples
///
/// ```ignore
/// .on(async |_: Reload, State(config): State<ConfigWatch>| {
///     let music: Music = config.section("music")?;
///     tracing::info!(volume = music.volume, "music settings reloaded");
///     Ok(())
/// })
/// ```
#[derive(Clone)]
pub struct ConfigWatch {
    receiver: watch::Receiver<Config>,
}

impl fmt::Debug for ConfigWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ConfigWatch")
            .field(&*self.receiver.borrow())
            .finish()
    }
}

impl ConfigWatch {
    /// The latest configuration.
    pub fn current(&self) -> Config {
        self.receiver.borrow().clone()
    }

    /// Waits for the next reload and returns its configuration, or `None`
    /// once the client is gone. A reload that failed to load is not
    /// delivered.
    pub async fn changed(&mut self) -> Option<Config> {
        self.receiver.changed().await.ok()?;
        Some(self.receiver.borrow_and_update().clone())
    }

    /// Reads the section `name` of the latest configuration; see
    /// [`Config::section`].
    ///
    /// # Errors
    ///
    /// As for [`Config::section`].
    #[cfg(feature = "config-file")]
    pub fn section<T: DeserializeOwned>(&self, name: &str) -> Result<T, ConfigError> {
        self.current().section(name)
    }

    /// Watches the section `name`: its current value, and each new value
    /// after a reload that changed it.
    ///
    /// # Errors
    ///
    /// As for [`Config::section`], for the current value.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let mut music = client.config_watch().unwrap().watch_section::<Music>("music")?;
    /// tokio::spawn(async move {
    ///     while let Some(changed) = music.changed().await {
    ///         match changed {
    ///             Ok(music) => player.set_volume(music.volume),
    ///             Err(error) => tracing::warn!(%error, "keeping the old music settings"),
    ///         }
    ///     }
    /// });
    /// ```
    #[cfg(feature = "config-file")]
    pub fn watch_section<T: DeserializeOwned + PartialEq>(
        &self,
        name: &str,
    ) -> Result<SectionWatch<T>, ConfigError> {
        let mut watch = self.clone();
        let value = watch.receiver.borrow_and_update().section(name)?;
        Ok(SectionWatch {
            watch,
            name: name.to_owned(),
            value,
        })
    }
}

/// One section of a running client's configuration, followed across
/// reloads; from [`ConfigWatch::watch_section`].
#[cfg(feature = "config-file")]
pub struct SectionWatch<T> {
    watch: ConfigWatch,
    name: String,
    value: T,
}

#[cfg(feature = "config-file")]
impl<T: fmt::Debug> fmt::Debug for SectionWatch<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SectionWatch")
            .field("name", &self.name)
            .field("value", &self.value)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "config-file")]
impl<T: DeserializeOwned + PartialEq> SectionWatch<T> {
    /// The section's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The latest valid value.
    pub fn get(&self) -> &T {
        &self.value
    }

    /// Waits for a reload that changes the section and returns the new
    /// value; reloads that leave it equal are skipped. `None` once the
    /// client is gone.
    ///
    /// A new value that does not fit `T` is returned as an error and
    /// [`get`](Self::get) keeps the last valid one; the watch goes on with
    /// the next reload.
    pub async fn changed(&mut self) -> Option<Result<&T, ConfigError>> {
        loop {
            let config = self.watch.changed().await?;
            match config.section::<T>(&self.name) {
                Ok(value) if value == self.value => {}
                Ok(value) => {
                    self.value = value;
                    return Some(Ok(&self.value));
                }
                Err(error) => return Some(Err(error)),
            }
        }
    }
}

/// The configuration of a running client, re-read on reload.
pub(crate) struct LiveConfig {
    sender: watch::Sender<Config>,
}

impl fmt::Debug for LiveConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("LiveConfig")
            .field(&*self.sender.borrow())
            .finish()
    }
}

impl LiveConfig {
    /// Starts with `config`.
    pub(crate) fn new(config: Config) -> Self {
        Self {
            sender: watch::Sender::new(config),
        }
    }

    /// The latest configuration.
    pub(crate) fn current(&self) -> Config {
        self.sender.borrow().clone()
    }

    /// A watch of it.
    pub(crate) fn watch(&self) -> ConfigWatch {
        ConfigWatch {
            receiver: self.sender.subscribe(),
        }
    }

    /// Reads the configuration again and delivers it, keeping RDA's own
    /// settings and the token as they were; a configuration that fails to
    /// load is logged and not delivered.
    pub(crate) fn reload(&self) {
        let current = self.current();
        let next = match current.reload() {
            Ok(next) => next,
            Err(error) => {
                tracing::error!(
                    %error,
                    "the configuration could not be reloaded; the previous one stays in use"
                );
                return;
            }
        };
        if current.raw_token() != next.raw_token() {
            tracing::warn!(
                "the bot token changed in the configuration; it is used from the next start"
            );
        }
        for setting in current.settings().changed(next.settings()) {
            tracing::warn!(
                setting,
                "a setting changed in the configuration; it does not change while the bot \
                 runs and is used from the next start"
            );
        }
        let next = next.with_fixed(current.settings().clone(), current.raw_token().cloned());
        self.sender.send_replace(next);
        tracing::info!("configuration reloaded");
    }
}

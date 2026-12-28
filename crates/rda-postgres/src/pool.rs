//! A small set of connections that reconnect on demand.
//!
//! tokio-postgres pipelines concurrent queries on one connection, so every
//! operation of the store borrows a shared [`Client`] for one statement and
//! no connection is ever held exclusively. Several connections let the
//! server run statements of one process in parallel. A connection that
//! failed is replaced by the next call that picks its slot.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rda_store::{StoreError, StoreErrorKind};
use tokio_postgres::{Client, Config};

use crate::{describe, kind};

/// How a connection is secured.
#[derive(Clone)]
pub(crate) enum Tls {
    /// Plain TCP (or a Unix socket).
    None,
    /// TLS with a verified server certificate.
    #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
    Rustls(tokio_postgres_rustls::MakeRustlsConnect),
}

/// One connection of the pool.
#[derive(Default)]
struct Slot {
    client: Mutex<Option<Arc<Client>>>,
    /// Held while the slot reconnects, so concurrent callers wait for one
    /// new connection instead of opening several.
    connecting: tokio::sync::Mutex<()>,
    /// The attempts to connect that failed: how many, and the last error.
    failed: Mutex<Failed>,
}

/// The failed attempts to connect of a [`Slot`].
#[derive(Default)]
struct Failed {
    count: u64,
    /// The kind and message of the last one; its cause stays with the caller
    /// that tried.
    last: Option<(StoreErrorKind, Box<str>)>,
}

impl Slot {
    fn open(&self) -> Option<Arc<Client>> {
        self.client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .filter(|client| !client.is_closed())
    }

    fn failures(&self) -> u64 {
        let failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        failed.count
    }
}

pub(crate) struct Pool {
    config: Config,
    tls: Tls,
    slots: Box<[Slot]>,
    next: AtomicUsize,
}

impl Pool {
    /// A pool of `size` connections (at least one), the first of which is
    /// `first`.
    pub(crate) fn new(config: Config, tls: Tls, size: usize, first: Client) -> Self {
        let slots: Box<[Slot]> = (0..size.max(1)).map(|_| Slot::default()).collect();
        *slots[0]
            .client
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(first));
        Self {
            config,
            tls,
            slots,
            next: AtomicUsize::new(0),
        }
    }

    /// The settings connections are made with.
    pub(crate) fn config(&self) -> &Config {
        &self.config
    }

    /// How many connections the pool keeps.
    #[cfg(test)]
    pub(crate) fn slots(&self) -> usize {
        self.slots.len()
    }

    /// How connections are secured.
    pub(crate) fn tls(&self) -> &Tls {
        &self.tls
    }

    /// An open connection, taking the slots in turn and opening one when
    /// the slot has none or its connection failed.
    ///
    /// Callers that wait for the same attempt get its result, also when it
    /// failed: were each to try again after the other, a server that does
    /// not answer would hold every one of them up for the whole time limit
    /// of an attempt, one after another.
    pub(crate) async fn get(&self) -> Result<Arc<Client>, StoreError> {
        let slot = &self.slots[self.next.fetch_add(1, Ordering::Relaxed) % self.slots.len()];
        if let Some(client) = slot.open() {
            return Ok(client);
        }
        let failures = slot.failures();
        let _connecting = slot.connecting.lock().await;
        if let Some(client) = slot.open() {
            return Ok(client);
        }
        {
            let failed = slot.failed.lock().unwrap_or_else(PoisonError::into_inner);
            if failed.count != failures
                && let Some((kind, message)) = &failed.last
            {
                return Err(StoreError::new(*kind, message.clone()));
            }
        }
        let client = match connect(&self.config, &self.tls).await {
            Ok(client) => Arc::new(client),
            Err(error) => {
                let mut failed = slot.failed.lock().unwrap_or_else(PoisonError::into_inner);
                failed.count += 1;
                failed.last = Some((error.kind(), error.message().into()));
                return Err(error);
            }
        };
        *slot.client.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&client));
        Ok(client)
    }
}

/// Opens a connection and starts the task that drives it. The task ends
/// when the connection closes, which happens when every [`Client`] for it
/// is dropped.
pub(crate) async fn connect(config: &Config, tls: &Tls) -> Result<Client, StoreError> {
    match tls {
        Tls::None => {
            let (client, connection) = config
                .connect(tokio_postgres::NoTls)
                .await
                .map_err(connect_error)?;
            // A connection's I/O must run as a task of its own; when it
            // fails, the client sees it as closed and is replaced.
            tokio::spawn(async move {
                let _ = connection.await;
            });
            Ok(client)
        }
        #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
        Tls::Rustls(make) => {
            let (client, connection) = config.connect(make.clone()).await.map_err(connect_error)?;
            tokio::spawn(async move {
                let _ = connection.await;
            });
            Ok(client)
        }
    }
}

/// A failed connection attempt as a store error; a refused login and a
/// database that does not exist are `Invalid`, as a refused statement is.
fn connect_error(source: tokio_postgres::Error) -> StoreError {
    let message = format!("postgres: cannot connect: {}", describe(&source));
    StoreError::new(kind(source.code()), message).with_source(source)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use tokio::task::JoinSet;

    use super::*;

    #[expect(
        clippy::disallowed_methods,
        reason = "the server of the test is slow in real time"
    )]
    #[tokio::test]
    async fn callers_that_wait_for_a_failed_attempt_share_its_error() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let attempts = Arc::new(AtomicUsize::new(0));
        let accepting = tokio::spawn({
            let attempts = Arc::clone(&attempts);
            async move {
                // Accepts, says nothing for a moment and hangs up.
                while let Ok((socket, _)) = server.accept().await {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    drop(socket);
                }
            }
        });
        let mut config = Config::new();
        config.host("127.0.0.1").port(port).user("bot");
        let pool = Arc::new(Pool {
            config,
            tls: Tls::None,
            slots: Box::new([Slot::default()]),
            next: AtomicUsize::new(0),
        });
        let mut callers = JoinSet::new();
        for _ in 0..20 {
            let pool = Arc::clone(&pool);
            callers.spawn(async move { pool.get().await.map(drop) });
        }
        while let Some(result) = callers.join_next().await {
            let error = result.unwrap().unwrap_err();
            assert!(error.to_string().contains("cannot connect"), "{error}");
        }
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
        // A later call tries again.
        assert!(pool.get().await.is_err());
        assert_eq!(attempts.load(Ordering::Relaxed), 2);
        accepting.abort();
    }
}

//! A small set of connections that reconnect on demand.
//!
//! tokio-postgres pipelines concurrent queries on one connection, so every
//! operation of the store borrows a shared [`Client`] for one statement and
//! no connection is ever held exclusively. Several connections let the
//! server run statements of one process in parallel. A connection that
//! failed is replaced by the next call that picks its slot.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rda_store::StoreError;
use tokio_postgres::{Client, Config};

use crate::describe;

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
}

impl Slot {
    fn open(&self) -> Option<Arc<Client>> {
        self.client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .filter(|client| !client.is_closed())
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
    pub(crate) async fn get(&self) -> Result<Arc<Client>, StoreError> {
        let slot = &self.slots[self.next.fetch_add(1, Ordering::Relaxed) % self.slots.len()];
        if let Some(client) = slot.open() {
            return Ok(client);
        }
        let _connecting = slot.connecting.lock().await;
        if let Some(client) = slot.open() {
            return Ok(client);
        }
        let client = Arc::new(connect(&self.config, &self.tls).await?);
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

/// A failed connection attempt as a store error.
fn connect_error(source: tokio_postgres::Error) -> StoreError {
    let message = describe(&source);
    StoreError::unavailable(format!("postgres: cannot connect: {message}")).with_source(source)
}

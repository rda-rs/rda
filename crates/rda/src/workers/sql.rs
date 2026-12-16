//! The store's tables in the SQLite storage of a Durable Object.

use rda_store::StoreError;
use rda_store::tables::{Entries, Table, Tables, Transaction};
use worker::{SqlStorage, SqlStorageValue};

/// The table that holds every store table, keyed by table name and key.
/// SQLite compares blobs with `memcmp`, shorter first on a common prefix:
/// the order the store expects.
const CREATE: &str = "CREATE TABLE IF NOT EXISTS rda_store (\
    t TEXT NOT NULL, k BLOB NOT NULL, v BLOB NOT NULL, PRIMARY KEY (t, k))";

/// [`Tables`] on a Durable Object's SQLite storage.
///
/// Statements run synchronously, so one store operation runs without
/// yielding to other events of the object. The runtime commits the writes
/// of such a run together (Cloudflare documents writes without an
/// intervening `await` as one atomic implicit transaction; not verified
/// here, the `worker` crate binds no `transactionSync`). A store
/// operation that fails half-way can therefore keep part of its writes,
/// as with the in-memory store; operations decode everything they need
/// before their first write, which makes that rare.
pub(super) struct SqlTables(SqlStorage);

impl SqlTables {
    /// The tables in `sql`, creating the table on first use.
    pub(super) fn new(sql: SqlStorage) -> Result<Self, StoreError> {
        sql.exec(CREATE, None).map_err(failed)?;
        Ok(Self(sql))
    }
}

impl Tables for SqlTables {
    fn transaction<T>(
        &self,
        op: impl FnOnce(&mut dyn Transaction) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        op(&mut SqlTransaction(&self.0))
    }
}

struct SqlTransaction<'a>(&'a SqlStorage);

impl SqlTransaction<'_> {
    /// The rows of `query` with `bindings`.
    fn rows(
        &self,
        query: &str,
        bindings: Vec<SqlStorageValue>,
    ) -> Result<Vec<Vec<SqlStorageValue>>, StoreError> {
        let cursor = self.0.exec(query, bindings).map_err(failed)?;
        cursor
            .raw()
            .collect::<worker::Result<Vec<_>>>()
            .map_err(failed)
    }

    fn run(&self, query: &str, bindings: Vec<SqlStorageValue>) -> Result<(), StoreError> {
        self.0.exec(query, bindings).map_err(failed).map(drop)
    }
}

impl Transaction for SqlTransaction<'_> {
    fn get(&mut self, table: Table, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        let rows = self.rows(
            "SELECT v FROM rda_store WHERE t = ? AND k = ?",
            vec![table.name().into(), key.to_vec().into()],
        )?;
        rows.into_iter()
            .next()
            .map(|row| blob(row.into_iter().next()))
            .transpose()
    }

    fn put(&mut self, table: Table, key: &[u8], value: &[u8]) -> Result<(), StoreError> {
        self.run(
            "INSERT OR REPLACE INTO rda_store (t, k, v) VALUES (?, ?, ?)",
            vec![
                table.name().into(),
                key.to_vec().into(),
                value.to_vec().into(),
            ],
        )
    }

    fn remove(&mut self, table: Table, key: &[u8]) -> Result<(), StoreError> {
        self.run(
            "DELETE FROM rda_store WHERE t = ? AND k = ?",
            vec![table.name().into(), key.to_vec().into()],
        )
    }

    fn scan(
        &mut self,
        table: Table,
        start: &[u8],
        end: Option<&[u8]>,
        limit: usize,
    ) -> Result<Entries, StoreError> {
        // SQLite reads a negative limit as no limit.
        let limit = i64::try_from(limit).unwrap_or(-1);
        let mut bindings = vec![table.name().into(), start.to_vec().into()];
        let query = match end {
            Some(end) => {
                bindings.push(end.to_vec().into());
                "SELECT k, v FROM rda_store WHERE t = ? AND k >= ? AND k < ? ORDER BY k LIMIT ?"
            }
            None => "SELECT k, v FROM rda_store WHERE t = ? AND k >= ? ORDER BY k LIMIT ?",
        };
        bindings.push(SqlStorageValue::Integer(limit));
        self.rows(query, bindings)?
            .into_iter()
            .map(|row| {
                let mut row = row.into_iter();
                Ok((blob(row.next())?, blob(row.next())?))
            })
            .collect()
    }
}

/// A blob column's bytes.
fn blob(value: Option<SqlStorageValue>) -> Result<Vec<u8>, StoreError> {
    match value {
        Some(SqlStorageValue::Blob(bytes)) => Ok(bytes),
        _ => Err(StoreError::corrupt(
            "a row of the Durable Object's `rda_store` table is not a blob",
        )),
    }
}

/// A SQL error as a store error.
fn failed(error: worker::Error) -> StoreError {
    StoreError::unavailable(format!("Durable Object storage: {error}"))
}

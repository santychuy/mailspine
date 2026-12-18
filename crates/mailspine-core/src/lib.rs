//! The Mailspine engine.
//!
//! Everything that makes an inbox operable lives here: accounts, sync, sending
//! and events. This crate has no command line, HTTP server or UI of its own;
//! those are thin layers in other crates that call into it.

pub mod model;
mod store;

use std::path::Path;

use rusqlite::params;

use model::{Account, Error, Event, Result, Timestamp};
use store::Store;

/// A handle to one engine and its data directory. Cheap to clone; clones share everything.
#[derive(Clone)]
pub struct Engine {
    store: Store,
}

impl Engine {
    /// Opens the engine's database in `data_dir`, creating both if needed.
    ///
    /// # Errors
    /// `Storage` when the directory or database cannot be created, opened or migrated.
    pub async fn open(data_dir: &Path) -> Result<Self> {
        Ok(Self {
            store: Store::open(data_dir).await?,
        })
    }

    /// Every connected account, oldest first.
    ///
    /// # Errors
    /// `Storage` when the database fails.
    pub async fn accounts(&self) -> Result<Vec<Account>> {
        self.store.call(|conn| store::accounts(conn)).await
    }

    /// # Errors
    /// `NotFound` when no account has this id.
    pub async fn account(&self, id: i64) -> Result<Account> {
        self.store
            .call(move |conn| store::account(conn, id))
            .await?
            .ok_or_else(|| Error::NotFound(format!("account {id}")))
    }

    /// Disconnects an account and deletes everything stored for it except its events.
    ///
    /// # Errors
    /// `NotFound` when no account has this id.
    pub async fn remove_account(&self, id: i64) -> Result<()> {
        let removed = self
            .store
            .call(move |conn| conn.execute("DELETE FROM accounts WHERE id = ?1", [id]))
            .await?;
        if removed == 0 {
            return Err(Error::NotFound(format!("account {id}")));
        }
        tracing::info!(account_id = id, "account removed");
        Ok(())
    }

    /// Events with an id greater than `after`, oldest first, at most `limit` (capped at 100).
    /// Pass the last id received as `after` to read on.
    ///
    /// # Errors
    /// `Storage` when the database fails.
    pub async fn events(&self, after: i64, limit: u32) -> Result<Vec<Event>> {
        let limit = limit.min(100);
        self.store
            .call(move |conn| {
                conn.prepare(
                    "SELECT id, at, account_id, kind, data FROM events WHERE id > ?1 ORDER BY id LIMIT ?2",
                )?
                .query_map(params![after, limit], |row| {
                    let data: String = row.get(4)?;
                    Ok(Event {
                        id: row.get(0)?,
                        at: Timestamp(row.get(1)?),
                        account_id: row.get(2)?,
                        kind: store::get_enum(row, 3)?,
                        data: serde_json::from_str(&data).map_err(|e| {
                            rusqlite::Error::FromSqlConversionFailure(
                                4,
                                rusqlite::types::Type::Text,
                                Box::new(e),
                            )
                        })?,
                    })
                })?
                .collect()
            })
            .await
    }
}

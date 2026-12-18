use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::model::{Account, AccountState, Error, EventKind, Result, Server, Timestamp};

const MIGRATIONS: &[&str] = &[
    include_str!("schema.sql"),
    "ALTER TABLE accounts ADD COLUMN permission TEXT NOT NULL DEFAULT 'approval';
     ALTER TABLE sends ADD COLUMN approved_at INTEGER;",
];

#[derive(Clone)]
pub(crate) struct Store {
    conn: Arc<Mutex<Connection>>,
}

impl Store {
    pub(crate) async fn open(dir: &Path) -> Result<Self> {
        let dir = dir.to_owned();
        let conn = tokio::task::spawn_blocking(move || open_blocking(&dir))
            .await
            .map_err(|e| Error::Storage(e.to_string()))??;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Runs `f` with the connection on a blocking thread. Database errors become `Error::Storage`;
    /// return `Ok(Err(..))` from `f` for any other error and flatten it with `??`.
    pub(crate) async fn call<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            // A panic inside a closure rolls its transaction back, so the connection stays usable.
            let mut conn = conn.lock().unwrap_or_else(PoisonError::into_inner);
            f(&mut conn)
        })
        .await
        .map_err(|e| Error::Storage(e.to_string()))?
        .map_err(|e| Error::Storage(e.to_string()))
    }
}

fn open_blocking(dir: &Path) -> Result<Connection> {
    let path = dir.join("mailspine.db");
    create_private(dir, &path)
        .map_err(|e| Error::Storage(format!("cannot create {}: {e}", path.display())))?;
    migrate(&path).map_err(|e| Error::Storage(format!("{}: {e}", path.display())))?
}

#[cfg(unix)]
fn create_private(dir: &Path, file: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(file)
        .map(drop)
}

#[cfg(not(unix))]
fn create_private(dir: &Path, _file: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

fn migrate(path: &Path) -> rusqlite::Result<Result<Connection>> {
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(10))?;
    conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
        row.get::<_, String>(0)
    })?;
    conn.execute_batch("PRAGMA foreign_keys = ON")?;
    let tx = write(&mut conn)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let version = usize::try_from(version).unwrap_or(usize::MAX);
    if version > MIGRATIONS.len() {
        return Ok(Err(Error::Storage(format!(
            "the database has schema version {version}, newer than this engine supports"
        ))));
    }
    for (done, sql) in MIGRATIONS.iter().enumerate().skip(version) {
        tx.execute_batch(sql)?;
        tx.execute_batch(&format!("PRAGMA user_version = {}", done + 1))?;
        tracing::info!(version = done + 1, "database migrated");
    }
    tx.commit()?;
    Ok(Ok(conn))
}

/// Starts a transaction that may write. It takes the write lock up front: a deferred transaction
/// that reads and then writes fails at once, without waiting, when another connection wrote meanwhile.
pub(crate) fn write(conn: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    conn.transaction_with_behavior(TransactionBehavior::Immediate)
}

/// Records an event in the same transaction as the change it describes.
pub(crate) fn insert_event(
    tx: &Transaction<'_>,
    account_id: i64,
    kind: EventKind,
    data: &serde_json::Value,
) -> rusqlite::Result<i64> {
    tx.execute(
        "INSERT INTO events (at, account_id, kind, data) VALUES (?1, ?2, ?3, ?4)",
        params![
            Timestamp::now().0,
            account_id,
            to_text(kind),
            data.to_string()
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

/// Sets an account's state and records an `account_state` event when the state changed.
pub(crate) fn set_account_state(
    tx: &Transaction<'_>,
    account_id: i64,
    state: AccountState,
    error: Option<&str>,
) -> rusqlite::Result<()> {
    let state = to_text(state);
    let changed = tx.execute(
        "UPDATE accounts SET state = ?2, last_error = ?3 WHERE id = ?1 AND state <> ?2",
        params![account_id, state, error],
    )?;
    if changed == 0 {
        tx.execute(
            "UPDATE accounts SET last_error = ?2 WHERE id = ?1",
            params![account_id, error],
        )?;
        return Ok(());
    }
    insert_event(
        tx,
        account_id,
        EventKind::AccountState,
        &serde_json::json!({ "state": state, "error": error }),
    )?;
    Ok(())
}

pub(crate) fn password(conn: &Connection, account_id: i64) -> rusqlite::Result<Option<String>> {
    // shortcut: the password is stored in the database file, move it to the OS keychain before beta
    conn.query_row(
        "SELECT password FROM account_secrets WHERE account_id = ?1",
        [account_id],
        |row| row.get(0),
    )
    .optional()
}

/// The text form of a model enum, as stored in the database: its serde name.
pub(crate) fn to_text<T: Serialize>(value: T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        other => panic!("only unit enum variants are stored as text, got {other:?}"),
    }
}

pub(crate) fn get_enum<T: DeserializeOwned>(row: &Row<'_>, idx: usize) -> rusqlite::Result<T> {
    let text: String = row.get(idx)?;
    serde_json::from_value(serde_json::Value::String(text)).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

const ACCOUNT_COLUMNS: &str = "id, email, name, username, imap_host, imap_port, imap_security, \
     smtp_host, smtp_port, smtp_security, state, last_error, synced_at, permission";

fn account_from_row(row: &Row<'_>) -> rusqlite::Result<Account> {
    Ok(Account {
        id: row.get(0)?,
        email: row.get(1)?,
        name: row.get(2)?,
        username: row.get(3)?,
        imap: Server {
            host: row.get(4)?,
            port: row.get(5)?,
            security: get_enum(row, 6)?,
        },
        smtp: Server {
            host: row.get(7)?,
            port: row.get(8)?,
            security: get_enum(row, 9)?,
        },
        state: get_enum::<AccountState>(row, 10)?,
        last_error: row.get(11)?,
        synced_at: row.get::<_, Option<i64>>(12)?.map(Timestamp),
        permission: get_enum(row, 13)?,
    })
}

pub(crate) fn account(conn: &Connection, id: i64) -> rusqlite::Result<Option<Account>> {
    conn.query_row(
        &format!("SELECT {ACCOUNT_COLUMNS} FROM accounts WHERE id = ?1"),
        [id],
        account_from_row,
    )
    .optional()
}

pub(crate) fn accounts(conn: &Connection) -> rusqlite::Result<Vec<Account>> {
    conn.prepare(&format!(
        "SELECT {ACCOUNT_COLUMNS} FROM accounts ORDER BY id"
    ))?
    .query_map([], account_from_row)?
    .collect()
}

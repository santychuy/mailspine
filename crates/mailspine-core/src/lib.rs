//! The Mailspine engine.
//!
//! Everything that makes an inbox operable lives here: accounts, sync, sending
//! and events. This crate has no command line, HTTP server or UI of its own;
//! those are thin layers in other crates that call into it.

mod imap;
pub mod model;
mod permissions;
mod read;
mod send;
mod service;
mod smtp;
mod store;
mod sync;

use std::path::Path;
use std::time::Duration;

use rusqlite::params;

use model::{
    Account, Error, Event, EventKind, Folder, Message, MessageQuery, MessageSummary, NewAccount,
    NewMessage, Page, Permission, ReadOptions, Result, SendJob, Server, SyncReport, Timestamp,
};
use store::Store;

/// The longest wait for any single network step: connecting, a handshake, or one server reply.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(60);

/// Server text kept in an error: one status line is useful, more could carry mail content.
pub(crate) fn server_text(text: &str) -> String {
    const MAX: usize = 200;
    match text.char_indices().nth(MAX) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_owned(),
    }
}

pub(crate) async fn within<F: Future>(future: F) -> Result<F::Output> {
    tokio::time::timeout(TIMEOUT, future).await.map_err(|_| {
        Error::Network(format!(
            "the server did not answer within {}s",
            TIMEOUT.as_secs()
        ))
    })
}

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

    /// Connects a mail account. Logs in to its IMAP and SMTP servers first and stores
    /// nothing unless both accept the credentials.
    ///
    /// # Errors
    /// `Invalid` for bad input or an email already connected, and `Auth`, `Network` or
    /// `Protocol` when a server fails, with the error naming which one.
    pub async fn add_account(&self, new: NewAccount) -> Result<Account> {
        let new = validate(new)?;
        let email = new.email.clone();
        let exists = self
            .store
            .call(move |conn| {
                conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM accounts WHERE email = ?1)",
                    [email],
                    |row| row.get::<_, bool>(0),
                )
            })
            .await?;
        if exists {
            return Err(duplicate(&new.email));
        }
        let session = imap::connect(&new.imap, &new.username, &new.password)
            .await
            .map_err(|e| naming("IMAP", &new.imap, e))?;
        session.logout().await;
        let conn = smtp::connect(&new.smtp, &new.username, &new.password)
            .await
            .map_err(|e| naming("SMTP", &new.smtp, e))?;
        smtp::quit(conn).await;

        let email = new.email.clone();
        let id = self
            .store
            .call(move |conn| {
                let tx = store::write(conn)?;
                let inserted = tx.execute(
                    "INSERT INTO accounts (email, name, username, imap_host, imap_port, imap_security, \
                     smtp_host, smtp_port, smtp_security, state, created_at, permission) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) ON CONFLICT (email) DO NOTHING",
                    params![
                        new.email,
                        new.name,
                        new.username,
                        new.imap.host,
                        new.imap.port,
                        store::to_text(new.imap.security),
                        new.smtp.host,
                        new.smtp.port,
                        store::to_text(new.smtp.security),
                        store::to_text(model::AccountState::Ok),
                        Timestamp::now().0,
                        store::to_text(new.permission),
                    ],
                )?;
                if inserted == 0 {
                    return Ok(None);
                }
                let id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO account_secrets (account_id, password) VALUES (?1, ?2)",
                    params![id, new.password],
                )?;
                store::insert_event(
                    &tx,
                    id,
                    EventKind::AccountState,
                    &serde_json::json!({ "state": model::AccountState::Ok, "error": null }),
                )?;
                tx.commit()?;
                Ok(Some(id))
            })
            .await?
            .ok_or_else(|| duplicate(&email))?;
        tracing::info!(account_id = id, permission = %store::to_text(new.permission), "account added");
        self.account(id).await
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

    /// Sets what the engine may do for an account. A change applies at once, also to sends
    /// already queued: they are checked again when delivery starts.
    ///
    /// # Errors
    /// `NotFound` when no account has this id.
    pub async fn set_permission(&self, account_id: i64, level: Permission) -> Result<Account> {
        permissions::set(&self.store, account_id, level).await?;
        self.account(account_id).await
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

    /// Brings the local copy of every folder of an account up to date with the server.
    ///
    /// # Errors
    /// `NotFound` for an unknown account; `Auth`, `Network` or `Protocol` when the server fails.
    pub async fn sync(&self, account_id: i64) -> Result<SyncReport> {
        sync::sync(&self.store, account_id).await
    }

    /// The folders of an account, with how fresh each one is.
    ///
    /// # Errors
    /// `NotFound` for an unknown account.
    pub async fn folders(&self, account_id: i64) -> Result<Vec<Folder>> {
        sync::folders(&self.store, account_id).await
    }

    /// One page of messages, newest first.
    ///
    /// # Errors
    /// `NotFound` for an unknown account or folder; `Invalid` for a bad cursor.
    pub async fn messages(&self, query: MessageQuery) -> Result<Page<MessageSummary>> {
        read::messages(&self.store, query).await
    }

    /// One message with its parsed content, bounded by `options`.
    ///
    /// # Errors
    /// `NotFound` for an unknown message.
    pub async fn message(&self, id: i64, options: ReadOptions) -> Result<Message> {
        read::message(&self.store, id, options).await
    }

    /// Stores a message to send as a job. Nothing is sent until it is delivered. The account's
    /// permission decides the job's status: `queued` under `full`, `pending_approval` under
    /// `approval`; under `read_only` nothing is stored.
    ///
    /// # Errors
    /// `NotFound` for an unknown account; `Invalid` for a message that cannot be sent;
    /// `Denied` when the account is read-only.
    pub async fn submit(&self, message: NewMessage) -> Result<SendJob> {
        send::submit(&self.store, message).await
    }

    /// Attempts a queued send now and returns the job with its outcome. A job that is not
    /// queued is returned unchanged. The account's permission is checked first: under
    /// `approval` a job that was not approved goes back to `pending_approval`, and under
    /// `read_only` it fails. Either way nothing is transmitted.
    ///
    /// # Errors
    /// `NotFound` for an unknown send.
    pub async fn deliver(&self, send_id: i64) -> Result<SendJob> {
        send::deliver(&self.store, send_id).await
    }

    /// The most recent sends of an account, newest first, at most `limit` (capped at 100).
    ///
    /// # Errors
    /// `NotFound` for an unknown account.
    pub async fn sends(&self, account_id: i64, limit: u32) -> Result<Vec<SendJob>> {
        send::sends(&self.store, account_id, limit).await
    }

    /// # Errors
    /// `NotFound` for an unknown send.
    pub async fn send(&self, id: i64) -> Result<SendJob> {
        send::send(&self.store, id).await
    }

    /// Queues a failed send again. A send whose outcome is unknown is queued only when
    /// `resend_unknown` is true, since it may already have been delivered.
    ///
    /// # Errors
    /// `NotFound` for an unknown send; `Invalid` when its status does not allow a retry.
    pub async fn retry_send(&self, id: i64, resend_unknown: bool) -> Result<SendJob> {
        send::retry_send(&self.store, id, resend_unknown).await
    }

    /// Approves a send held for approval and queues it. The message is sent exactly as it was
    /// submitted. Delivery happens separately, through `deliver` or the service.
    ///
    /// # Errors
    /// `NotFound` for an unknown send; `Invalid` when it is not pending approval;
    /// `Denied` when the account is read-only.
    pub async fn approve_send(&self, id: i64) -> Result<SendJob> {
        send::approve(&self.store, id).await
    }

    /// Rejects a send held for approval. It is never sent and cannot be retried.
    ///
    /// # Errors
    /// `NotFound` for an unknown send; `Invalid` when it is not pending approval.
    pub async fn reject_send(&self, id: i64) -> Result<SendJob> {
        send::reject(&self.store, id).await
    }

    /// Attempts every queued send and returns how many were attempted.
    ///
    /// # Errors
    /// `Storage` when the database fails.
    pub async fn deliver_queued(&self) -> Result<u32> {
        send::deliver_queued(&self.store).await
    }

    /// Runs the engine as a service: keeps every account synced and delivers queued sends,
    /// until `shutdown` completes.
    ///
    /// # Errors
    /// `Storage` when the database fails.
    pub async fn run(&self, shutdown: impl Future<Output = ()> + Send) -> Result<()> {
        service::run(self, shutdown).await
    }
}

fn validate(mut new: NewAccount) -> Result<NewAccount> {
    new.email = new.email.trim().to_owned();
    new.username = new.username.trim().to_owned();
    new.name = new
        .name
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty());
    let well_formed = new
        .email
        .split_once('@')
        .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty())
        && !new.email.contains(char::is_whitespace);
    if !well_formed {
        return Err(Error::Invalid(format!(
            "{:?} is not an email address",
            new.email
        )));
    }
    if new.username.is_empty() || new.password.is_empty() {
        return Err(Error::Invalid(
            "a username and a password are required".into(),
        ));
    }
    for (kind, server) in [("IMAP", &mut new.imap), ("SMTP", &mut new.smtp)] {
        server.host = server.host.trim().to_owned();
        if server.host.is_empty() || server.port == 0 {
            return Err(Error::Invalid(format!(
                "the {kind} server needs a host and a port"
            )));
        }
        server
            .refuse_plaintext_off_loopback()
            .map_err(|e| naming(kind, server, e))?;
    }
    Ok(new)
}

fn duplicate(email: &str) -> Error {
    Error::Invalid(format!("an account for {email} already exists"))
}

fn naming(kind: &str, server: &Server, error: Error) -> Error {
    let at = |detail: String| format!("{kind} server {}:{}: {detail}", server.host, server.port);
    match error {
        Error::NotFound(d) => Error::NotFound(at(d)),
        Error::Invalid(d) => Error::Invalid(at(d)),
        Error::Auth(d) => Error::Auth(at(d)),
        Error::Network(d) => Error::Network(at(d)),
        Error::Protocol(d) => Error::Protocol(at(d)),
        Error::Storage(d) => Error::Storage(at(d)),
        Error::Denied(d) => Error::Denied(at(d)),
    }
}

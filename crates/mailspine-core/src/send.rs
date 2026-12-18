use std::hash::{BuildHasher, RandomState};
use std::time::{Duration, Instant, SystemTime};

use lettre::Address;
use mail_builder::MessageBuilder;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use crate::model::{
    Account, AccountState, Error, EventKind, FolderRole, NewMessage, Result, SendJob, SendStatus,
    SentCopy, Timestamp,
};
use crate::permissions::{self, Action, Decision, Permit};
use crate::smtp::{self, Outcome};
use crate::store::{self, Store};
use crate::{imap, naming};

const COLUMNS: &str = "id, account_id, status, error, attempts, message_id, recipients_json, \
     subject, sent_copy, created_at, updated_at, approved_at";

/// The longest one delivery attempt may take, from connecting to the server's final reply.
const ATTEMPT: Duration = Duration::from_mins(5);

/// A job still `sending` this long after its claim was left behind by a stopped engine:
/// a live attempt ends within `ATTEMPT` plus one closing step.
const STALE_AFTER_SECS: i64 = 900;

pub(crate) async fn submit(store: &Store, message: NewMessage) -> Result<SendJob> {
    let to = addresses(&message.to)?;
    let cc = addresses(&message.cc)?;
    let bcc = addresses(&message.bcc)?;
    if to.is_empty() && cc.is_empty() && bcc.is_empty() {
        return Err(Error::Invalid(
            "a message needs at least one recipient".into(),
        ));
    }
    let account_id = message.account_id;
    let job = store
        .call(move |conn| {
            let tx = store::write(conn)?;
            let Some(account) = store::account(&tx, account_id)? else {
                return Ok(Err(Error::NotFound(format!("account {account_id}"))));
            };
            if let Some(key) = &message.idempotency_key
                && let Some(job) = tx
                    .query_row(
                        &format!(
                            "SELECT {COLUMNS} FROM sends WHERE account_id = ?1 AND idempotency_key = ?2"
                        ),
                        params![account_id, key],
                        job_from_row,
                    )
                    .optional()?
            {
                return Ok(Ok(job));
            }
            let status = match permissions::check(&tx, account_id, Action::Send, false)? {
                (_, Decision::Allow(_)) => SendStatus::Queued,
                (_, Decision::Hold) => SendStatus::PendingApproval,
                (level, Decision::Deny) => {
                    let denied = permissions::deny(&tx, account_id, level, Action::Send)?;
                    tx.commit()?;
                    return Ok(Err(denied));
                }
            };
            let parent = match message.reply_to_message {
                None => None,
                Some(id) => match parent(&tx, account_id, id)? {
                    Some(parent) => Some(parent),
                    None => return Ok(Err(Error::NotFound(format!("message {id}")))),
                },
            };
            let message_id = format!("{}@{}", unique_id(), domain(&account.email));
            let raw = match build(&account, &message, &to, &cc, parent, &message_id) {
                Ok(raw) => raw,
                Err(e) => return Ok(Err(Error::Invalid(format!("cannot build the message: {e}")))),
            };
            let recipients: Vec<&String> = to.iter().chain(&cc).chain(&bcc).collect();
            let now = Timestamp::now().0;
            tx.execute(
                "INSERT INTO sends (account_id, status, message_id, mail_from, recipients_json, \
                 subject, raw, sent_copy, idempotency_key, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                params![
                    account_id,
                    store::to_text(status),
                    message_id,
                    account.email,
                    serde_json::json!(recipients).to_string(),
                    message.subject,
                    raw,
                    store::to_text(SentCopy::Pending),
                    message.idempotency_key,
                    now,
                ],
            )?;
            let id = tx.last_insert_rowid();
            updated(&tx, id, account_id, status)?;
            tx.commit()?;
            if status == SendStatus::PendingApproval {
                tracing::info!(send_id = id, account_id, recipients = recipients.len(), bytes = raw.len(), "send held for approval");
            } else {
                tracing::info!(send_id = id, account_id, recipients = recipients.len(), bytes = raw.len(), "send queued");
            }
            load(conn, id).map(Ok)
        })
        .await??;
    Ok(job)
}

pub(crate) async fn deliver(store: &Store, send_id: i64) -> Result<SendJob> {
    let Some((claim, permit)) = store.call(move |conn| claim(conn, send_id)).await? else {
        return send(store, send_id).await;
    };
    let started = Instant::now();
    let (outcome, auth_failed) = attempt(&claim, &permit).await;
    let (status, error) = match outcome {
        Outcome::Sent => (SendStatus::Sent, None),
        Outcome::Failed(e) => (SendStatus::Failed, Some(e)),
        Outcome::Unknown(e) => (SendStatus::Unknown, Some(e)),
    };
    let account_id = claim.account.id;
    let reason = error.clone();
    let recorded = store
        .call(move |conn| {
            let tx = store::write(conn)?;
            let recorded = transition(
                &tx,
                send_id,
                account_id,
                SendStatus::Sending,
                status,
                reason.as_deref(),
            )?;
            if auth_failed {
                store::set_account_state(
                    &tx,
                    account_id,
                    AccountState::AuthFailed,
                    reason.as_deref(),
                )?;
            }
            tx.commit()?;
            Ok(recorded)
        })
        .await?;
    if !recorded {
        tracing::error!(
            send_id,
            account_id,
            status = %store::to_text(status),
            "the send was no longer in progress when its attempt ended, so this outcome was not recorded"
        );
        return send(store, send_id).await;
    }
    tracing::info!(
        send_id,
        account_id,
        status = %store::to_text(status),
        recipients = claim.recipients.len(),
        elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "send attempted"
    );
    if status == SendStatus::Sent {
        save_copy(store, send_id, &claim, &permit).await;
    }
    send(store, send_id).await
}

pub(crate) async fn sends(store: &Store, account_id: i64, limit: u32) -> Result<Vec<SendJob>> {
    let limit = limit.min(100);
    store
        .call(move |conn| {
            if store::account(conn, account_id)?.is_none() {
                return Ok(Err(Error::NotFound(format!("account {account_id}"))));
            }
            conn.prepare(&format!(
                "SELECT {COLUMNS} FROM sends WHERE account_id = ?1 ORDER BY id DESC LIMIT ?2"
            ))?
            .query_map(params![account_id, limit], job_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map(Ok)
        })
        .await?
}

pub(crate) async fn send(store: &Store, id: i64) -> Result<SendJob> {
    store
        .call(move |conn| {
            conn.query_row(
                &format!("SELECT {COLUMNS} FROM sends WHERE id = ?1"),
                [id],
                job_from_row,
            )
            .optional()
        })
        .await?
        .ok_or_else(|| Error::NotFound(format!("send {id}")))
}

pub(crate) async fn retry_send(store: &Store, id: i64, resend_unknown: bool) -> Result<SendJob> {
    store
        .call(move |conn| {
            let tx = store::write(conn)?;
            let Some((account_id, status)) = tx
                .query_row(
                    "SELECT account_id, status FROM sends WHERE id = ?1",
                    [id],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            store::get_enum::<SendStatus>(row, 1)?,
                        ))
                    },
                )
                .optional()?
            else {
                return Ok(Err(Error::NotFound(format!("send {id}"))));
            };
            match status {
                SendStatus::Failed => {}
                SendStatus::Unknown if resend_unknown => {}
                SendStatus::Unknown => {
                    return Ok(Err(Error::Invalid(format!(
                        "send {id} may already have been delivered: its outcome is unknown. \
                         Check with a recipient or the Sent folder, and retry with resend_unknown \
                         only if it did not arrive"
                    ))));
                }
                other => {
                    return Ok(Err(Error::Invalid(format!(
                        "send {id} is {}; only a failed or unknown send can be retried",
                        store::to_text(other)
                    ))));
                }
            }
            transition(&tx, id, account_id, status, SendStatus::Queued, None)?;
            tx.commit()?;
            tracing::info!(send_id = id, account_id, "send queued again");
            Ok(Ok(()))
        })
        .await??;
    deliver(store, id).await
}

pub(crate) async fn approve(store: &Store, id: i64) -> Result<SendJob> {
    store
        .call(move |conn| {
            let tx = store::write(conn)?;
            let Some(account_id) = pending(&tx, id)? else {
                return Ok(Err(not_pending(&tx, id)?));
            };
            if let (level, Decision::Deny) =
                permissions::check(&tx, account_id, Action::Send, true)?
            {
                let denied = permissions::deny(&tx, account_id, level, Action::Send)?;
                tx.commit()?;
                return Ok(Err(denied));
            }
            transition(
                &tx,
                id,
                account_id,
                SendStatus::PendingApproval,
                SendStatus::Queued,
                None,
            )?;
            tx.execute(
                "UPDATE sends SET approved_at = ?2 WHERE id = ?1",
                params![id, Timestamp::now().0],
            )?;
            tx.commit()?;
            tracing::info!(send_id = id, account_id, "send approved");
            load(conn, id).map(Ok)
        })
        .await?
}

pub(crate) async fn reject(store: &Store, id: i64) -> Result<SendJob> {
    store
        .call(move |conn| {
            let tx = store::write(conn)?;
            let Some(account_id) = pending(&tx, id)? else {
                return Ok(Err(not_pending(&tx, id)?));
            };
            transition(
                &tx,
                id,
                account_id,
                SendStatus::PendingApproval,
                SendStatus::Rejected,
                None,
            )?;
            tx.commit()?;
            tracing::info!(send_id = id, account_id, "send rejected");
            load(conn, id).map(Ok)
        })
        .await?
}

/// The account of a send waiting for approval, or `None` when it is not waiting.
fn pending(tx: &Transaction<'_>, id: i64) -> rusqlite::Result<Option<i64>> {
    tx.query_row(
        "SELECT account_id FROM sends WHERE id = ?1 AND status = ?2",
        params![id, store::to_text(SendStatus::PendingApproval)],
        |row| row.get(0),
    )
    .optional()
}

fn not_pending(tx: &Transaction<'_>, id: i64) -> rusqlite::Result<Error> {
    let status = tx
        .query_row("SELECT status FROM sends WHERE id = ?1", [id], |row| {
            store::get_enum::<SendStatus>(row, 0)
        })
        .optional()?;
    Ok(match status {
        None => Error::NotFound(format!("send {id}")),
        Some(status) => Error::Invalid(format!(
            "send {id} is {}; only a send pending approval can be approved or rejected",
            store::to_text(status)
        )),
    })
}

pub(crate) async fn deliver_queued(store: &Store) -> Result<u32> {
    let queued = store
        .call(|conn| {
            let tx = store::write(conn)?;
            let stale: Vec<(i64, i64)> = tx
                .prepare("SELECT id, account_id FROM sends WHERE status = ?1 AND updated_at < ?2")?
                .query_map(
                    params![
                        store::to_text(SendStatus::Sending),
                        Timestamp::now().0 - STALE_AFTER_SECS
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?
                .collect::<rusqlite::Result<_>>()?;
            for (id, account_id) in stale {
                transition(
                    &tx,
                    id,
                    account_id,
                    SendStatus::Sending,
                    SendStatus::Unknown,
                    Some("the engine stopped during the attempt, so the message may or may not have been sent"),
                )?;
                tracing::warn!(send_id = id, account_id, "send interrupted mid-attempt, now unknown");
            }
            // Retrying with credentials the server already rejected risks locking the account.
            let queued: Vec<i64> = tx
                .prepare(
                    "SELECT s.id FROM sends s JOIN accounts a ON a.id = s.account_id \
                     WHERE s.status = ?1 AND a.state <> ?2 ORDER BY s.id",
                )?
                .query_map(
                    params![
                        store::to_text(SendStatus::Queued),
                        store::to_text(AccountState::AuthFailed)
                    ],
                    |row| row.get(0),
                )?
                .collect::<rusqlite::Result<_>>()?;
            tx.commit()?;
            Ok(queued)
        })
        .await?;
    for &id in &queued {
        if let Err(error) = deliver(store, id).await {
            tracing::error!(send_id = id, %error, "delivering a queued send failed");
        }
    }
    Ok(u32::try_from(queued.len()).unwrap_or(u32::MAX))
}

struct Claim {
    account: Account,
    password: String,
    mail_from: String,
    recipients: Vec<String>,
    raw: Vec<u8>,
}

/// Starts an attempt on a queued send, if the account's permission allows it now. Otherwise
/// the send moves back to `pending_approval` or fails, and nothing is returned to transmit.
fn claim(conn: &mut Connection, id: i64) -> rusqlite::Result<Option<(Claim, Permit)>> {
    let tx = store::write(conn)?;
    let Some((account_id, mail_from, recipients, raw, approved)) = tx
        .query_row(
            "SELECT account_id, mail_from, recipients_json, raw, approved_at IS NOT NULL \
             FROM sends WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    json_column::<Vec<String>>(row, 2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(None);
    };
    let permit = match permissions::check(&tx, account_id, Action::Send, approved)? {
        (_, Decision::Allow(permit)) => permit,
        (_, Decision::Hold) => {
            if transition(
                &tx,
                id,
                account_id,
                SendStatus::Queued,
                SendStatus::PendingApproval,
                None,
            )? {
                tracing::info!(send_id = id, account_id, "queued send held for approval");
            }
            tx.commit()?;
            return Ok(None);
        }
        (level, Decision::Deny) => {
            let blocked = format!(
                "blocked: {}",
                permissions::refusal(account_id, level, Action::Send)
            );
            if transition(
                &tx,
                id,
                account_id,
                SendStatus::Queued,
                SendStatus::Failed,
                Some(&blocked),
            )? {
                tracing::warn!(send_id = id, account_id, permission = %store::to_text(level), "queued send blocked");
            }
            tx.commit()?;
            return Ok(None);
        }
    };
    let (Some(account), Some(password)) = (
        store::account(&tx, account_id)?,
        store::password(&tx, account_id)?,
    ) else {
        return Ok(None);
    };
    if !transition(
        &tx,
        id,
        account_id,
        SendStatus::Queued,
        SendStatus::Sending,
        None,
    )? {
        return Ok(None);
    }
    tx.execute(
        "UPDATE sends SET attempts = attempts + 1 WHERE id = ?1",
        [id],
    )?;
    tx.commit()?;
    Ok(Some((
        Claim {
            account,
            password,
            mail_from,
            recipients,
            raw,
        },
        permit,
    )))
}

async fn attempt(claim: &Claim, _: &Permit) -> (Outcome, bool) {
    let parsed = claim
        .recipients
        .iter()
        .map(|r| r.parse::<Address>())
        .collect::<std::result::Result<Vec<_>, _>>()
        .and_then(|recipients| Ok((claim.mail_from.parse::<Address>()?, recipients)));
    let Ok((from, recipients)) = parsed else {
        return (
            Outcome::Failed("a stored address cannot be parsed".into()),
            false,
        );
    };
    let server = &claim.account.smtp;
    let deadline = tokio::time::Instant::now() + ATTEMPT;
    let connected = tokio::time::timeout_at(
        deadline,
        smtp::connect(server, &claim.account.username, &claim.password),
    )
    .await
    .unwrap_or_else(|_| {
        Err(Error::Network(smtp::over_time(
            "before the message was transmitted",
        )))
    });
    match connected {
        Ok(conn) => (
            smtp::transmit(conn, from, recipients, &claim.raw, deadline).await,
            false,
        ),
        Err(e) => {
            let auth = matches!(e, Error::Auth(_));
            (Outcome::Failed(naming("SMTP", server, e).to_string()), auth)
        }
    }
}

/// Runs after the send outcome is recorded, so a failure here only shows in `sent_copy` and the log.
async fn save_copy(store: &Store, send_id: i64, claim: &Claim, permit: &Permit) {
    let account_id = claim.account.id;
    let folder: Result<Option<String>> = store
        .call(move |conn| {
            conn.query_row(
                "SELECT name FROM folders WHERE account_id = ?1 AND role = ?2 ORDER BY id LIMIT 1",
                params![account_id, store::to_text(FolderRole::Sent)],
                |row| row.get(0),
            )
            .optional()
        })
        .await;
    let copy = match folder {
        Ok(None) => SentCopy::Skipped,
        Ok(Some(folder)) => match append(claim, permit, &folder).await {
            Ok(()) => SentCopy::Saved,
            Err(e) => {
                tracing::warn!(send_id, account_id, error = %e, "saving the sent copy failed");
                SentCopy::Failed
            }
        },
        Err(e) => {
            tracing::warn!(send_id, account_id, error = %e, "saving the sent copy failed");
            SentCopy::Failed
        }
    };
    tracing::debug!(send_id, account_id, sent_copy = %store::to_text(copy), "sent copy");
    let recorded = store
        .call(move |conn| {
            conn.execute(
                "UPDATE sends SET sent_copy = ?2, updated_at = ?3 WHERE id = ?1",
                params![send_id, store::to_text(copy), Timestamp::now().0],
            )
        })
        .await;
    if let Err(e) = recorded {
        tracing::error!(send_id, account_id, error = %e, "recording the sent copy failed");
    }
}

async fn append(claim: &Claim, _: &Permit, folder: &str) -> Result<()> {
    let account = &claim.account;
    let mut session = imap::connect(&account.imap, &account.username, &claim.password).await?;
    session
        .command_with_literal(
            &format!("APPEND {} (\\Seen)", imap::quote_mailbox(folder)),
            &claim.raw,
        )
        .await?;
    session.logout().await;
    Ok(())
}

/// Moves a send from `from` to `to` and records the event; false when it was not in `from`.
fn transition(
    tx: &Transaction<'_>,
    id: i64,
    account_id: i64,
    from: SendStatus,
    to: SendStatus,
    error: Option<&str>,
) -> rusqlite::Result<bool> {
    let changed = tx.execute(
        "UPDATE sends SET status = ?3, error = ?4, updated_at = ?5 WHERE id = ?1 AND status = ?2",
        params![
            id,
            store::to_text(from),
            store::to_text(to),
            error,
            Timestamp::now().0
        ],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    updated(tx, id, account_id, to)?;
    Ok(true)
}

fn updated(
    tx: &Transaction<'_>,
    id: i64,
    account_id: i64,
    status: SendStatus,
) -> rusqlite::Result<()> {
    store::insert_event(
        tx,
        account_id,
        EventKind::SendUpdated,
        &serde_json::json!({ "send_id": id, "status": status }),
    )
    .map(drop)
}

fn load(conn: &Connection, id: i64) -> rusqlite::Result<SendJob> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM sends WHERE id = ?1"),
        [id],
        job_from_row,
    )
}

fn job_from_row(row: &Row<'_>) -> rusqlite::Result<SendJob> {
    Ok(SendJob {
        id: row.get(0)?,
        account_id: row.get(1)?,
        status: store::get_enum(row, 2)?,
        error: row.get(3)?,
        attempts: row.get(4)?,
        message_id: row.get(5)?,
        recipients: json_column(row, 6)?,
        subject: row.get(7)?,
        sent_copy: store::get_enum(row, 8)?,
        created_at: Timestamp(row.get(9)?),
        updated_at: Timestamp(row.get(10)?),
        approved_at: row.get::<_, Option<i64>>(11)?.map(Timestamp),
    })
}

fn json_column<T: serde::de::DeserializeOwned>(row: &Row<'_>, idx: usize) -> rusqlite::Result<T> {
    let text: String = row.get(idx)?;
    serde_json::from_str(&text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

struct Parent {
    message_id: Option<String>,
    references: Vec<String>,
}

fn parent(conn: &Connection, account_id: i64, id: i64) -> rusqlite::Result<Option<Parent>> {
    conn.query_row(
        "SELECT m.message_id, m.refs_json FROM messages m JOIN folders f ON f.id = m.folder_id \
         WHERE m.id = ?1 AND f.account_id = ?2",
        params![id, account_id],
        |row| {
            Ok(Parent {
                message_id: row.get(0)?,
                references: json_column(row, 1)?,
            })
        },
    )
    .optional()
}

fn build(
    account: &Account,
    message: &NewMessage,
    to: &[String],
    cc: &[String],
    parent: Option<Parent>,
    message_id: &str,
) -> std::io::Result<Vec<u8>> {
    let mut builder = MessageBuilder::new()
        .message_id(message_id)
        .date(Timestamp::now().0)
        .subject(message.subject.as_str())
        .text_body(message.text.as_str());
    builder = match &account.name {
        Some(name) => builder.from((name.as_str(), account.email.as_str())),
        None => builder.from(account.email.as_str()),
    };
    if !to.is_empty() {
        builder = builder.to(to.to_vec());
    }
    if !cc.is_empty() {
        builder = builder.cc(cc.to_vec());
    }
    if let Some(html) = &message.html {
        builder = builder.html_body(html.as_str());
    }
    if let Some(Parent {
        message_id,
        mut references,
    }) = parent
    {
        if let Some(id) = message_id {
            references.push(id.clone());
            builder = builder.in_reply_to(id);
        }
        if !references.is_empty() {
            builder = builder.references(references);
        }
    }
    builder.write_to_vec()
}

fn addresses(list: &[String]) -> Result<Vec<String>> {
    list.iter()
        .map(|raw| {
            let address = raw.trim();
            // shortcut: internationalized addresses (SMTPUTF8) are refused, support them when a user needs one
            if !address.is_ascii() {
                return Err(Error::Invalid(format!(
                    "{address:?}: only ASCII addresses are supported"
                )));
            }
            address
                .parse::<Address>()
                .map(|_| address.to_owned())
                .map_err(|e| Error::Invalid(format!("{address:?} is not an email address: {e}")))
        })
        .collect()
}

fn unique_id() -> String {
    let state = RandomState::new();
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{:016x}{:016x}",
        state.hash_one(now),
        state.hash_one(std::process::id())
    )
}

fn domain(email: &str) -> &str {
    email
        .rsplit_once('@')
        .map_or("localhost", |(_, domain)| domain)
}

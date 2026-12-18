use std::collections::{HashMap, HashSet};
use std::time::Instant;

use async_imap::imap_proto::{AttributeValue, MailboxDatum, NameAttribute, Response, ResponseCode};
use mail_parser::{AddressList, DateTime, MessageParser};
use rusqlite::{Connection, Transaction, params};

use crate::imap::{self, Imap};
use crate::model::{
    Account, AccountState, Address, Error, EventKind, Folder, FolderRole, Result, SyncReport,
    Timestamp,
};
use crate::store::{self, Store};

const BATCH: usize = 100;

struct FolderRow {
    id: i64,
    name: String,
}

struct Header {
    uid: u32,
    flags: Vec<String>,
    received_at: i64,
    size: u32,
    message_id: Option<String>,
    subject: Option<String>,
    from: Vec<Address>,
    to: Vec<Address>,
    cc: Vec<Address>,
    date: Option<i64>,
    references: Vec<String>,
}

pub(crate) async fn sync(store: &Store, account_id: i64) -> Result<SyncReport> {
    let (account, password) = credentials(store, account_id).await?;
    let started = Instant::now();
    let mut imap = match imap::connect(&account.imap, &account.username, &password).await {
        Ok(imap) => imap,
        Err(e) => {
            tracing::warn!(account_id, error = %e, "sync could not log in");
            finish(store, account_id, Some(&e), false).await?;
            return Err(e);
        }
    };
    let listing = match imap.command(r#"LIST "" "*""#).await {
        Ok(listing) => listing,
        Err(e) => {
            tracing::warn!(account_id, error = %e, "listing folders failed");
            finish(store, account_id, Some(&e), false).await?;
            return Err(e);
        }
    };
    let remote = mailboxes(&listing);
    let folders = store
        .call(move |conn| save_folders(conn, account_id, &remote))
        .await?;

    let mut report = SyncReport {
        account_id,
        folders_synced: 0,
        folders_failed: 0,
        messages_added: 0,
        messages_removed: 0,
        flags_changed: 0,
    };
    let mut lost = None;
    for folder in folders {
        let folder_started = Instant::now();
        match sync_folder(store, &mut imap, account_id, &folder, &mut report).await {
            Ok(()) => {
                report.folders_synced += 1;
                tracing::debug!(account_id, folder = %folder.name, ms = folder_started.elapsed().as_millis(), "folder synced");
            }
            Err(e) => {
                report.folders_failed += 1;
                tracing::warn!(account_id, folder = %folder.name, error = %e, "folder sync failed");
                let message = e.to_string();
                store
                    .call(move |conn| {
                        conn.execute(
                            "UPDATE folders SET last_error = ?2 WHERE id = ?1",
                            params![folder.id, message],
                        )
                    })
                    .await?;
                if !imap.is_usable() {
                    lost = Some(e);
                    break;
                }
            }
        }
    }
    if lost.is_none() {
        imap.logout().await;
    }
    finish(store, account_id, lost.as_ref(), report.folders_failed == 0).await?;
    tracing::info!(
        account_id,
        folders_synced = report.folders_synced,
        folders_failed = report.folders_failed,
        added = report.messages_added,
        removed = report.messages_removed,
        flags_changed = report.flags_changed,
        ms = started.elapsed().as_millis(),
        "sync finished"
    );
    Ok(report)
}

pub(crate) async fn credentials(store: &Store, account_id: i64) -> Result<(Account, String)> {
    store
        .call(move |conn| {
            Ok(store::account(conn, account_id)?.zip(store::password(conn, account_id)?))
        })
        .await?
        .ok_or_else(|| Error::NotFound(format!("account {account_id}")))
}

async fn finish(store: &Store, account_id: i64, error: Option<&Error>, synced: bool) -> Result<()> {
    let state = match error {
        None => AccountState::Ok,
        Some(Error::Auth(_)) => AccountState::AuthFailed,
        Some(_) => AccountState::Error,
    };
    let message = error.map(ToString::to_string);
    store
        .call(move |conn| {
            let tx = store::write(conn)?;
            store::set_account_state(&tx, account_id, state, message.as_deref())?;
            if synced {
                tx.execute(
                    "UPDATE accounts SET synced_at = ?2 WHERE id = ?1",
                    params![account_id, Timestamp::now().0],
                )?;
            }
            tx.commit()
        })
        .await
}

fn mailboxes(listing: &[Response<'_>]) -> Vec<(String, Option<FolderRole>)> {
    let mut found: Vec<(String, Option<FolderRole>)> = listing
        .iter()
        .filter_map(|response| match response {
            Response::MailboxData(MailboxDatum::List(list)) => Some(list),
            _ => None,
        })
        .filter(|list| {
            !list.name_attributes.iter().any(|a| match a {
                NameAttribute::NoSelect => true,
                NameAttribute::Extension(e) => e.eq_ignore_ascii_case("\\NonExistent"),
                _ => false,
            })
        })
        .map(|list| {
            let name = imap::mailbox_name(&list.name);
            let role = if name.eq_ignore_ascii_case("INBOX") {
                Some(FolderRole::Inbox)
            } else {
                list.name_attributes.iter().find_map(special_use)
            };
            (name, role)
        })
        .collect();
    let mut taken: Vec<FolderRole> = found.iter().filter_map(|(_, role)| *role).collect();
    for (name, role) in &mut found {
        if role.is_none()
            && let Some(guess) = role_by_name(name)
            && !taken.contains(&guess)
        {
            taken.push(guess);
            *role = Some(guess);
        }
    }
    found
}

fn special_use(attribute: &NameAttribute<'_>) -> Option<FolderRole> {
    Some(match attribute {
        NameAttribute::Sent => FolderRole::Sent,
        NameAttribute::Drafts => FolderRole::Drafts,
        NameAttribute::Trash => FolderRole::Trash,
        NameAttribute::Junk => FolderRole::Junk,
        NameAttribute::Archive => FolderRole::Archive,
        NameAttribute::All => FolderRole::All,
        NameAttribute::Flagged => FolderRole::Flagged,
        _ => return None,
    })
}

fn role_by_name(name: &str) -> Option<FolderRole> {
    let leaf = name
        .rsplit(['/', '.'])
        .next()
        .unwrap_or(name)
        .to_lowercase();
    Some(match leaf.as_str() {
        "sent" | "sent items" | "sent messages" => FolderRole::Sent,
        "drafts" => FolderRole::Drafts,
        "trash" | "deleted items" => FolderRole::Trash,
        "junk" | "spam" => FolderRole::Junk,
        "archive" => FolderRole::Archive,
        _ => return None,
    })
}

fn save_folders(
    conn: &mut Connection,
    account_id: i64,
    remote: &[(String, Option<FolderRole>)],
) -> rusqlite::Result<Vec<FolderRow>> {
    let tx = store::write(conn)?;
    for (name, role) in remote {
        tx.execute(
            "INSERT INTO folders (account_id, name, role) VALUES (?1, ?2, ?3) \
             ON CONFLICT (account_id, name) DO UPDATE SET role = excluded.role",
            params![account_id, name, role.map(store::to_text)],
        )?;
    }
    let names: HashSet<&str> = remote.iter().map(|(name, _)| name.as_str()).collect();
    let stored: Vec<FolderRow> = tx
        .prepare(
            "SELECT id, name FROM folders WHERE account_id = ?1 ORDER BY role IS NOT 'inbox', name",
        )?
        .query_map([account_id], |row| {
            Ok(FolderRow {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let (kept, gone): (Vec<FolderRow>, Vec<FolderRow>) = stored
        .into_iter()
        .partition(|folder| names.contains(folder.name.as_str()));
    for folder in &gone {
        tx.execute("DELETE FROM folders WHERE id = ?1", [folder.id])?;
        store::insert_event(
            &tx,
            account_id,
            EventKind::FolderRemoved,
            &serde_json::json!({ "folder": folder.name }),
        )?;
        tracing::info!(account_id, folder = %folder.name, "folder no longer on the server, removed");
    }
    tx.commit()?;
    Ok(kept)
}

async fn sync_folder(
    store: &Store,
    imap: &mut Imap,
    account_id: i64,
    folder: &FolderRow,
    report: &mut SyncReport,
) -> Result<()> {
    let examined = imap
        .command(&format!("EXAMINE {}", imap::quote_mailbox(&folder.name)))
        .await?;
    let validity = examined
        .iter()
        .find_map(|response| match response {
            Response::Data { outcome, .. } => match outcome.code {
                Some(ResponseCode::UidValidity(validity)) => Some(validity),
                _ => None,
            },
            _ => None,
        })
        .ok_or_else(|| Error::Protocol("EXAMINE returned no UIDVALIDITY".into()))?;
    let exists = examined
        .iter()
        .find_map(|response| match response {
            Response::MailboxData(MailboxDatum::Exists(n)) => Some(*n),
            _ => None,
        })
        .ok_or_else(|| Error::Protocol("EXAMINE returned no EXISTS".into()))?;

    let (folder_id, name) = (folder.id, folder.name.clone());
    let (baseline_done, stored) = store
        .call(move |conn| open_folder(conn, account_id, folder_id, &name, validity))
        .await?;

    // shortcut: full UID and FLAGS scan on every pass, use CONDSTORE/QRESYNC when mailboxes are large enough to matter
    let remote = scan(imap, exists).await?;

    let mut new: Vec<u32> = remote
        .keys()
        .filter(|uid| !stored.contains_key(uid))
        .copied()
        .collect();
    new.sort_unstable();
    let mut missing = 0;
    for chunk in new.chunks(BATCH) {
        let responses = imap
            .command(&format!(
                "UID FETCH {} (UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER])",
                uid_set(chunk)
            ))
            .await?;
        let headers: Vec<Header> = responses
            .iter()
            .filter_map(header)
            .filter(|header| chunk.binary_search(&header.uid).is_ok())
            .collect();
        missing += chunk.len()
            - headers
                .iter()
                .map(|header| header.uid)
                .collect::<HashSet<u32>>()
                .len();
        let name = folder.name.clone();
        let added = store
            .call(move |conn| {
                insert_messages(conn, account_id, folder_id, &name, baseline_done, &headers)
            })
            .await?;
        report.messages_added += added;
        tracing::debug!(account_id, folder = %folder.name, fetched = chunk.len(), added, "message batch stored");
    }
    if missing > 0 {
        return Err(Error::Protocol(format!(
            "the server did not return {missing} of the {} new messages requested",
            new.len()
        )));
    }

    let name = folder.name.clone();
    let (removed, changed) = store
        .call(move |conn| {
            reconcile(
                conn,
                account_id,
                folder_id,
                &name,
                baseline_done,
                &stored,
                &remote,
            )
        })
        .await?;
    report.messages_removed += removed;
    report.flags_changed += changed;
    Ok(())
}

/// Every UID in the selected folder with its flags. An answer listing fewer messages than the
/// folder holds is an error, since reconciling it would delete messages that still exist.
async fn scan(imap: &mut Imap, exists: u32) -> Result<HashMap<u32, Vec<String>>> {
    if exists == 0 {
        return Ok(HashMap::new());
    }
    let scan = imap.command("UID FETCH 1:* (UID FLAGS)").await?;
    let expunged = scan
        .iter()
        .filter(|response| matches!(response, Response::Expunge(_)))
        .count();
    let remote: HashMap<u32, Vec<String>> = scan
        .iter()
        .filter_map(|response| {
            let attributes = fetched(response)?;
            let uid = attributes.iter().find_map(|a| match a {
                AttributeValue::Uid(uid) => Some(*uid),
                _ => None,
            })?;
            Some((uid, flags(attributes)))
        })
        .collect();
    let expected = usize::try_from(exists)
        .unwrap_or(usize::MAX)
        .saturating_sub(expunged);
    if remote.len() < expected {
        return Err(Error::Protocol(format!(
            "the server listed {} of the {expected} messages in the folder",
            remote.len()
        )));
    }
    Ok(remote)
}

type Stored = HashMap<u32, (i64, Vec<String>)>;

fn open_folder(
    conn: &mut Connection,
    account_id: i64,
    folder_id: i64,
    name: &str,
    validity: u32,
) -> rusqlite::Result<(bool, Stored)> {
    let tx = store::write(conn)?;
    let (stored_validity, mut baseline_done): (Option<u32>, bool) = tx.query_row(
        "SELECT uid_validity, baseline_done FROM folders WHERE id = ?1",
        [folder_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if stored_validity.is_some_and(|stored| stored != validity) {
        tx.execute("DELETE FROM messages WHERE folder_id = ?1", [folder_id])?;
        baseline_done = false;
        store::insert_event(
            &tx,
            account_id,
            EventKind::FolderReset,
            &serde_json::json!({ "folder": name }),
        )?;
        tracing::warn!(account_id, folder = %name, old = stored_validity, new = validity, "UIDVALIDITY changed, folder reset");
    }
    tx.execute(
        "UPDATE folders SET uid_validity = ?2, baseline_done = ?3 WHERE id = ?1",
        params![folder_id, validity, baseline_done],
    )?;
    let stored = tx
        .prepare("SELECT uid, id, flags FROM messages WHERE folder_id = ?1")?
        .query_map([folder_id], |row| {
            let flags: String = row.get(2)?;
            Ok((
                row.get(0)?,
                (
                    row.get(1)?,
                    serde_json::from_str(&flags).unwrap_or_default(),
                ),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    tx.commit()?;
    Ok((baseline_done, stored))
}

fn insert_messages(
    conn: &mut Connection,
    account_id: i64,
    folder_id: i64,
    folder: &str,
    baseline_done: bool,
    headers: &[Header],
) -> rusqlite::Result<u32> {
    let tx = store::write(conn)?;
    let mut added = 0;
    for h in headers {
        let inserted = tx.execute(
            "INSERT INTO messages (folder_id, uid, flags, seen, received_at, size, message_id, subject, \
             from_json, to_json, cc_json, date, refs_json) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) ON CONFLICT (folder_id, uid) DO NOTHING",
            params![
                folder_id,
                h.uid,
                json(&h.flags),
                is_seen(&h.flags),
                h.received_at,
                h.size,
                h.message_id,
                h.subject,
                json(&h.from),
                json(&h.to),
                json(&h.cc),
                h.date,
                json(&h.references),
            ],
        )?;
        if inserted == 0 {
            continue;
        }
        added += 1;
        if baseline_done {
            let id = tx.last_insert_rowid();
            store::insert_event(
                &tx,
                account_id,
                EventKind::MessageAdded,
                &serde_json::json!({ "message_id": id, "folder": folder }),
            )?;
        }
    }
    tx.commit()?;
    Ok(added)
}

fn reconcile(
    conn: &mut Connection,
    account_id: i64,
    folder_id: i64,
    folder: &str,
    baseline_done: bool,
    stored: &Stored,
    remote: &HashMap<u32, Vec<String>>,
) -> rusqlite::Result<(u32, u32)> {
    let tx = store::write(conn)?;
    let (mut removed, mut changed) = (0, 0);
    for (uid, (id, old_flags)) in stored {
        match remote.get(uid) {
            None => {
                tx.execute("DELETE FROM messages WHERE id = ?1", [id])?;
                removed += 1;
                if baseline_done {
                    store::insert_event(
                        &tx,
                        account_id,
                        EventKind::MessageRemoved,
                        &serde_json::json!({ "message_id": id, "folder": folder }),
                    )?;
                }
            }
            Some(flags) if flags != old_flags => {
                tx.execute(
                    "UPDATE messages SET flags = ?2, seen = ?3 WHERE id = ?1",
                    params![id, json(flags), is_seen(flags)],
                )?;
                changed += 1;
                if baseline_done {
                    event_flags(&tx, account_id, *id, folder, flags)?;
                }
            }
            Some(_) => {}
        }
    }
    let now = Timestamp::now().0;
    tx.execute(
        "UPDATE folders SET synced_at = ?2, last_error = NULL, baseline_done = 1 WHERE id = ?1",
        params![folder_id, now],
    )?;
    if !baseline_done {
        let total: i64 = tx.query_row(
            "SELECT COUNT(*) FROM messages WHERE folder_id = ?1",
            [folder_id],
            |row| row.get(0),
        )?;
        store::insert_event(
            &tx,
            account_id,
            EventKind::FolderSynced,
            &serde_json::json!({ "folder": folder, "total": total }),
        )?;
    }
    tx.commit()?;
    Ok((removed, changed))
}

fn event_flags(
    tx: &Transaction<'_>,
    account_id: i64,
    id: i64,
    folder: &str,
    flags: &[String],
) -> rusqlite::Result<()> {
    store::insert_event(
        tx,
        account_id,
        EventKind::FlagsChanged,
        &serde_json::json!({ "message_id": id, "folder": folder, "flags": flags }),
    )
    .map(drop)
}

fn fetched<'a>(response: &'a Response<'_>) -> Option<&'a [AttributeValue<'a>]> {
    match response {
        Response::Fetch(_, attributes) => Some(attributes),
        _ => None,
    }
}

fn flags(attributes: &[AttributeValue<'_>]) -> Vec<String> {
    let mut flags: Vec<String> = attributes
        .iter()
        .find_map(|a| match a {
            AttributeValue::Flags(flags) => Some(flags),
            _ => None,
        })
        .into_iter()
        .flatten()
        // \Recent belongs to one session, so it would flap between passes.
        .filter(|flag| !flag.eq_ignore_ascii_case("\\Recent"))
        .map(ToString::to_string)
        .collect();
    flags.sort();
    flags
}

fn is_seen(flags: &[String]) -> bool {
    flags.iter().any(|flag| flag.eq_ignore_ascii_case("\\Seen"))
}

fn header(response: &Response<'_>) -> Option<Header> {
    let attributes = fetched(response)?;
    let mut uid = None;
    let mut raw = None;
    let mut internal_date = None;
    let mut size = 0;
    for attribute in attributes {
        match attribute {
            AttributeValue::Uid(n) => uid = Some(*n),
            AttributeValue::InternalDate(date) => internal_date = parse_internal_date(date),
            AttributeValue::Rfc822Size(n) => size = *n,
            AttributeValue::BodySection {
                data: Some(data), ..
            }
            | AttributeValue::Rfc822Header(Some(data)) => raw = Some(data.as_ref()),
            _ => {}
        }
    }
    let parsed = MessageParser::default()
        .parse_headers(raw?)
        .unwrap_or_default();
    let date = parsed.date().map(|d| d.to_timestamp());
    Some(Header {
        uid: uid?,
        flags: flags(attributes),
        received_at: internal_date.or(date).unwrap_or(0),
        size,
        message_id: parsed.message_id().map(str::to_owned),
        subject: parsed.subject().map(str::to_owned),
        from: addresses(parsed.from()),
        to: addresses(parsed.to()),
        cc: addresses(parsed.cc()),
        date,
        references: parsed
            .references()
            .map_or_else(Vec::new, |ids| ids.iter().map(str::to_owned).collect()),
    })
}

fn addresses(list: Option<AddressList<'_>>) -> Vec<Address> {
    list.iter()
        .flat_map(AddressList::mailboxes)
        .filter_map(|mailbox| {
            Some(Address {
                name: mailbox.name().map(str::to_owned),
                email: mailbox.address()?.to_owned(),
            })
        })
        .collect()
}

/// INTERNALDATE looks like `17-Jul-1996 02:44:25 -0700`; with spaces for the dashes it is an RFC 5322 date.
fn parse_internal_date(text: &str) -> Option<i64> {
    let (day, rest) = text.trim().split_once(' ')?;
    DateTime::parse_rfc822(&format!("{} {rest}", day.replace('-', " "))).map(|d| d.to_timestamp())
}

fn uid_set(uids: &[u32]) -> String {
    let mut set = String::new();
    let mut i = 0;
    while i < uids.len() {
        let start = uids[i];
        while i + 1 < uids.len() && uids[i + 1] == uids[i] + 1 {
            i += 1;
        }
        if !set.is_empty() {
            set.push(',');
        }
        set.push_str(&start.to_string());
        if uids[i] != start {
            set.push(':');
            set.push_str(&uids[i].to_string());
        }
        i += 1;
    }
    set
}

fn json<T: serde::Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).expect("plain data always serializes")
}

pub(crate) async fn folders(store: &Store, account_id: i64) -> Result<Vec<Folder>> {
    store
        .call(move |conn| {
            if store::account(conn, account_id)?.is_none() {
                return Ok(Err(Error::NotFound(format!("account {account_id}"))));
            }
            conn.prepare(
                "SELECT f.id, f.account_id, f.name, f.role, COUNT(m.id), COALESCE(SUM(m.seen = 0), 0), \
                 f.synced_at, f.last_error FROM folders f LEFT JOIN messages m ON m.folder_id = f.id \
                 WHERE f.account_id = ?1 GROUP BY f.id ORDER BY f.role IS NOT 'inbox', f.name",
            )?
            .query_map([account_id], |row| {
                Ok(Folder {
                    id: row.get(0)?,
                    account_id: row.get(1)?,
                    name: row.get(2)?,
                    role: row
                        .get::<_, Option<String>>(3)?
                        .map(|_| store::get_enum(row, 3))
                        .transpose()?,
                    total: row.get(4)?,
                    unread: row.get(5)?,
                    synced_at: row.get::<_, Option<i64>>(6)?.map(Timestamp),
                    last_error: row.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()
            .map(Ok)
        })
        .await?
}

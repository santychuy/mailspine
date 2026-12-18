use async_imap::imap_proto::{AttributeValue, Response, ResponseCode};
use mail_parser::{MessageParser, PartKind};
use rusqlite::{OptionalExtension, Row, params};

use crate::imap;
use crate::model::{
    Attachment, Error, Message, MessageQuery, MessageSummary, Page, ReadOptions, Result, Timestamp,
};
use crate::store::{self, Store};
use crate::sync::credentials;

const SUMMARY: &str = "m.id, f.account_id, f.name, m.uid, m.message_id, m.subject, m.from_json, \
     m.to_json, m.cc_json, m.date, m.received_at, m.size, m.seen, m.flags";
const FROM: &str = "FROM messages m JOIN folders f ON f.id = m.folder_id";

pub(crate) async fn messages(store: &Store, query: MessageQuery) -> Result<Page<MessageSummary>> {
    let limit = match query.limit {
        0 => 20,
        n => n.min(100),
    };
    let before = match &query.cursor {
        None => i64::MAX,
        Some(cursor) => cursor
            .parse::<u32>()
            .map(i64::from)
            .map_err(|_| Error::Invalid(format!("{cursor:?} is not a cursor from this listing")))?,
    };
    store
        .call(move |conn| {
            let account_id = query.account_id;
            if store::account(conn, account_id)?.is_none() {
                return Ok(Err(Error::NotFound(format!("account {account_id}"))));
            }
            let folder: Option<i64> = match &query.folder {
                Some(name) => conn
                    .query_row(
                        "SELECT id FROM folders WHERE account_id = ?1 AND name = ?2",
                        params![account_id, name],
                        |row| row.get(0),
                    )
                    .optional()?,
                None => conn
                    .query_row(
                        "SELECT id FROM folders WHERE account_id = ?1 AND role = 'inbox'",
                        [account_id],
                        |row| row.get(0),
                    )
                    .optional()?,
            };
            let Some(folder_id) = folder else {
                let name = query.folder.as_deref().unwrap_or("inbox");
                return Ok(Err(Error::NotFound(format!("folder {name:?}"))));
            };
            let mut items: Vec<MessageSummary> = conn
                .prepare(&format!(
                    "SELECT {SUMMARY} {FROM} WHERE m.folder_id = ?1 AND m.uid < ?2 ORDER BY m.uid DESC LIMIT ?3"
                ))?
                .query_map(params![folder_id, before, limit + 1], summary)?
                .collect::<rusqlite::Result<_>>()?;
            let more = items.len() > limit as usize;
            items.truncate(limit as usize);
            let next_cursor = more
                .then(|| items.last().map(|last| last.uid.to_string()))
                .flatten();
            Ok(Ok(Page { items, next_cursor }))
        })
        .await?
}

pub(crate) async fn message(store: &Store, id: i64, options: ReadOptions) -> Result<Message> {
    let (summary, raw, validity) = store
        .call(move |conn| {
            conn.query_row(
                &format!("SELECT {SUMMARY}, m.raw, f.uid_validity {FROM} WHERE m.id = ?1"),
                [id],
                |row| {
                    Ok((
                        summary(row)?,
                        row.get::<_, Option<Vec<u8>>>(14)?,
                        row.get::<_, Option<u32>>(15)?,
                    ))
                },
            )
            .optional()
        })
        .await?
        .ok_or_else(|| Error::NotFound(format!("message {id}")))?;
    // shortcut: raw messages are stored in the database, move them to files when size makes it matter
    let raw = if let Some(raw) = raw {
        raw
    } else {
        let raw = fetch_raw(store, &summary, validity).await?;
        let stored = raw.clone();
        store
            .call(move |conn| {
                conn.execute(
                    "UPDATE messages SET raw = ?2 WHERE id = ?1",
                    params![id, stored],
                )
            })
            .await?;
        raw
    };
    Ok(parse(summary, &raw, options))
}

async fn fetch_raw(
    store: &Store,
    summary: &MessageSummary,
    validity: Option<u32>,
) -> Result<Vec<u8>> {
    let (account, password) = credentials(store, summary.account_id).await?;
    let mut imap = imap::connect(&account.imap, &account.username, &password).await?;
    let examined = imap
        .command(&format!("EXAMINE {}", imap::quote_mailbox(&summary.folder)))
        .await?;
    let current = examined.iter().find_map(|response| match response {
        Response::Data { outcome, .. } => match outcome.code {
            Some(ResponseCode::UidValidity(validity)) => Some(validity),
            _ => None,
        },
        _ => None,
    });
    if current.is_none() || current != validity {
        imap.logout().await;
        return Err(Error::NotFound(format!(
            "message {}: its folder changed on the server, sync the account again",
            summary.id
        )));
    }
    let responses = imap
        .command(&format!("UID FETCH {} BODY.PEEK[]", summary.uid))
        .await?;
    imap.logout().await;
    let raw = responses.into_iter().find_map(|response| {
        let Response::Fetch(_, attributes) = response else {
            return None;
        };
        attributes
            .iter()
            .any(|a| matches!(a, AttributeValue::Uid(uid) if *uid == summary.uid))
            .then_some(())?;
        attributes.into_iter().find_map(|a| match a {
            AttributeValue::BodySection {
                section: None,
                data: Some(data),
                ..
            }
            | AttributeValue::Rfc822(Some(data)) => Some(data.into_owned()),
            _ => None,
        })
    });
    let raw = raw.ok_or_else(|| {
        Error::NotFound(format!("message {} is no longer on the server", summary.id))
    })?;
    tracing::debug!(
        account_id = summary.account_id,
        message_id = summary.id,
        bytes = raw.len(),
        "message fetched"
    );
    Ok(raw)
}

fn parse(summary: MessageSummary, raw: &[u8], options: ReadOptions) -> Message {
    let parsed = MessageParser::default().parse(raw).unwrap_or_default();
    // mail-parser converts between text and HTML to fill a missing body, so check each part's real kind.
    let text = parsed
        .text_body()
        .find(|part| matches!(part.kind(), PartKind::Text))
        .and_then(|part| part.text())
        .or_else(|| parsed.text_bodies().next())
        .map(std::borrow::Cow::into_owned);
    let html = parsed
        .html_body()
        .find(|part| options.html && matches!(part.kind(), PartKind::Html))
        .and_then(|part| part.text())
        .map(std::borrow::Cow::into_owned);
    let mut truncated = false;
    let mut cut = |body: String| match body
        .char_indices()
        .nth(options.max_chars.min(ReadOptions::MAX_CHARS))
    {
        Some((end, _)) => {
            truncated = true;
            body[..end].to_owned()
        }
        None => body,
    };
    let text = text.map(&mut cut);
    let html = html.map(&mut cut);
    Message {
        in_reply_to: parsed
            .in_reply_to()
            .and_then(|ids| ids.first())
            .map(str::to_owned),
        references: parsed
            .references()
            .map_or_else(Vec::new, |ids| ids.iter().map(str::to_owned).collect()),
        attachments: parsed
            .attachments()
            .map(|part| Attachment {
                name: part.attachment_name().map(str::to_owned),
                content_type: part.content_type().map_or_else(
                    || "application/octet-stream".to_owned(),
                    |ct| format!("{}/{}", ct.ctype(), ct.subtype().unwrap_or("octet-stream")),
                ),
                size: part.decoded().len(),
            })
            .collect(),
        summary,
        text,
        html,
        truncated,
    }
}

fn summary(row: &Row<'_>) -> rusqlite::Result<MessageSummary> {
    Ok(MessageSummary {
        id: row.get(0)?,
        account_id: row.get(1)?,
        folder: row.get(2)?,
        uid: row.get(3)?,
        message_id: row.get(4)?,
        subject: row.get(5)?,
        from: json(row, 6)?,
        to: json(row, 7)?,
        cc: json(row, 8)?,
        date: row.get::<_, Option<i64>>(9)?.map(Timestamp),
        received_at: Timestamp(row.get(10)?),
        size: row.get(11)?,
        seen: row.get(12)?,
        flags: json(row, 13)?,
    })
}

fn json<T: serde::de::DeserializeOwned>(row: &Row<'_>, idx: usize) -> rusqlite::Result<T> {
    let text: String = row.get(idx)?;
    serde_json::from_str(&text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

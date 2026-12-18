use rusqlite::{OptionalExtension, Row, params};

use crate::model::{Error, MessageQuery, MessageSummary, Page, Result, Timestamp};
use crate::store::{self, Store};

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

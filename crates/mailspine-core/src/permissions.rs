use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;

use crate::model::{Error, EventKind, Permission, Result};
use crate::store::{self, Store};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Send,
}

/// Proof that an action passed the permission check: only this module can make one.
pub(crate) struct Permit(());

pub(crate) enum Decision {
    Allow(Permit),
    Hold,
    Deny,
}

fn decide(level: Permission, action: Action) -> Decision {
    match (level, action) {
        (Permission::Full, Action::Send) => Decision::Allow(Permit(())),
        (Permission::Approval, Action::Send) => Decision::Hold,
        (Permission::ReadOnly, Action::Send) => Decision::Deny,
    }
}

/// The account's level and its decision for `action`, read inside the caller's write transaction
/// so a level change cannot race the action. An action the owner already approved is not held.
pub(crate) fn check(
    tx: &Transaction<'_>,
    account_id: i64,
    action: Action,
    approved: bool,
) -> rusqlite::Result<(Permission, Decision)> {
    let level: Permission = tx.query_row(
        "SELECT permission FROM accounts WHERE id = ?1",
        [account_id],
        |row| store::get_enum(row, 0),
    )?;
    let decision = match decide(level, action) {
        Decision::Hold if approved => Decision::Allow(Permit(())),
        decision => decision,
    };
    Ok((level, decision))
}

pub(crate) fn refusal(account_id: i64, level: Permission, action: Action) -> String {
    let doing = match action {
        Action::Send => "sending",
    };
    format!(
        "{doing} from account {account_id} is not allowed: its permission is {}",
        store::to_text(level)
    )
}

/// Records an `action_denied` event and returns the error for the caller, who commits `tx`.
pub(crate) fn deny(
    tx: &Transaction<'_>,
    account_id: i64,
    level: Permission,
    action: Action,
) -> rusqlite::Result<Error> {
    store::insert_event(
        tx,
        account_id,
        EventKind::ActionDenied,
        &serde_json::json!({ "action": action, "permission": level }),
    )?;
    tracing::warn!(account_id, action = %store::to_text(action), permission = %store::to_text(level), "action denied");
    Ok(Error::Denied(refusal(account_id, level, action)))
}

pub(crate) async fn set(store: &Store, account_id: i64, level: Permission) -> Result<()> {
    store
        .call(move |conn| {
            let tx = store::write(conn)?;
            let Some(old) = tx
                .query_row(
                    "SELECT permission FROM accounts WHERE id = ?1",
                    [account_id],
                    |row| store::get_enum::<Permission>(row, 0),
                )
                .optional()?
            else {
                return Ok(Err(Error::NotFound(format!("account {account_id}"))));
            };
            if old != level {
                tx.execute(
                    "UPDATE accounts SET permission = ?2 WHERE id = ?1",
                    params![account_id, store::to_text(level)],
                )?;
                store::insert_event(
                    &tx,
                    account_id,
                    EventKind::PermissionChanged,
                    &serde_json::json!({ "from": old, "to": level }),
                )?;
                tx.commit()?;
                tracing::info!(account_id, from = %store::to_text(old), to = %store::to_text(level), "permission changed");
            }
            Ok(Ok(()))
        })
        .await?
}

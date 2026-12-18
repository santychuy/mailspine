use std::collections::HashMap;
use std::time::Duration;

use async_imap::imap_proto::Response;
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::model::{Account, AccountState, Result};
use crate::store::Store;
use crate::{Engine, imap, sync};

// shortcut: every folder is rescanned on this interval and accounts sync one after another,
// give each account its own task when one slow server delays the rest
const POLL: Duration = Duration::from_mins(2);
const IDLE: Duration = Duration::from_mins(9);
const MAX_BACKOFF: Duration = Duration::from_mins(30);

pub(crate) async fn run(engine: &Engine, shutdown: impl Future<Output = ()> + Send) -> Result<()> {
    tracing::info!(poll_secs = POLL.as_secs(), "service started");
    tokio::select! {
        () = shutdown => {
            tracing::info!("service stopped");
            Ok(())
        }
        result = serve(engine) => result,
    }
}

async fn serve(engine: &Engine) -> Result<()> {
    // A failing account is retried at a doubling interval: a server that rejects a login by
    // disconnecting looks like a network error, and endless retries can lock the mailbox.
    let mut backoff: HashMap<i64, (Instant, Duration)> = HashMap::new();
    loop {
        for account in active(engine, &backoff).await? {
            match engine.sync(account.id).await {
                Ok(_) => {
                    backoff.remove(&account.id);
                }
                Err(error) => {
                    let wait = backoff
                        .get(&account.id)
                        .map_or(POLL, |(_, wait)| (*wait * 2).min(MAX_BACKOFF));
                    backoff.insert(account.id, (Instant::now() + wait, wait));
                    tracing::warn!(account_id = account.id, %error, retry_secs = wait.as_secs(), "sync failed");
                }
            }
        }
        match engine.deliver_queued().await {
            Ok(0) => {}
            Ok(attempted) => tracing::info!(attempted, "queued sends attempted"),
            Err(error) => tracing::warn!(%error, "queued sends could not be attempted"),
        }
        let watched: Vec<Account> = active(engine, &backoff)
            .await?
            .into_iter()
            .filter(|account| !backoff.contains_key(&account.id))
            .collect();
        wait_for_mail(&engine.store, &watched).await;
    }
}

/// Accounts due for a sync. An account with rejected credentials is left alone until its owner
/// syncs it by hand: retrying a bad password can lock the mailbox.
async fn active(
    engine: &Engine,
    backoff: &HashMap<i64, (Instant, Duration)>,
) -> Result<Vec<Account>> {
    let now = Instant::now();
    Ok(engine
        .accounts()
        .await?
        .into_iter()
        .filter(|account| account.state != AccountState::AuthFailed)
        .filter(|account| backoff.get(&account.id).is_none_or(|(due, _)| *due <= now))
        .collect())
}

async fn wait_for_mail(store: &Store, accounts: &[Account]) {
    let mut watchers = JoinSet::new();
    for account in accounts {
        let (store, account_id) = (store.clone(), account.id);
        watchers.spawn(async move { (account_id, watch_inbox(&store, account_id).await) });
    }
    let changed = async {
        while let Some(joined) = watchers.join_next().await {
            match joined {
                Ok((account_id, Ok(()))) => {
                    tracing::debug!(account_id, "inbox changed");
                    return;
                }
                Ok((account_id, Err(error))) => {
                    tracing::debug!(account_id, %error, "inbox watch ended");
                }
                Err(error) => tracing::warn!(%error, "inbox watch failed"),
            }
        }
        std::future::pending::<()>().await;
    };
    tokio::select! {
        () = changed => {}
        () = tokio::time::sleep(POLL) => {}
    }
}

async fn watch_inbox(store: &Store, account_id: i64) -> Result<()> {
    let (account, password) = sync::credentials(store, account_id).await?;
    let mut imap = imap::connect(&account.imap, &account.username, &password).await?;
    imap.command(&format!("EXAMINE {}", imap::quote_mailbox("INBOX")))
        .await?;
    loop {
        let pushed = imap.idle(IDLE).await?;
        // Dovecot sends "* OK Still here" every two minutes, which is not a change.
        if pushed
            .iter()
            .any(|response| !matches!(response, Response::Data { .. } | Response::Done { .. }))
        {
            imap.logout().await;
            return Ok(());
        }
    }
}

use mailspine_core::Engine;
use mailspine_core::model::{Error, EventKind, NewMessage, Permission, SendStatus};
use serde_json::{Value, json};

use crate::send::{accepts, engine_with_account, to_bob};

async fn data_of(engine: &Engine, kind: EventKind) -> Vec<Value> {
    engine
        .events(0, 100)
        .await
        .expect("events")
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.data)
        .collect()
}

#[tokio::test]
async fn a_read_only_account_refuses_a_send_and_never_contacts_the_server() {
    let (engine, account_id, fake, _dir) = engine_with_account(Permission::ReadOnly, vec![]).await;

    let refused = engine.submit(to_bob(account_id)).await;
    let attempted = engine.deliver_queued().await.expect("deliver queued");

    fake.finish().await;
    assert!(
        matches!(&refused, Err(Error::Denied(detail)) if detail.contains("read_only")),
        "{refused:?}"
    );
    assert_eq!(attempted, 0);
    assert_eq!(engine.sends(account_id, 10).await.expect("sends"), vec![]);
    assert_eq!(
        data_of(&engine, EventKind::ActionDenied).await,
        [json!({ "action": "send", "permission": "read_only" })]
    );
}

#[tokio::test]
async fn an_approval_send_waits_for_the_owner_and_only_the_approved_message_goes_out() {
    let (engine, account_id, fake, _dir) =
        engine_with_account(Permission::Approval, vec![accepts(1)]).await;

    let held = engine.submit(to_bob(account_id)).await.expect("submit");
    let still_held = engine.deliver(held.id).await.expect("deliver");
    assert_eq!(
        still_held.status,
        SendStatus::PendingApproval,
        "{still_held:?}"
    );
    let unwanted = NewMessage {
        subject: "Not this one".into(),
        ..to_bob(account_id)
    };
    let unwanted = engine.submit(unwanted).await.expect("submit");
    let rejected = engine.reject_send(unwanted.id).await.expect("reject");
    let retried = engine.retry_send(unwanted.id, true).await;
    let approved = engine.approve_send(held.id).await.expect("approve");
    let attempted = engine.deliver_queued().await.expect("deliver queued");

    let captured = fake.finish().await;
    assert_eq!(held.status, SendStatus::PendingApproval);
    assert_eq!(approved.status, SendStatus::Queued);
    assert!(approved.approved_at.is_some());
    assert_eq!(attempted, 1);
    let sent = engine.send(held.id).await.expect("send");
    assert_eq!(sent.status, SendStatus::Sent, "{:?}", sent.error);
    assert_eq!(rejected.status, SendStatus::Rejected);
    assert!(matches!(retried, Err(Error::Invalid(_))), "{retried:?}");
    assert_eq!(
        engine.send(unwanted.id).await.expect("send").status,
        SendStatus::Rejected
    );
    let [data] = &captured.blocks[..] else {
        panic!(
            "expected one message transmitted, got {}",
            captured.blocks.len()
        );
    };
    let data = String::from_utf8_lossy(data);
    assert!(
        data.contains(&format!("Message-ID: <{}>", held.message_id))
            && data.contains("Subject: Quarterly report"),
        "{data}"
    );
}

#[tokio::test]
async fn tightening_the_permission_stops_sends_already_queued() {
    let (engine, account_id, fake, _dir) = engine_with_account(Permission::Full, vec![]).await;
    let first = engine.submit(to_bob(account_id)).await.expect("submit");
    let second = engine.submit(to_bob(account_id)).await.expect("submit");
    assert_eq!(first.status, SendStatus::Queued);

    engine
        .set_permission(account_id, Permission::ReadOnly)
        .await
        .expect("read-only");
    let blocked = engine.deliver(first.id).await.expect("deliver");
    let account = engine
        .set_permission(account_id, Permission::Approval)
        .await
        .expect("approval");
    engine
        .set_permission(account_id, Permission::Approval)
        .await
        .expect("approval again");
    let held = engine.deliver(second.id).await.expect("deliver");
    engine
        .set_permission(account_id, Permission::ReadOnly)
        .await
        .expect("read-only");
    let approved = engine.approve_send(second.id).await;
    engine
        .set_permission(account_id, Permission::Full)
        .await
        .expect("full");
    let attempted = engine.deliver_queued().await.expect("deliver queued");

    fake.finish().await;
    assert_eq!(blocked.status, SendStatus::Failed);
    let error = blocked.error.unwrap_or_default();
    assert!(error.contains("read_only"), "{error}");
    assert_eq!(held.status, SendStatus::PendingApproval);
    assert!(matches!(approved, Err(Error::Denied(_))), "{approved:?}");
    assert_eq!(attempted, 0, "loosening the permission releases nothing");
    assert_eq!(account.permission, Permission::Approval);
    let level = |from: &str, to: &str| json!({ "from": from, "to": to });
    assert_eq!(
        data_of(&engine, EventKind::PermissionChanged).await,
        [
            level("full", "read_only"),
            level("read_only", "approval"),
            level("approval", "read_only"),
            level("read_only", "full"),
        ]
    );
}

use mailspine_core::Engine;
use mailspine_core::model::{
    Error, EventKind, NewAccount, NewMessage, Permission, Security, SendJob, SendStatus, SentCopy,
    Server,
};

use crate::fake::{Captured, Fake, Script};
use crate::temp::TempDir;

fn login() -> Script {
    Script::new()
        .send("220 fake ESMTP")
        .expect("EHLO", &["250-fake", "250 AUTH PLAIN LOGIN"])
        .expect("AUTH PLAIN", &["235 2.7.0 accepted"])
}

fn add_account_scripts() -> Vec<Script> {
    vec![
        Script::new()
            .send("* OK ready")
            .expect("LOGIN", &["{tag} OK logged in"])
            .expect("LOGOUT", &["* BYE bye", "{tag} OK done"]),
        login().expect("QUIT", &["221 bye"]),
    ]
}

pub fn accepts(recipients: usize) -> Script {
    let mut script = login().expect("MAIL FROM:<ana@example.com>", &["250 ok"]);
    for _ in 0..recipients {
        script = script.expect("RCPT TO:", &["250 ok"]);
    }
    script
        .expect("DATA", &["354 go ahead"])
        .data()
        .send("250 2.0.0 queued as 1")
        .expect("QUIT", &["221 bye"])
}

/// An engine with one account whose servers are a fake that then plays `deliveries`.
pub async fn engine_with_account(
    permission: Permission,
    deliveries: Vec<Script>,
) -> (Engine, i64, Fake, TempDir) {
    let mut scripts = add_account_scripts();
    scripts.extend(deliveries);
    let fake = Fake::start(scripts).await;
    let server = Server {
        host: "127.0.0.1".into(),
        port: fake.addr().port(),
        security: Security::None,
    };
    let dir = TempDir::new();
    let engine = Engine::open(dir.path()).await.expect("open");
    let account = engine
        .add_account(NewAccount {
            email: "ana@example.com".into(),
            name: Some("Ana".into()),
            username: "ana".into(),
            password: "s3cret-pass".into(),
            imap: server.clone(),
            smtp: server,
            permission,
        })
        .await
        .expect("add account");
    (engine, account.id, fake, dir)
}

pub fn to_bob(account_id: i64) -> NewMessage {
    NewMessage {
        account_id,
        to: vec!["bob@example.com".into()],
        subject: "Quarterly report".into(),
        text: "The numbers are in.".into(),
        ..NewMessage::default()
    }
}

async fn submit_and_deliver(engine: &Engine, message: NewMessage) -> SendJob {
    let job = engine.submit(message).await.expect("submit");
    assert_eq!(job.status, SendStatus::Queued);
    engine.deliver(job.id).await.expect("deliver")
}

fn sent_commands(captured: &Captured) -> Vec<&str> {
    captured.lines.iter().map(String::as_str).collect()
}

#[tokio::test]
async fn an_accepted_message_is_sent_once_with_its_headers_and_a_bcc_only_in_the_envelope() {
    let (engine, account_id, fake, _dir) =
        engine_with_account(Permission::Full, vec![accepts(3)]).await;
    let message = NewMessage {
        cc: vec!["carol@example.com".into()],
        bcc: vec!["dave@example.com".into()],
        idempotency_key: Some("report-1".into()),
        ..to_bob(account_id)
    };

    let job = submit_and_deliver(&engine, message.clone()).await;
    let again = engine.submit(message).await.expect("submit again");

    let captured = fake.finish().await;
    assert_eq!(job.status, SendStatus::Sent, "{:?}", job.error);
    assert_eq!(job.sent_copy, SentCopy::Skipped);
    assert_eq!(again, job, "the same idempotency key returns the first job");
    assert_eq!(
        engine.sends(account_id, 10).await.expect("sends"),
        vec![job.clone()]
    );
    for rcpt in ["bob@example.com", "carol@example.com", "dave@example.com"] {
        assert!(
            sent_commands(&captured).contains(&format!("RCPT TO:<{rcpt}>").as_str()),
            "no RCPT for {rcpt}: {:?}",
            captured.lines
        );
    }
    let data = String::from_utf8(captured.blocks[0].clone()).expect("ascii message");
    for header in [
        "From: \"Ana\" <ana@example.com>",
        "To: <bob@example.com>",
        "Cc: <carol@example.com>",
        "Subject: Quarterly report",
        &format!("Message-ID: <{}>", job.message_id),
    ] {
        assert!(data.contains(header), "missing {header:?} in:\n{data}");
    }
    assert!(
        job.message_id.ends_with("@example.com"),
        "{}",
        job.message_id
    );
    assert!(
        !data.to_ascii_lowercase().contains("\nbcc:"),
        "Bcc leaked:\n{data}"
    );
    assert!(
        !data.contains("dave@example.com"),
        "Bcc recipient leaked:\n{data}"
    );
    let statuses: Vec<_> = engine
        .events(0, 100)
        .await
        .expect("events")
        .into_iter()
        .filter(|e| e.kind == EventKind::SendUpdated)
        .map(|e| e.data["status"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(statuses, ["queued", "sending", "sent"]);
}

#[tokio::test]
async fn a_rejected_recipient_fails_the_send_before_data_and_a_retry_can_succeed() {
    let rejects = login()
        .expect("MAIL FROM", &["250 ok"])
        .expect("RCPT TO:<bob@example.com>", &["250 ok"])
        .expect("RCPT TO:<nobody@example.com>", &["550 5.1.1 no such user"])
        .expect("QUIT", &["221 bye"]);
    let (engine, account_id, fake, _dir) =
        engine_with_account(Permission::Full, vec![rejects, accepts(2)]).await;
    let message = NewMessage {
        cc: vec!["nobody@example.com".into()],
        ..to_bob(account_id)
    };

    let failed = submit_and_deliver(&engine, message).await;
    let retried = engine.retry_send(failed.id, false).await.expect("retry");

    let captured = fake.finish().await;
    assert_eq!(failed.status, SendStatus::Failed);
    let error = failed.error.unwrap_or_default();
    assert!(
        error.contains("nobody@example.com") && error.contains("no such user"),
        "{error}"
    );
    assert!(!error.contains("bob@example.com"), "{error}");
    assert_eq!(
        sent_commands(&captured)
            .iter()
            .filter(|line| line.eq_ignore_ascii_case("DATA"))
            .count(),
        1,
        "only the retry may send DATA: {:?}",
        captured.lines
    );
    assert_eq!(retried.status, SendStatus::Sent, "{:?}", retried.error);
    assert_eq!(retried.attempts, 2);
}

#[tokio::test]
async fn a_connection_lost_after_the_message_is_unknown_and_is_resent_only_on_request() {
    let drops = login()
        .expect("MAIL FROM", &["250 ok"])
        .expect("RCPT TO", &["250 ok"])
        .expect("DATA", &["354 go ahead"])
        .data()
        .close();
    let (engine, account_id, fake, _dir) =
        engine_with_account(Permission::Full, vec![drops, accepts(1)]).await;

    let unknown = submit_and_deliver(&engine, to_bob(account_id)).await;
    let refused = engine.retry_send(unknown.id, false).await;
    let still = engine.send(unknown.id).await.expect("send");
    let resent = engine.retry_send(unknown.id, true).await.expect("resend");

    fake.finish().await;
    assert_eq!(unknown.status, SendStatus::Unknown, "{:?}", unknown.error);
    assert!(
        matches!(&refused, Err(Error::Invalid(detail)) if detail.contains("may already have been delivered")),
        "{refused:?}"
    );
    assert_eq!(still.status, SendStatus::Unknown);
    assert_eq!(engine.deliver_queued().await.expect("deliver queued"), 0);
    assert_eq!(resent.status, SendStatus::Sent, "{:?}", resent.error);
}

#[tokio::test]
async fn a_reply_threads_to_its_parent_and_a_copy_is_saved_to_the_sent_folder() {
    use crate::sync::{examine, header_fetch, inbox_query, login as imap_login, setup};
    const PARENT: &str = "Message-ID: <parent@example.com>\r\nFrom: bob@example.com\r\n\
Subject: Plan\r\nReferences: <root@example.com>\r\n\r\n";
    let logout = |script: Script| script.expect("LOGOUT", &["* BYE", "{tag} OK"]);
    let synced = imap_login().expect(
        "LIST",
        &[
            r#"* LIST () "/" INBOX"#,
            r#"* LIST (\Sent) "/" "Sent Items""#,
            "{tag} OK",
        ],
    );
    let synced = examine(synced, "\"INBOX\"", 7, 1)
        .expect(
            "UID FETCH 1:* (UID FLAGS)",
            &["* 1 FETCH (UID 1 FLAGS ())", "{tag} OK"],
        )
        .expect(
            "UID FETCH 1 (",
            &[&header_fetch(1, 1, "", PARENT), "{tag} OK"],
        );
    let saved = imap_login()
        .expect("APPEND \"Sent Items\" (\\Seen) {", &["+ go ahead"])
        .literal()
        .expect("", &["{tag} OK [APPENDUID 7 1] saved"]);
    let s = setup(vec![
        logout(examine(synced, "\"Sent Items\"", 7, 0)),
        accepts(1),
        logout(saved),
    ])
    .await;
    s.engine.sync(s.account_id).await.expect("sync");
    let parent = s
        .engine
        .messages(inbox_query(s.account_id, 0, None))
        .await
        .expect("messages")
        .items
        .remove(0);

    let job = submit_and_deliver(
        &s.engine,
        NewMessage {
            reply_to_message: Some(parent.id),
            ..to_bob(s.account_id)
        },
    )
    .await;

    let captured = s.fake.finish().await;
    assert_eq!(job.status, SendStatus::Sent, "{:?}", job.error);
    assert_eq!(job.sent_copy, SentCopy::Saved);
    let [sent, copy] = &captured.blocks[..] else {
        panic!(
            "expected the SMTP data and the appended copy, got {} blocks",
            captured.blocks.len()
        );
    };
    let sent = String::from_utf8_lossy(sent);
    assert!(sent.contains("In-Reply-To: <parent@example.com>"), "{sent}");
    assert!(
        sent.contains("References: <root@example.com> <parent@example.com>"),
        "{sent}"
    );
    assert_eq!(String::from_utf8_lossy(copy).trim_end(), sent.trim_end());
}

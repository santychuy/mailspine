use mailspine_core::Engine;
use mailspine_core::model::{
    AccountState, Error, EventKind, FolderRole, MessageQuery, NewAccount, Permission, Security,
    Server, SyncReport,
};

use crate::fake::{Fake, Script};
use crate::temp::TempDir;

pub struct Setup {
    pub fake: Fake,
    pub engine: Engine,
    pub account_id: i64,
    _dir: TempDir,
}

/// An engine with one account on the fake; `passes` are the scripts that follow adding it.
pub async fn setup(passes: Vec<Script>) -> Setup {
    let mut scripts = vec![
        login().expect("LOGOUT", &["* BYE", "{tag} OK"]),
        Script::new()
            .send("220 fake ESMTP")
            .expect("EHLO", &["250-fake", "250 AUTH PLAIN"])
            .expect("AUTH PLAIN", &["235 ok"])
            .expect("QUIT", &["221 bye"]),
    ];
    scripts.extend(passes);
    let fake = Fake::start(scripts).await;
    let dir = TempDir::new();
    let engine = Engine::open(dir.path()).await.expect("open");
    let server = Server {
        host: "127.0.0.1".into(),
        port: fake.addr().port(),
        security: Security::None,
    };
    let account = engine
        .add_account(NewAccount {
            email: "ana@example.com".into(),
            name: None,
            username: "ana".into(),
            password: "pw".into(),
            imap: server.clone(),
            smtp: server,
            permission: Permission::Full,
        })
        .await
        .expect("add account");
    Setup {
        fake,
        engine,
        account_id: account.id,
        _dir: dir,
    }
}

pub fn login() -> Script {
    Script::new()
        .send("* OK ready")
        .expect("LOGIN", &["{tag} OK logged in"])
}

pub fn examine(script: Script, folder: &str, validity: u32, exists: u32) -> Script {
    script.expect(
        &format!("EXAMINE {folder}"),
        &[
            &format!("* {exists} EXISTS"),
            &format!("* OK [UIDVALIDITY {validity}] ok"),
            "{tag} OK [READ-ONLY] done",
        ],
    )
}

/// One `* n FETCH` line with the header block as a literal.
pub fn header_fetch(seq: u32, uid: u32, flags: &str, header: &str) -> String {
    format!(
        "* {seq} FETCH (UID {uid} FLAGS ({flags}) INTERNALDATE \"17-Jul-2026 02:44:25 -0700\" RFC822.SIZE 900 BODY[HEADER] {{{}}}\r\n{header})",
        header.len()
    )
}

pub fn simple_header(n: u32) -> String {
    format!("Message-ID: <m{n}@example.com>\r\nFrom: a@example.com\r\nSubject: message {n}\r\n\r\n")
}

pub fn inbox_query(account_id: i64, limit: u32, cursor: Option<String>) -> MessageQuery {
    MessageQuery {
        account_id,
        folder: None,
        limit,
        cursor,
    }
}

const ENCODED: &str = "Message-ID: <first@example.com>\r\n\
From: =?UTF-8?Q?Ana_P=C3=A9rez?= <ana@example.com>\r\n\
To: Bob <bob@example.com>, carl@example.com\r\n\
Subject: =?UTF-8?B?SW5mb3JtZSB0cmltZXN0cmFsIOKckw==?=\r\n\
Date: Thu, 16 Jul 2026 10:00:00 +0000\r\n\
References: <root@example.com> <parent@example.com>\r\n\r\n";

fn counts(r: &SyncReport) -> [u32; 5] {
    [
        r.folders_synced,
        r.folders_failed,
        r.messages_added,
        r.messages_removed,
        r.flags_changed,
    ]
}

fn kinds(events: &[mailspine_core::model::Event]) -> Vec<(EventKind, serde_json::Value)> {
    events.iter().map(|e| (e.kind, e.data.clone())).collect()
}

fn two_passes_over_a_changing_inbox() -> Vec<Script> {
    const CAFE: &str = "\"Caf&AOk- \\\"Bin\\\"\"";
    let rest = |inbox: Script, folders: &[&str]| {
        folders
            .iter()
            .fold(inbox, |script, folder| examine(script, folder, 7, 0))
            .expect("LOGOUT", &["* BYE", "{tag} OK"])
    };
    let first = login().expect(
        "LIST",
        &[
            r#"* LIST (\HasNoChildren) "/" INBOX"#,
            r#"* LIST (\HasNoChildren) "/" "Sent Items""#,
            r#"* LIST (\HasNoChildren \Trash) "/" "Caf&AOk- \"Bin\"""#,
            r#"* LIST (\Noselect \HasChildren) "/" "[Gmail]""#,
            "{tag} OK done",
        ],
    );
    let first = rest(
        examine(first, "\"INBOX\"", 7, 2)
            .expect(
                "UID FETCH 1:* (UID FLAGS)",
                &[
                    "* 1 FETCH (UID 1 FLAGS ())",
                    "* 2 FETCH (UID 2 FLAGS (\\Seen))",
                    "{tag} OK",
                ],
            )
            .expect(
                "UID FETCH 1:2 (UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER])",
                &[
                    &header_fetch(1, 1, "", ENCODED),
                    &header_fetch(2, 2, "\\Seen", &simple_header(2)),
                    "{tag} OK",
                ],
            ),
        &[CAFE, "\"Sent Items\""],
    );
    let second = login().expect(
        "LIST",
        &[
            r#"* LIST () "/" INBOX"#,
            r#"* LIST (\Trash) "/" "Caf&AOk- \"Bin\"""#,
            "{tag} OK",
        ],
    );
    let second = rest(
        examine(second, "\"INBOX\"", 7, 2)
            .expect(
                "UID FETCH 1:* (UID FLAGS)",
                &[
                    "* 1 FETCH (UID 1 FLAGS (\\Seen \\Recent))",
                    "* 2 FETCH (UID 3 FLAGS (\\Recent))",
                    "{tag} OK",
                ],
            )
            .expect(
                "UID FETCH 3 (",
                &[
                    &header_fetch(2, 3, "\\Recent", &simple_header(3)),
                    "{tag} OK",
                ],
            ),
        &[CAFE],
    );

    vec![first, second]
}

#[tokio::test]
async fn first_sync_stores_everything_quietly_and_later_syncs_report_each_change() {
    let s = setup(two_passes_over_a_changing_inbox()).await;
    let first_report = s.engine.sync(s.account_id).await.expect("first sync");
    let after_first = s.engine.events(0, 100).await.expect("events");
    let folders = s.engine.folders(s.account_id).await.expect("folders");
    let listed = s
        .engine
        .messages(inbox_query(s.account_id, 0, None))
        .await
        .expect("messages");
    let second_report = s.engine.sync(s.account_id).await.expect("second sync");
    let after_second = s
        .engine
        .events(after_first.last().map_or(0, |e| e.id), 100)
        .await
        .expect("events");
    let account = s.engine.account(s.account_id).await.expect("account");
    s.fake.finish().await;

    assert_eq!(counts(&first_report), [3, 0, 2, 0, 0]);
    let shape: Vec<_> = folders
        .iter()
        .map(|f| {
            (
                f.name.as_str(),
                f.role,
                f.total,
                f.unread,
                f.synced_at.is_some(),
                f.last_error.clone(),
            )
        })
        .collect();
    assert_eq!(
        shape,
        [
            ("INBOX", Some(FolderRole::Inbox), 2, 1, true, None),
            ("Café \"Bin\"", Some(FolderRole::Trash), 0, 0, true, None),
            ("Sent Items", Some(FolderRole::Sent), 0, 0, true, None),
        ]
    );
    let synced: Vec<_> = kinds(&after_first)
        .into_iter()
        .filter(|(kind, _)| *kind != EventKind::AccountState)
        .collect();
    let synced_event = |folder: &str, total: u32| {
        (
            EventKind::FolderSynced,
            serde_json::json!({ "folder": folder, "total": total }),
        )
    };
    assert_eq!(
        synced,
        [
            synced_event("INBOX", 2),
            synced_event("Café \"Bin\"", 0),
            synced_event("Sent Items", 0)
        ]
    );

    let decoded = listed
        .items
        .iter()
        .find(|m| m.uid == 1)
        .expect("uid 1 listed");
    assert_eq!(decoded.subject.as_deref(), Some("Informe trimestral ✓"));
    assert_eq!(decoded.from[0].name.as_deref(), Some("Ana Pérez"));
    assert_eq!(
        decoded
            .to
            .iter()
            .map(|a| a.email.as_str())
            .collect::<Vec<_>>(),
        ["bob@example.com", "carl@example.com"]
    );
    assert_eq!(decoded.message_id.as_deref(), Some("first@example.com"));
    assert!(decoded.date.is_some() && !decoded.seen);

    assert_eq!(counts(&second_report), [2, 0, 1, 1, 1]);
    let mut changes: Vec<_> = kinds(&after_second)
        .into_iter()
        .map(|(kind, data)| (kind, serde_json::json!([data["folder"], data["flags"]])))
        .collect();
    changes.sort_by_key(|(kind, _)| format!("{kind:?}"));
    assert_eq!(
        changes,
        [
            (
                EventKind::FlagsChanged,
                serde_json::json!(["INBOX", ["\\Seen"]])
            ),
            (
                EventKind::FolderRemoved,
                serde_json::json!(["Sent Items", null])
            ),
            (EventKind::MessageAdded, serde_json::json!(["INBOX", null])),
            (
                EventKind::MessageRemoved,
                serde_json::json!(["INBOX", null])
            ),
        ]
    );
    assert_eq!(account.state, AccountState::Ok);
    assert!(account.synced_at.is_some());
}

#[tokio::test]
async fn a_scan_cut_short_deletes_nothing_and_marks_the_folder_and_account() {
    let list = |s: Script| {
        s.expect(
            "LIST",
            &[
                r#"* LIST () "/" INBOX"#,
                r#"* LIST () "/" Archive"#,
                "{tag} OK",
            ],
        )
    };
    let first = examine(list(login()), "\"INBOX\"", 1, 2)
        .expect(
            "UID FETCH 1:*",
            &[
                "* 1 FETCH (UID 1 FLAGS ())",
                "* 2 FETCH (UID 2 FLAGS ())",
                "{tag} OK",
            ],
        )
        .expect(
            "UID FETCH 1:2 (",
            &[
                &header_fetch(1, 1, "", &simple_header(1)),
                &header_fetch(2, 2, "", &simple_header(2)),
                "{tag} OK",
            ],
        );
    let first = examine(first, "\"Archive\"", 1, 0).expect("LOGOUT", &["* BYE", "{tag} OK"]);
    let cut = examine(list(login()), "\"INBOX\"", 1, 2)
        .expect("UID FETCH 1:*", &["* 2 FETCH (UID 2 FLAGS ())"])
        .close();

    let s = setup(vec![first, cut]).await;
    s.engine.sync(s.account_id).await.expect("first sync");
    let before = s.engine.folders(s.account_id).await.expect("folders");
    let synced_at = s
        .engine
        .account(s.account_id)
        .await
        .expect("account")
        .synced_at;
    let report = s
        .engine
        .sync(s.account_id)
        .await
        .expect("a partial sync still reports");
    let after = s.engine.folders(s.account_id).await.expect("folders");
    let account = s.engine.account(s.account_id).await.expect("account");
    let listed = s
        .engine
        .messages(inbox_query(s.account_id, 0, None))
        .await
        .expect("messages");
    s.fake.finish().await;

    assert_eq!(
        (
            report.folders_synced,
            report.folders_failed,
            report.messages_removed
        ),
        (0, 1, 0)
    );
    assert_eq!(
        listed.items.iter().map(|m| m.uid).collect::<Vec<_>>(),
        [2, 1]
    );
    assert_eq!(after[0].name, "INBOX");
    assert_eq!(after[0].synced_at, before[0].synced_at);
    assert!(
        after[0]
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("closed")),
        "{:?}",
        after[0].last_error
    );
    assert_eq!(
        after[1].last_error, None,
        "the pass stopped before the archive"
    );
    assert_eq!(account.state, AccountState::Error);
    assert!(account.last_error.is_some());
    assert_eq!(account.synced_at, synced_at);
}

#[tokio::test]
async fn a_changed_uidvalidity_replaces_the_folder_contents() {
    let list = |s: Script| s.expect("LIST", &[r#"* LIST () "/" INBOX"#, "{tag} OK"]);
    let first = examine(list(login()), "\"INBOX\"", 1, 1)
        .expect("UID FETCH 1:*", &["* 1 FETCH (UID 1 FLAGS ())", "{tag} OK"])
        .expect(
            "UID FETCH 1 (",
            &[&header_fetch(1, 1, "", &simple_header(1)), "{tag} OK"],
        )
        .expect("LOGOUT", &["* BYE", "{tag} OK"]);
    let second = examine(list(login()), "\"INBOX\"", 2, 1)
        .expect("UID FETCH 1:*", &["* 1 FETCH (UID 1 FLAGS ())", "{tag} OK"])
        .expect(
            "UID FETCH 1 (",
            &[&header_fetch(1, 1, "", &simple_header(9)), "{tag} OK"],
        )
        .expect("LOGOUT", &["* BYE", "{tag} OK"]);

    let s = setup(vec![first, second]).await;
    s.engine.sync(s.account_id).await.expect("first sync");
    let seen = s
        .engine
        .events(0, 100)
        .await
        .expect("events")
        .last()
        .map_or(0, |e| e.id);
    s.engine.sync(s.account_id).await.expect("second sync");
    let events = kinds(&s.engine.events(seen, 100).await.expect("events"));
    let listed = s
        .engine
        .messages(inbox_query(s.account_id, 0, None))
        .await
        .expect("messages");
    s.fake.finish().await;

    assert_eq!(
        events,
        [
            (
                EventKind::FolderReset,
                serde_json::json!({ "folder": "INBOX" })
            ),
            (
                EventKind::FolderSynced,
                serde_json::json!({ "folder": "INBOX", "total": 1 })
            ),
        ]
    );
    assert_eq!(
        listed
            .items
            .iter()
            .map(|m| m.subject.as_deref())
            .collect::<Vec<_>>(),
        [Some("message 9")]
    );
}

#[tokio::test]
async fn a_rejected_login_marks_the_account_auth_failed() {
    let rejected = Script::new().send("* OK ready").expect(
        "LOGIN",
        &["{tag} NO [AUTHENTICATIONFAILED] Invalid credentials"],
    );
    let s = setup(vec![rejected]).await;

    let error = s
        .engine
        .sync(s.account_id)
        .await
        .expect_err("login rejected");
    let account = s.engine.account(s.account_id).await.expect("account");
    let events = kinds(&s.engine.events(0, 100).await.expect("events"));
    s.fake.finish().await;

    assert!(matches!(error, Error::Auth(_)), "{error}");
    assert_eq!(account.state, AccountState::AuthFailed);
    assert_eq!(
        events
            .last()
            .map(|(kind, data)| (*kind, data["state"].clone())),
        Some((EventKind::AccountState, serde_json::json!("auth_failed")))
    );
}

fn inbox_only(script: Script) -> Script {
    script.expect("LIST", &[r#"* LIST () "/" INBOX"#, "{tag} OK"])
}

fn logout(script: Script) -> Script {
    script.expect("LOGOUT", &["* BYE", "{tag} OK"])
}

/// Stores UIDs 1 and 2 in the inbox.
fn two_messages_stored() -> Script {
    logout(
        examine(inbox_only(login()), "\"INBOX\"", 1, 2)
            .expect(
                "UID FETCH 1:*",
                &[
                    "* 1 FETCH (UID 1 FLAGS ())",
                    "* 2 FETCH (UID 2 FLAGS ())",
                    "{tag} OK",
                ],
            )
            .expect(
                "UID FETCH 1:2 (",
                &[
                    &header_fetch(1, 1, "", &simple_header(1)),
                    &header_fetch(2, 2, "", &simple_header(2)),
                    "{tag} OK",
                ],
            ),
    )
}

#[tokio::test]
async fn a_scan_listing_fewer_messages_than_the_folder_holds_deletes_nothing() {
    let short = logout(
        examine(inbox_only(login()), "\"INBOX\"", 1, 2)
            .expect("UID FETCH 1:*", &["* 2 FETCH (UID 2 FLAGS ())", "{tag} OK"]),
    );
    let s = setup(vec![two_messages_stored(), short]).await;
    s.engine.sync(s.account_id).await.expect("first sync");
    let before = s.engine.folders(s.account_id).await.expect("folders");
    let report = s.engine.sync(s.account_id).await.expect("second sync");
    let after = s.engine.folders(s.account_id).await.expect("folders");
    let listed = s
        .engine
        .messages(inbox_query(s.account_id, 0, None))
        .await
        .expect("messages");
    s.fake.finish().await;

    assert_eq!((report.folders_failed, report.messages_removed), (1, 0));
    assert_eq!(
        listed.items.iter().map(|m| m.uid).collect::<Vec<_>>(),
        [2, 1]
    );
    assert_eq!(after[0].synced_at, before[0].synced_at);
    assert!(after[0].last_error.is_some());
}

#[tokio::test]
async fn a_header_batch_missing_a_message_leaves_the_folder_unsynced() {
    let pass = logout(
        examine(inbox_only(login()), "\"INBOX\"", 1, 2)
            .expect(
                "UID FETCH 1:*",
                &[
                    "* 1 FETCH (UID 1 FLAGS ())",
                    "* 2 FETCH (UID 2 FLAGS ())",
                    "{tag} OK",
                ],
            )
            .expect(
                "UID FETCH 1:2 (",
                &[&header_fetch(1, 1, "", &simple_header(1)), "{tag} OK"],
            ),
    );
    let s = setup(vec![pass]).await;
    let report = s.engine.sync(s.account_id).await.expect("sync");
    let folders = s.engine.folders(s.account_id).await.expect("folders");
    s.fake.finish().await;

    assert_eq!((report.folders_failed, report.messages_added), (1, 1));
    assert_eq!(folders[0].total, 1);
    assert_eq!(folders[0].synced_at, None);
    assert!(folders[0].last_error.is_some());
}

#[tokio::test]
async fn an_unreadable_server_response_is_reported_without_the_mail_it_carried() {
    const PRIVATE: &str = "Subject: salary review for Ana\r\n\r\n";
    let pass = examine(inbox_only(login()), "\"INBOX\"", 1, 1)
        .expect("UID FETCH 1:*", &["* 1 FETCH (UID 1 FLAGS ())", "{tag} OK"])
        .expect(
            "UID FETCH 1 (",
            &[
                &format!(
                    "* 1 FETCH (UID 1 BODY[HEADER] {{{}}}\r\n{PRIVATE} NONSENSE)",
                    PRIVATE.len()
                ),
                "{tag} OK",
            ],
        );
    let s = setup(vec![pass]).await;
    s.engine
        .sync(s.account_id)
        .await
        .expect("a failed pass still reports");
    let folder = s
        .engine
        .folders(s.account_id)
        .await
        .expect("folders")
        .remove(0);
    let account = s.engine.account(s.account_id).await.expect("account");
    let events = s.engine.events(0, 100).await.expect("events");
    s.fake.finish().await;

    let mut errors = vec![
        folder.last_error.expect("the folder has an error"),
        account.last_error.expect("the account has an error"),
    ];
    errors.extend(
        events
            .iter()
            .filter_map(|e| e.data["error"].as_str().map(str::to_owned)),
    );
    for error in errors {
        assert!(
            !error.contains("salary"),
            "mail content in an error: {error}"
        );
    }
}

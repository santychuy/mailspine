use mailspine_core::model::{Attachment, ReadOptions};

use crate::fake::Script;
use crate::sync::{examine, header_fetch, inbox_query, login, setup, simple_header};

const MIXED: &str = "Message-ID: <mixed@example.com>\r\n\
In-Reply-To: <parent@example.com>\r\n\
References: <root@example.com> <parent@example.com>\r\n\
From: a@example.com\r\n\
Subject: report\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"out\"\r\n\
\r\n\
--out\r\n\
Content-Type: multipart/alternative; boundary=\"alt\"\r\n\
\r\n\
--alt\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Plain version: café numbers attached.\r\n\
--alt\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>HTML version</p>\r\n\
--alt--\r\n\
--out\r\n\
Content-Type: image/png; name=\"chart.png\"\r\n\
Content-Disposition: attachment; filename=\"chart.png\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
iVBORw0KGgoA/xCA\r\n\
--out--\r\n";

const PLAIN: &str = "Message-ID: <plain@example.com>\r\nFrom: a@example.com\r\nSubject: plain\r\n\r\nJust text.\r\n";

fn body_fetch(uid: u32, raw: &str) -> String {
    format!(
        "* {uid} FETCH (UID {uid} BODY[] {{{}}}\r\n{raw})",
        raw.len()
    )
}

fn inbox_pass(uids: &[u32]) -> Script {
    let mut scan: Vec<String> = uids
        .iter()
        .map(|uid| format!("* {uid} FETCH (UID {uid} FLAGS ())"))
        .collect();
    scan.push("{tag} OK".into());
    let mut headers: Vec<String> = uids
        .iter()
        .map(|uid| header_fetch(*uid, *uid, "", &simple_header(*uid)))
        .collect();
    headers.push("{tag} OK".into());
    let script = login().expect("LIST", &[r#"* LIST () "/" INBOX"#, "{tag} OK"]);
    examine(
        script,
        "\"INBOX\"",
        1,
        u32::try_from(uids.len()).expect("few"),
    )
    .expect(
        "UID FETCH 1:*",
        &scan.iter().map(String::as_str).collect::<Vec<_>>(),
    )
    .expect(
        "UID FETCH 1",
        &headers.iter().map(String::as_str).collect::<Vec<_>>(),
    )
    .expect("LOGOUT", &["* BYE", "{tag} OK"])
}

fn read_pass(uid: u32, raw: &str) -> Script {
    examine(login(), "\"INBOX\"", 1, 2)
        .expect(
            &format!("UID FETCH {uid} BODY.PEEK[]"),
            &[&body_fetch(uid, raw), "{tag} OK"],
        )
        .expect("LOGOUT", &["* BYE", "{tag} OK"])
}

#[tokio::test]
async fn reading_returns_faithful_bounded_content_and_fetches_only_once() {
    let s = setup(vec![
        inbox_pass(&[1, 2]),
        read_pass(1, MIXED),
        read_pass(2, PLAIN),
    ])
    .await;
    s.engine.sync(s.account_id).await.expect("sync");
    let listed = s
        .engine
        .messages(inbox_query(s.account_id, 0, None))
        .await
        .expect("messages");
    let id = |uid: u32| {
        listed
            .items
            .iter()
            .find(|m| m.uid == uid)
            .expect("listed")
            .id
    };
    let with_html = ReadOptions {
        max_chars: 1000,
        html: true,
    };

    let mixed = s
        .engine
        .message(id(1), with_html)
        .await
        .expect("first read");
    let plain = s
        .engine
        .message(id(2), with_html)
        .await
        .expect("plain read");
    let short = s
        .engine
        .message(
            id(1),
            ReadOptions {
                max_chars: 14,
                html: false,
            },
        )
        .await
        .expect("second read");
    s.fake.finish().await;

    assert_eq!(
        mixed.text.as_deref().map(str::trim_end),
        Some("Plain version: café numbers attached.")
    );
    assert_eq!(
        mixed.html.as_deref().map(str::trim_end),
        Some("<p>HTML version</p>")
    );
    assert!(!mixed.truncated);
    assert_eq!(
        mixed.attachments,
        [Attachment {
            name: Some("chart.png".into()),
            content_type: "image/png".into(),
            size: 12
        }]
    );
    assert_eq!(mixed.in_reply_to.as_deref(), Some("parent@example.com"));
    assert_eq!(mixed.references, ["root@example.com", "parent@example.com"]);

    assert_eq!(plain.text.as_deref().map(str::trim_end), Some("Just text."));
    assert_eq!(
        plain.html, None,
        "a message without an HTML part has no HTML"
    );

    assert_eq!(short.text.as_deref(), Some("Plain version:"));
    assert!(short.truncated);
    assert_eq!(short.html, None);
}

#[tokio::test]
async fn listing_pages_newest_first_and_the_cursor_continues() {
    let s = setup(vec![inbox_pass(&[1, 2, 3, 4, 5])]).await;
    s.engine.sync(s.account_id).await.expect("sync");

    let mut pages = Vec::new();
    let mut cursor = None;
    loop {
        let page = s
            .engine
            .messages(inbox_query(s.account_id, 2, cursor))
            .await
            .expect("page");
        pages.push(page.items.iter().map(|m| m.uid).collect::<Vec<_>>());
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    s.fake.finish().await;

    assert_eq!(pages, [vec![5, 4], vec![3, 2], vec![1]]);
}

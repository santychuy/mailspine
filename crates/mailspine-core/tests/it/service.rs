use std::time::Duration;

use mailspine_core::model::EventKind;

use crate::fake::Script;
use crate::sync::{examine, header_fetch, login, setup, simple_header};

#[tokio::test]
async fn the_service_syncs_again_as_soon_as_the_server_announces_new_mail() {
    let list = |script: Script| script.expect("LIST", &[r#"* LIST () "/" INBOX"#, "{tag} OK"]);
    let logout = |script: Script| script.expect("LOGOUT", &["* BYE", "{tag} OK"]);
    let s = setup(vec![
        logout(examine(list(login()), "\"INBOX\"", 7, 0)),
        logout(
            examine(login(), "\"INBOX\"", 7, 0)
                .expect("IDLE", &["+ idling", "* 1 EXISTS"])
                .expect("DONE", &["{tag} OK"]),
        ),
        logout(
            examine(list(login()), "\"INBOX\"", 7, 1)
                .expect(
                    "UID FETCH 1:* (UID FLAGS)",
                    &["* 1 FETCH (UID 1 FLAGS ())", "{tag} OK"],
                )
                .expect(
                    "UID FETCH 1 (",
                    &[&header_fetch(1, 1, "", &simple_header(1)), "{tag} OK"],
                ),
        ),
        Script::new().close(),
    ])
    .await;
    let new_mail_recorded = async {
        loop {
            let events = s.engine.events(0, 100).await.expect("events");
            if events.iter().any(|e| e.kind == EventKind::MessageAdded) {
                break;
            }
            tokio::task::yield_now().await;
        }
    };

    tokio::time::timeout(Duration::from_secs(10), s.engine.run(new_mail_recorded))
        .await
        .expect("new mail is synced on the server's push, long before the poll interval")
        .expect("run");
}

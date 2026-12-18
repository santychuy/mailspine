use std::mem::discriminant;

use mailspine_core::Engine;
use mailspine_core::model::{AccountState, Error, NewAccount, Permission, Security, Server};

use crate::fake::{Fake, Script};
use crate::temp::TempDir;

const PASSWORD: &str = "s3cret-pass";

fn new_account(imap: Server, smtp: Server) -> NewAccount {
    NewAccount {
        email: "ana@example.com".into(),
        name: Some("Ana".into()),
        username: "ana".into(),
        password: PASSWORD.into(),
        imap,
        smtp,
        permission: Permission::Approval,
    }
}

fn server(fake: &Fake) -> Server {
    Server {
        host: "127.0.0.1".into(),
        port: fake.addr().port(),
        security: Security::None,
    }
}

fn imap_accepts() -> Script {
    Script::new()
        .send("* OK ready")
        .expect("LOGIN", &["{tag} OK logged in"])
        .expect("LOGOUT", &["* BYE bye", "{tag} OK done"])
}

fn smtp_greets() -> Script {
    Script::new()
        .send("220 fake ESMTP")
        .expect("EHLO", &["250-fake", "250 AUTH PLAIN LOGIN"])
}

#[tokio::test]
async fn adding_an_account_logs_in_to_both_servers_and_stores_it_without_the_password() {
    let fake = Fake::start(vec![
        imap_accepts(),
        smtp_greets()
            .expect("AUTH PLAIN", &["235 2.7.0 accepted"])
            .expect("QUIT", &["221 bye"]),
    ])
    .await;
    let dir = TempDir::new();
    let engine = Engine::open(dir.path()).await.expect("open");

    let added = engine
        .add_account(new_account(server(&fake), server(&fake)))
        .await
        .expect("add account");

    let captured = fake.finish().await;
    assert!(
        captured.lines[0].contains(PASSWORD),
        "IMAP LOGIN sent the password"
    );
    assert_eq!(added.state, AccountState::Ok);
    assert_eq!(
        engine.accounts().await.expect("accounts"),
        vec![added.clone()]
    );
    let json = serde_json::to_string(&added).expect("serialize");
    assert!(!json.contains(PASSWORD), "password leaked into {json}");
}

#[tokio::test]
async fn adding_an_account_stores_nothing_when_a_server_refuses() {
    let unreachable = Server {
        host: "192.0.2.1".into(),
        port: 25,
        security: Security::None,
    };
    let cases: [(&str, Vec<Script>, bool, Error, &str); 3] = [
        (
            "IMAP rejects the credentials",
            vec![Script::new().send("* OK ready").expect(
                "LOGIN",
                &["{tag} NO [AUTHENTICATIONFAILED] Invalid credentials"],
            )],
            false,
            Error::Auth(String::new()),
            "IMAP",
        ),
        (
            "SMTP rejects the credentials",
            vec![
                imap_accepts(),
                smtp_greets().expect("AUTH PLAIN", &["535 5.7.8 Authentication failed"]),
            ],
            false,
            Error::Auth(String::new()),
            "SMTP",
        ),
        (
            "plaintext SMTP off loopback is refused before connecting anywhere",
            vec![],
            true,
            Error::Invalid(String::new()),
            "SMTP",
        ),
    ];
    for (name, scripts, plaintext_remote_smtp, expected, server_named) in cases {
        let fake = Fake::start(scripts).await;
        let dir = TempDir::new();
        let engine = Engine::open(dir.path()).await.expect("open");
        let smtp = if plaintext_remote_smtp {
            unreachable.clone()
        } else {
            server(&fake)
        };

        let error = engine
            .add_account(new_account(server(&fake), smtp))
            .await
            .expect_err(name);

        fake.finish().await;
        assert_eq!(
            discriminant(&error),
            discriminant(&expected),
            "{name}: {error}"
        );
        assert!(error.to_string().contains(server_named), "{name}: {error}");
        assert_eq!(engine.accounts().await.expect("accounts"), vec![], "{name}");
    }
}

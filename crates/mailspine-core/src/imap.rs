use std::fmt::Debug;
use std::sync::{Arc, OnceLock};

use async_imap::imap_proto::{RequestId, Response, Status};
use async_imap::{Client, Session};
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::model::{Error, Result, Security, Server};
use crate::{server_text, within};

pub(crate) trait Io: AsyncRead + AsyncWrite + Unpin + Debug + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Debug + Send> Io for T {}

type Stream = Box<dyn Io>;

/// An authenticated IMAP connection. After a connection error, or a dropped future, it refuses
/// further use; a command the server refused leaves it usable.
pub(crate) struct Imap {
    session: Option<Session<Stream>>,
}

pub(crate) async fn connect(server: &Server, username: &str, password: &str) -> Result<Imap> {
    server.refuse_plaintext_off_loopback()?;
    let tcp = within(TcpStream::connect((server.host.as_str(), server.port)))
        .await?
        .map_err(|e| network(&e))?;
    let mut client = match server.security {
        Security::Tls => Client::new(Box::new(tls(&server.host, tcp).await?) as Stream),
        Security::None => Client::new(Box::new(tcp) as Stream),
        Security::StartTls => {
            let mut plain = Client::new(tcp);
            greeting(&mut plain).await?;
            within(plain.run_command_and_check_ok("STARTTLS", None))
                .await?
                .map_err(imap_error)?;
            Client::new(Box::new(tls(&server.host, plain.into_inner()).await?) as Stream)
        }
    };
    if server.security != Security::StartTls {
        greeting(&mut client).await?;
    }
    let session = within(client.login(username, password))
        .await?
        .map_err(|(e, _)| match e {
            async_imap::error::Error::No(detail) => Error::Auth(login_refusal(&detail)),
            other => imap_error(other),
        })?;
    while session.unsolicited_responses.try_recv().is_ok() {}
    tracing::debug!(host = %server.host, port = server.port, "imap logged in");
    Ok(Imap {
        session: Some(session),
    })
}

impl Imap {
    /// Sends one command and returns every response up to and including its tagged OK, which is last.
    /// A tagged NO or BAD is `Error::Protocol`.
    pub(crate) async fn command(&mut self, command: &str) -> Result<Vec<Response<'static>>> {
        let mut session = self.take()?;
        let tag = within(session.run_command(command))
            .await?
            .map_err(imap_error)?;
        let outcome = complete(&mut session, &tag, verb(command), Vec::new()).await?;
        self.session = Some(session);
        outcome
    }

    pub(crate) async fn logout(mut self) {
        if let Err(e) = self.command("LOGOUT").await {
            tracing::debug!(error = %e, "imap logout failed");
        }
    }

    fn take(&mut self) -> Result<Session<Stream>> {
        self.session.take().ok_or_else(|| {
            Error::Network("the IMAP connection is unusable after an earlier failure".into())
        })
    }
}

/// Reads up to the tagged completion. The outer error means the connection broke; the inner one
/// that the server refused the command, which leaves the connection usable.
async fn complete(
    session: &mut Session<Stream>,
    tag: &RequestId,
    verb: &str,
    mut responses: Vec<Response<'static>>,
) -> Result<Result<Vec<Response<'static>>>> {
    loop {
        let response = next(session).await?;
        if let Response::Done {
            tag: done, status, ..
        } = &response
            && done == tag
        {
            if *status != Status::Ok {
                return Ok(Err(refused(verb, &response)));
            }
            responses.push(response);
            return Ok(Ok(responses));
        }
        responses.push(response);
    }
}

async fn next(session: &mut Session<Stream>) -> Result<Response<'static>> {
    let response = within(session.read_response())
        .await?
        .map_err(|e| network(&e))?
        .ok_or_else(closed)?;
    owned(response.borrow_owner())
}

// async-imap's ResponseData cannot be named outside the crate, so callers get a re-parsed owned copy.
fn owned(raw: &[u8]) -> Result<Response<'static>> {
    Response::parse(raw)
        .map(|(_, response)| response.into_owned())
        .map_err(|_| Error::Protocol("unreadable IMAP response".into()))
}

async fn greeting<T: Io>(client: &mut Client<T>) -> Result<()> {
    let greeting = within(client.read_response())
        .await?
        .map_err(|e| network(&e))?
        .ok_or_else(closed)?;
    match greeting.parsed() {
        Response::Data {
            status: Status::Ok, ..
        } => Ok(()),
        _ => Err(Error::Protocol("the server did not greet with OK".into())),
    }
}

async fn tls(host: &str, tcp: TcpStream) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
    let name = ServerName::try_from(host.to_owned())
        .map_err(|e| Error::Invalid(format!("{host} is not a valid server name: {e}")))?;
    within(TlsConnector::from(tls_config()).connect(name, tcp))
        .await?
        .map_err(|e| Error::Network(format!("TLS with {host} failed: {e}")))
}

fn tls_config() -> Arc<ClientConfig> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    Arc::clone(CONFIG.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        let (added, ignored) = roots.add_parsable_certificates(native.certs);
        tracing::debug!(
            added,
            ignored,
            errors = native.errors.len(),
            "loaded system root certificates"
        );
        let config = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        Arc::new(config)
    }))
}

fn verb(command: &str) -> &str {
    command.split_whitespace().next().unwrap_or(command)
}

fn refused(verb: &str, response: &Response<'_>) -> Error {
    match response {
        Response::Done {
            status, outcome, ..
        } => Error::Protocol(format!(
            "the server answered {verb} with {status:?}: {}",
            server_text(outcome.information.as_deref().unwrap_or(""))
        )),
        _ => Error::Protocol(format!("unexpected answer to {verb}")),
    }
}

fn imap_error(error: async_imap::error::Error) -> Error {
    use async_imap::error::Error as E;
    match error {
        E::Io(e) => network(&e),
        E::ConnectionLost => closed(),
        E::Parse(_) => Error::Protocol("unreadable IMAP response".into()),
        other => Error::Protocol(server_text(&other.to_string())),
    }
}

/// async-imap reports a rejected login as `code: .., info: Some("text")`; this keeps the text.
fn login_refusal(detail: &str) -> String {
    server_text(
        &detail
            .split_once("info: Some(\"")
            .and_then(|(_, rest)| rest.strip_suffix("\")"))
            .map_or_else(|| detail.to_owned(), |text| text.replace("\\\"", "\"")),
    )
}

fn network(error: &std::io::Error) -> Error {
    // async-imap reports an unparseable response as an Other error quoting the whole unread
    // buffer, which can be message content; OS errors carry their own kind or code.
    if error.kind() == std::io::ErrorKind::Other && error.raw_os_error().is_none() {
        return Error::Protocol("unreadable IMAP response".into());
    }
    Error::Network(error.to_string())
}

fn closed() -> Error {
    Error::Network("the server closed the connection".into())
}

use lettre::Address;
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{AsyncSmtpConnection, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::ClientId;
use lettre::transport::smtp::response::Response;

use crate::model::{Error, Result, Security, Server};
use tokio::time::Instant;

use crate::{TIMEOUT, server_text, within};

/// Connects, says EHLO, secures the connection as `server.security` says, and authenticates.
pub(crate) async fn connect(
    server: &Server,
    username: &str,
    password: &str,
) -> Result<AsyncSmtpConnection> {
    server.refuse_plaintext_off_loopback()?;
    let hello = ClientId::default();
    let implicit = match server.security {
        Security::Tls => Some(tls(&server.host)?),
        Security::StartTls | Security::None => None,
    };
    let mut conn = within(AsyncSmtpConnection::connect_tokio1(
        (server.host.as_str(), server.port),
        Some(TIMEOUT),
        &hello,
        implicit,
        None,
    ))
    .await?
    .map_err(|e| smtp_error(&e))?;
    if server.security == Security::StartTls {
        within(conn.starttls(tls(&server.host)?, &hello))
            .await?
            .map_err(|e| smtp_error(&e))?;
    }
    let credentials = Credentials::new(username.to_owned(), password.to_owned());
    within(conn.auth(&[Mechanism::Plain, Mechanism::Login], &credentials))
        .await?
        .map_err(|e| {
            if e.is_permanent() {
                Error::Auth(server_text(&e.to_string()))
            } else {
                smtp_error(&e)
            }
        })?;
    tracing::debug!(host = %server.host, port = server.port, "smtp authenticated");
    Ok(conn)
}

/// Ends the session politely. Failures are only logged: the connection is dropped either way.
pub(crate) async fn quit(mut conn: AsyncSmtpConnection) {
    match within(conn.quit()).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::debug!(error = %e, "smtp quit failed"),
        Err(e) => tracing::debug!(error = %e, "smtp quit failed"),
    }
}

/// How one mail transaction ended, as far as the client can know.
pub(crate) enum Outcome {
    Sent,
    /// The server did not take the message.
    Failed(String),
    /// The message may have been transmitted, and no reply said whether it was taken.
    Unknown(String),
}

/// Runs one mail transaction on an authenticated connection and closes it, giving up at
/// `deadline`. Nothing is transmitted unless every recipient is accepted.
pub(crate) async fn transmit(
    mut conn: AsyncSmtpConnection,
    from: Address,
    recipients: Vec<Address>,
    message: &[u8],
    deadline: Instant,
) -> Outcome {
    let envelope = async {
        reply(conn.command(Mail::new(Some(from), vec![])))
            .await
            .map_err(|e| format!("MAIL FROM failed: {e}"))?;
        let mut rejected = Vec::new();
        for to in recipients {
            match reply(conn.command(Rcpt::new(to.clone(), vec![]))).await {
                Ok(_) => {}
                Err(Error::Protocol(detail)) => rejected.push(format!("{to}: {detail}")),
                Err(e) => return Err(format!("RCPT TO failed: {e}")),
            }
        }
        if rejected.is_empty() {
            reply(conn.command(Data))
                .await
                .map_err(|e| format!("DATA failed: {e}"))?;
        }
        Ok(rejected)
    };
    let rejected = match tokio::time::timeout_at(deadline, envelope).await {
        Ok(Ok(rejected)) => rejected,
        Ok(Err(e)) => return Outcome::Failed(e),
        Err(_) => return Outcome::Failed(over_time("before the message was transmitted")),
    };
    if !rejected.is_empty() {
        quit(conn).await;
        return Outcome::Failed(format!(
            "the server rejected recipients, so nothing was sent: {}",
            rejected.join("; ")
        ));
    }
    let step = deadline.min(Instant::now() + TIMEOUT);
    let outcome = match tokio::time::timeout_at(step, conn.message(message)).await {
        Ok(Ok(_)) => Outcome::Sent,
        Ok(Err(e)) if e.is_transient() || e.is_permanent() => Outcome::Failed(format!(
            "the server refused the message: {}",
            server_text(&e.to_string())
        )),
        Ok(Err(e)) => Outcome::Unknown(format!(
            "the connection failed after the message was transmitted: {}",
            server_text(&e.to_string())
        )),
        Err(_) => Outcome::Unknown(over_time("after the message was transmitted")),
    };
    if matches!(outcome, Outcome::Sent) {
        quit(conn).await;
    }
    outcome
}

/// Why an attempt that outlived its deadline ended, `when` saying whether the message was sent.
pub(crate) fn over_time(when: &str) -> String {
    format!("the server did not finish within the time allowed for one attempt, {when}")
}

async fn reply(
    command: impl Future<Output = std::result::Result<Response, lettre::transport::smtp::Error>>,
) -> Result<Response> {
    within(command).await?.map_err(|e| smtp_error(&e))
}

fn tls(host: &str) -> Result<TlsParameters> {
    TlsParameters::new_rustls(host.to_owned())
        .map_err(|e| Error::Invalid(format!("cannot set up TLS for {host}: {e}")))
}

/// Maps a lettre error that is not an authentication failure.
pub(crate) fn smtp_error(error: &lettre::transport::smtp::Error) -> Error {
    if error.is_transient() || error.is_permanent() || error.is_client() {
        Error::Protocol(server_text(&error.to_string()))
    } else {
        Error::Network(server_text(&error.to_string()))
    }
}

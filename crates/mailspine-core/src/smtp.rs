use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{AsyncSmtpConnection, TlsParameters};
use lettre::transport::smtp::extension::ClientId;

use crate::model::{Error, Result, Security, Server};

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

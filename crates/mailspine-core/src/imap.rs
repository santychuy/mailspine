use std::fmt::Debug;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_imap::imap_proto::{RequestId, Response, Status};
use async_imap::{Client, Session};
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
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

    pub(crate) fn is_usable(&self) -> bool {
        self.session.is_some()
    }

    /// Like `command`, for a command whose last argument is a literal, such as APPEND:
    /// `command` is everything before the literal, and the literal size is added here.
    pub(crate) async fn command_with_literal(
        &mut self,
        command: &str,
        literal: &[u8],
    ) -> Result<Vec<Response<'static>>> {
        let mut session = self.take()?;
        let tag = within(session.run_command(format!("{command} {{{}}}", literal.len())))
            .await?
            .map_err(imap_error)?;
        let mut responses = Vec::new();
        loop {
            let response = next(&mut session).await?;
            match &response {
                Response::Continue { .. } => break,
                Response::Done { tag: done, .. } if *done == tag => {
                    return Err(refused(verb(command), &response));
                }
                _ => responses.push(response),
            }
        }
        within(async {
            let stream = session.get_mut();
            stream.write_all(literal).await?;
            stream.write_all(b"\r\n").await?;
            stream.flush().await
        })
        .await?
        .map_err(|e| network(&e))?;
        let outcome = complete(&mut session, &tag, verb(command), responses).await?;
        self.session = Some(session);
        outcome
    }

    /// Enters IDLE, waits up to `wait` for the server to send anything, then leaves IDLE.
    /// Returns what the server sent meanwhile; empty when `wait` passed in silence.
    /// Servers drop idle clients after 30 minutes, so keep `wait` well under that.
    pub(crate) async fn idle(&mut self, wait: Duration) -> Result<Vec<Response<'static>>> {
        let mut session = self.take()?;
        let tag = within(session.run_command("IDLE"))
            .await?
            .map_err(imap_error)?;
        let mut responses = Vec::new();
        loop {
            let response = next(&mut session).await?;
            match &response {
                Response::Continue { .. } => break,
                Response::Done { tag: done, .. } if *done == tag => {
                    return Err(refused("IDLE", &response));
                }
                _ => responses.push(response),
            }
        }
        if let Ok(read) = tokio::time::timeout(wait, session.read_response()).await {
            let response = read.map_err(|e| network(&e))?.ok_or_else(closed)?;
            responses.push(owned(response.borrow_owner())?);
        }
        within(session.run_command_untagged("DONE"))
            .await?
            .map_err(imap_error)?;
        let outcome = complete(&mut session, &tag, "IDLE", responses).await?;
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

/// A mailbox name as a command argument: modified UTF-7 (RFC 3501 5.1.3) in a quoted string.
pub(crate) fn quote_mailbox(name: &str) -> String {
    let mut quoted = String::from("\"");
    let mut pending: Vec<u16> = Vec::new();
    for c in name.chars() {
        if (' '..='~').contains(&c) {
            flush_utf16(&mut quoted, &mut pending);
            match c {
                '&' => quoted.push_str("&-"),
                '"' | '\\' => {
                    quoted.push('\\');
                    quoted.push(c);
                }
                c => quoted.push(c),
            }
        } else {
            pending.extend(c.encode_utf16(&mut [0; 2]).iter());
        }
    }
    flush_utf16(&mut quoted, &mut pending);
    quoted.push('"');
    quoted
}

fn flush_utf16(quoted: &mut String, pending: &mut Vec<u16>) {
    if !pending.is_empty() {
        quoted.push('&');
        quoted.push_str(&base64_encode(pending));
        quoted.push('-');
        pending.clear();
    }
}

/// The name of a mailbox from a LIST response, as imap-proto gives it: quoted-string escapes
/// still in place and modified UTF-7 not decoded. Returns it unchanged when it does not decode.
pub(crate) fn mailbox_name(parsed: &str) -> String {
    let mut unescaped = String::with_capacity(parsed.len());
    let mut chars = parsed.chars();
    while let Some(c) = chars.next() {
        unescaped.push(if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        });
    }
    decode_utf7(&unescaped).unwrap_or(unescaped)
}

fn decode_utf7(wire: &str) -> Option<String> {
    let mut name = String::with_capacity(wire.len());
    let mut rest = wire;
    while let Some(start) = rest.find('&') {
        name.push_str(&rest[..start]);
        let (encoded, after) = rest[start + 1..].split_once('-')?;
        if encoded.is_empty() {
            name.push('&');
        } else {
            let bytes = base64_decode(encoded)?;
            if bytes.len() % 2 != 0 {
                return None;
            }
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes(*pair))
                .collect();
            name.push_str(&String::from_utf16(&units).ok()?);
        }
        rest = after;
    }
    name.push_str(rest);
    Some(name)
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";

fn base64_encode(units: &[u16]) -> String {
    let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_be_bytes()).collect();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(char::from(BASE64[(n >> (18 - 6 * i) & 63) as usize]));
        }
    }
    out
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let value = BASE64.iter().position(|b| *b == c)?;
        acc = acc << 6 | u32::try_from(value).ok()?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(u8::try_from(acc >> bits & 0xff).ok()?);
        }
    }
    Some(bytes)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailbox_names_round_trip_through_list_and_commands() {
        let cases = [
            ("INBOX", "INBOX", "\"INBOX\""),
            ("\"Sent Items\"", "Sent Items", "\"Sent Items\""),
            (
                "\"Say \\\"hi\\\" \\\\ bye\"",
                "Say \"hi\" \\ bye",
                "\"Say \\\"hi\\\" \\\\ bye\"",
            ),
            ("Caf&AOk-", "Café", "\"Caf&AOk-\""),
            ("&ZeVnLIqe-", "日本語", "\"&ZeVnLIqe-\""),
            ("Tom&-Jerry", "Tom&Jerry", "\"Tom&-Jerry\""),
            ("&2D3eAA-", "😀", "\"&2D3eAA-\""),
        ];
        for (wire, name, quoted) in cases {
            let line = format!("* LIST () \"/\" {wire}\r\n");
            let (_, response) = Response::parse(line.as_bytes()).expect("parses");
            let Response::MailboxData(async_imap::imap_proto::MailboxDatum::List(list)) = response
            else {
                panic!("{wire}: not a LIST response");
            };
            assert_eq!(mailbox_name(&list.name), name, "{wire}");
            assert_eq!(quote_mailbox(name), quoted, "{wire}");
        }
    }
}

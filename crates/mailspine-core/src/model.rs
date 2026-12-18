//! Public types of the engine: everything a caller passes in or gets back.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Seconds since the Unix epoch, UTC. Serialized as an RFC 3339 string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(pub i64);

impl Timestamp {
    #[must_use]
    pub fn now() -> Self {
        let since_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        Self(i64::try_from(since_epoch.as_secs()).unwrap_or(i64::MAX))
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&mail_parser::DateTime::from_timestamp(self.0).to_rfc3339())
    }
}

impl Serialize for Timestamp {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// How a connection to a mail server is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    /// TLS from the first byte (IMAP 993, SMTP 465).
    Tls,
    /// Plain connection upgraded with STARTTLS before login (IMAP 143, SMTP 587).
    StartTls,
    /// No encryption. Accepted only for loopback addresses, such as a local bridge.
    None,
}

/// One mail server endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub security: Security,
}

impl Server {
    pub(crate) fn refuse_plaintext_off_loopback(&self) -> Result<()> {
        let loopback = self.host.eq_ignore_ascii_case("localhost")
            || self
                .host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if self.security == Security::None && !loopback {
            return Err(Error::Invalid(format!(
                "{} without encryption is allowed only on a loopback address",
                self.host
            )));
        }
        Ok(())
    }
}

/// What a caller supplies to connect an account. Has no `Debug` so the password cannot be logged.
#[derive(Clone)]
pub struct NewAccount {
    pub email: String,
    pub name: Option<String>,
    pub username: String,
    pub password: String,
    pub imap: Server,
    pub smtp: Server,
}

/// Whether the engine can currently reach an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    /// The last connection succeeded.
    Ok,
    /// The server rejected the credentials. Nothing syncs or sends until the owner fixes them.
    AuthFailed,
    /// The last connection failed for another reason, such as the network. The service retries.
    Error,
}

/// A connected mail account. Never carries the password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Account {
    pub id: i64,
    pub email: String,
    pub name: Option<String>,
    pub username: String,
    pub imap: Server,
    pub smtp: Server,
    pub state: AccountState,
    /// Why the account is not `ok`, in the server's or the system's words.
    pub last_error: Option<String>,
    /// When a full sync of every folder last finished without error.
    pub synced_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// A message appeared after the folder's first sync. `data`: `message_id`, `folder`.
    MessageAdded,
    /// A message left a folder. `data`: `message_id`, `folder`.
    MessageRemoved,
    /// A message's flags changed. `data`: `message_id`, `folder`, `flags`.
    FlagsChanged,
    /// A folder finished its first sync. `data`: `folder`, `total`.
    FolderSynced,
    /// The server invalidated a folder's contents and it was synced again from scratch. `data`: `folder`.
    FolderReset,
    /// A folder disappeared from the server and was removed with its messages. `data`: `folder`.
    FolderRemoved,
    /// A send changed status. `data`: `send_id`, `status`.
    SendUpdated,
    /// An account's state changed. `data`: `state`, `error`.
    AccountState,
}

/// Something that happened, in the order it was recorded. `id` is the cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Event {
    pub id: i64,
    pub at: Timestamp,
    pub account_id: i64,
    pub kind: EventKind,
    pub data: serde_json::Value,
}

#[derive(Debug)]
pub enum Error {
    /// No account, folder, message or send with that identity.
    NotFound(String),
    /// The request itself is wrong, such as an address that cannot be parsed.
    Invalid(String),
    /// The server rejected the credentials.
    Auth(String),
    /// The server could not be reached, or the connection broke.
    Network(String),
    /// The server answered in a way the engine did not expect or refused a command.
    Protocol(String),
    /// The local database failed.
    Storage(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, detail) = match self {
            Self::NotFound(detail) => ("not found", detail),
            Self::Invalid(detail) => ("invalid request", detail),
            Self::Auth(detail) => ("authentication failed", detail),
            Self::Network(detail) => ("network error", detail),
            Self::Protocol(detail) => ("protocol error", detail),
            Self::Storage(detail) => ("storage error", detail),
        };
        write!(f, "{kind}: {detail}")
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

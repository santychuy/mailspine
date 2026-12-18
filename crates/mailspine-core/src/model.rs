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
    pub permission: Permission,
}

/// What the engine may do for an account. Reading and syncing are allowed at every level;
/// the level gates sending, including sends the service delivers in the background.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    /// Nothing is sent: a new send is refused and a queued one fails.
    ReadOnly,
    /// A send is held as `pending_approval` until the owner approves it.
    #[default]
    Approval,
    /// A send is delivered without asking.
    Full,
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
    pub permission: Permission,
    /// Why the account is not `ok`, in the server's or the system's words.
    pub last_error: Option<String>,
    /// When a full sync of every folder last finished without error.
    pub synced_at: Option<Timestamp>,
}

/// The purpose of a folder, when the server declares it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderRole {
    Inbox,
    Sent,
    Drafts,
    Trash,
    Junk,
    Archive,
    All,
    Flagged,
}

/// A folder of an account, with how fresh the local copy is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Folder {
    pub id: i64,
    pub account_id: i64,
    pub name: String,
    pub role: Option<FolderRole>,
    /// Messages known locally.
    pub total: u32,
    /// Messages known locally without the `\\Seen` flag.
    pub unread: u32,
    /// When this folder last synced without error. `None` means it never has: `total` is not trustworthy yet.
    pub synced_at: Option<Timestamp>,
    /// Why the last sync of this folder failed, if it did.
    pub last_error: Option<String>,
}

/// What one sync pass did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    pub account_id: i64,
    pub folders_synced: u32,
    pub folders_failed: u32,
    pub messages_added: u32,
    pub messages_removed: u32,
    pub flags_changed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    pub name: Option<String>,
    pub email: String,
}

/// A message without its body: what a list shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageSummary {
    pub id: i64,
    pub account_id: i64,
    pub folder: String,
    pub uid: u32,
    /// The `Message-ID` header, without angle brackets.
    pub message_id: Option<String>,
    pub subject: Option<String>,
    pub from: Vec<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    /// The `Date` header, as the sender wrote it.
    pub date: Option<Timestamp>,
    /// When the server received the message.
    pub received_at: Timestamp,
    pub size: u32,
    pub seen: bool,
    pub flags: Vec<String>,
}

/// Which messages to list. Results are newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageQuery {
    pub account_id: i64,
    /// Folder name. `None` means the inbox.
    pub folder: Option<String>,
    /// At most 100.
    pub limit: u32,
    /// `next_cursor` of the previous page.
    pub cursor: Option<String>,
}

/// One bounded page of results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Pass back as `cursor` for the next page. `None` on the last page.
    pub next_cursor: Option<String>,
}

/// Limits on how much of a message body is returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadOptions {
    /// Longest text or HTML body returned, in characters. At most `ReadOptions::MAX_CHARS`;
    /// a larger value is treated as that maximum.
    pub max_chars: usize,
    /// Also return the HTML body.
    pub html: bool,
}

impl ReadOptions {
    /// The largest `max_chars` honored: 1,000,000 characters.
    pub const MAX_CHARS: usize = 1_000_000;
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            max_chars: 20_000,
            html: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attachment {
    pub name: Option<String>,
    pub content_type: String,
    pub size: usize,
}

/// A message with its parsed content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Message {
    #[serde(flatten)]
    pub summary: MessageSummary,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    /// The plain text body. Derived from the HTML when the message has no text part.
    pub text: Option<String>,
    pub html: Option<String>,
    /// True when `text` or `html` was cut at `ReadOptions::max_chars`.
    pub truncated: bool,
    pub attachments: Vec<Attachment>,
}

/// A message to send.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewMessage {
    pub account_id: i64,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub text: String,
    pub html: Option<String>,
    /// Engine id of the message this replies to. Sets `In-Reply-To` and `References`.
    pub reply_to_message: Option<i64>,
    /// Submitting the same key twice returns the first job instead of sending again.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendStatus {
    /// Held until the owner approves or rejects it, because the account's permission is `approval`.
    PendingApproval,
    /// Stored, not yet attempted.
    Queued,
    /// An attempt is in progress.
    Sending,
    /// The server accepted the message for every recipient. Acceptance is not delivery.
    Sent,
    /// The server did not take the message. `error` says why. Safe to retry.
    Failed,
    /// The connection broke after the message was transmitted and before the server answered.
    /// It may or may not have been sent. The engine never retries this on its own.
    Unknown,
    /// The owner rejected it. Never sent, and cannot be retried.
    Rejected,
}

/// Whether a copy of a sent message was saved to the account's Sent folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SentCopy {
    Pending,
    Saved,
    /// Saving failed. The send itself is unaffected.
    Failed,
    /// The account has no Sent folder.
    Skipped,
}

/// One send, from request to outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SendJob {
    pub id: i64,
    pub account_id: i64,
    pub status: SendStatus,
    pub error: Option<String>,
    pub attempts: u32,
    /// The `Message-ID` the engine gave the message, without angle brackets.
    pub message_id: String,
    /// Every envelope recipient: to, cc and bcc.
    pub recipients: Vec<String>,
    pub subject: String,
    pub sent_copy: SentCopy,
    /// When the owner approved it. Set only for a send that was held for approval.
    pub approved_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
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
    /// An account's permission changed. `data`: `from`, `to`.
    PermissionChanged,
    /// An action was refused by the account's permission. `data`: `action`, `permission`.
    ActionDenied,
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
    /// The account's permission does not allow the action.
    Denied(String),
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
            Self::Denied(detail) => ("permission denied", detail),
        };
        write!(f, "{kind}: {detail}")
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

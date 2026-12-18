//! Arguments and dispatch: every command is one call on the engine's public API.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};
use mailspine_core::Engine;
use mailspine_core::model::{
    Error, MessageQuery, NewAccount, NewMessage, Permission, ReadOptions, Result, Security,
    SendJob, SendStatus, Server,
};

use crate::output;

#[derive(Parser)]
#[command(version, about = "Mailspine: an open, headless email engine")]
pub struct Cli {
    /// Engine data directory [env: `MAILSPINE_DATA_DIR`, default: ~/.mailspine]
    #[arg(long, global = true, value_name = "PATH")]
    data_dir: Option<PathBuf>,
    /// Print exactly one JSON value on standard output
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Connect, list or remove mail accounts
    #[command(subcommand)]
    Account(AccountCommand),
    /// Bring an account up to date with its server
    Sync {
        #[arg(long)]
        account: Option<String>,
    },
    /// List an account's folders and how fresh they are
    Folders {
        #[arg(long)]
        account: Option<String>,
    },
    /// List and read messages
    #[command(subcommand)]
    Messages(MessagesCommand),
    /// Send a message now and print the resulting job
    Send(SendArgs),
    /// Inspect and retry sends
    #[command(subcommand)]
    Sends(SendsCommand),
    /// Read the event log
    Events {
        /// Only events with an id greater than this
        #[arg(long, default_value_t = 0)]
        after: i64,
        #[arg(long, default_value_t = 100)]
        limit: u32,
    },
    /// Run the engine as a service until Ctrl-C or SIGTERM
    Serve,
}

#[derive(Subcommand)]
enum AccountCommand {
    /// Connect an account. The password comes from `MAILSPINE_PASSWORD` or --password-stdin
    Add(AddArgs),
    List,
    Remove {
        /// Account id or email
        account: String,
    },
    /// Set what the engine may do for an account. Applies to sends already queued
    SetPermission {
        /// Account id or email
        account: String,
        level: Level,
    },
}

#[derive(Args)]
struct AddArgs {
    #[arg(long)]
    email: String,
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    imap_host: String,
    #[arg(long, default_value_t = 993)]
    imap_port: u16,
    #[arg(long, value_enum, default_value_t = Transport::Tls)]
    imap_security: Transport,
    #[arg(long)]
    smtp_host: String,
    #[arg(long, default_value_t = 465)]
    smtp_port: u16,
    #[arg(long, value_enum, default_value_t = Transport::Tls)]
    smtp_security: Transport,
    /// Login name [default: the email]
    #[arg(long)]
    username: Option<String>,
    /// Read the password from standard input instead of `MAILSPINE_PASSWORD`
    #[arg(long)]
    password_stdin: bool,
    #[arg(long, value_enum, default_value_t = Level::Approval)]
    permission: Level,
}

#[derive(Clone, Copy, ValueEnum)]
enum Level {
    /// Nothing is sent
    #[value(alias = "read_only")]
    ReadOnly,
    /// Each send waits for `sends approve`
    Approval,
    /// Sends go out without asking
    Full,
}

impl From<Level> for Permission {
    fn from(level: Level) -> Self {
        match level {
            Level::ReadOnly => Self::ReadOnly,
            Level::Approval => Self::Approval,
            Level::Full => Self::Full,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Transport {
    Tls,
    #[value(name = "starttls")]
    StartTls,
    #[value(name = "none")]
    Plain,
}

impl From<Transport> for Security {
    fn from(tls: Transport) -> Self {
        match tls {
            Transport::Tls => Self::Tls,
            Transport::StartTls => Self::StartTls,
            Transport::Plain => Self::None,
        }
    }
}

#[derive(Subcommand)]
enum MessagesCommand {
    /// One page of messages, newest first
    List {
        #[arg(long)]
        account: Option<String>,
        /// Folder name [default: the inbox]
        #[arg(long)]
        folder: Option<String>,
        #[arg(long, default_value_t = 25)]
        limit: u32,
        /// `next_cursor` of the previous page
        #[arg(long)]
        cursor: Option<String>,
    },
    /// One message with its content
    Read {
        id: i64,
        /// Also return the HTML body
        #[arg(long)]
        html: bool,
        /// Longest body returned, in characters
        #[arg(long, default_value_t = ReadOptions::default().max_chars)]
        max_chars: usize,
    },
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("body_source").required(true)))]
struct SendArgs {
    #[arg(long)]
    account: Option<String>,
    #[arg(long, required = true)]
    to: Vec<String>,
    #[arg(long)]
    cc: Vec<String>,
    #[arg(long)]
    bcc: Vec<String>,
    #[arg(long)]
    subject: String,
    /// Plain text body
    #[arg(long, group = "body_source")]
    body: Option<String>,
    /// File with the plain text body, or - for standard input
    #[arg(long, group = "body_source")]
    body_file: Option<PathBuf>,
    #[arg(long)]
    html_file: Option<PathBuf>,
    /// Engine id of the message this replies to
    #[arg(long)]
    reply_to: Option<i64>,
    /// Submitting the same key twice returns the first job
    #[arg(long)]
    idempotency_key: Option<String>,
}

#[derive(Subcommand)]
enum SendsCommand {
    List {
        #[arg(long)]
        account: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    Show {
        id: i64,
    },
    /// Approve a send held for approval and deliver it
    Approve {
        id: i64,
    },
    /// Reject a send held for approval, so it is never sent
    Reject {
        id: i64,
    },
    /// Queue a failed send again and deliver it
    Retry {
        id: i64,
        /// Also retry a send whose outcome is unknown, which may duplicate it
        #[arg(long)]
        resend_unknown: bool,
    },
}

pub async fn run(cli: Cli) -> Result<ExitCode> {
    let json = cli.json;
    let data_dir = match cli.data_dir {
        Some(dir) => dir,
        None => match std::env::var_os("MAILSPINE_DATA_DIR") {
            Some(dir) => dir.into(),
            None => std::env::var_os("HOME")
                .map(|home| Path::new(&home).join(".mailspine"))
                .ok_or_else(|| invalid("no data directory: pass --data-dir or set HOME"))?,
        },
    };
    let engine = Engine::open(&data_dir).await?;
    match cli.command {
        Command::Account(AccountCommand::Add(args)) => {
            let account = engine.add_account(new_account(args)?).await?;
            output::print(json, &account, output::account);
        }
        Command::Account(AccountCommand::List) => {
            output::print(json, &engine.accounts().await?, |a| output::accounts(a));
        }
        Command::Account(AccountCommand::Remove { account }) => {
            let id = resolve(&engine, Some(account)).await?;
            engine.remove_account(id).await?;
            output::print(json, &(), |()| format!("removed account {id}"));
        }
        Command::Account(AccountCommand::SetPermission { account, level }) => {
            let id = resolve(&engine, Some(account)).await?;
            let account = engine.set_permission(id, level.into()).await?;
            output::print(json, &account, output::account);
        }
        Command::Sync { account } => {
            let id = resolve(&engine, account).await?;
            output::print(json, &engine.sync(id).await?, output::report);
        }
        Command::Folders { account } => {
            let id = resolve(&engine, account).await?;
            output::print(json, &engine.folders(id).await?, |f| output::folders(f));
        }
        Command::Messages(MessagesCommand::List {
            account,
            folder,
            limit,
            cursor,
        }) => {
            let account_id = resolve(&engine, account).await?;
            let query = MessageQuery {
                account_id,
                folder,
                limit,
                cursor,
            };
            output::print(json, &engine.messages(query).await?, output::messages);
        }
        Command::Messages(MessagesCommand::Read {
            id,
            html,
            max_chars,
        }) => {
            let message = engine.message(id, ReadOptions { max_chars, html }).await?;
            output::print(json, &message, output::message);
        }
        Command::Send(args) => {
            let message = new_message(&engine, args).await?;
            let queued = engine.submit(message).await?;
            let job = engine.deliver(queued.id).await?;
            return Ok(delivered(json, &job));
        }
        Command::Sends(SendsCommand::List { account, limit }) => {
            let id = resolve(&engine, account).await?;
            output::print(json, &engine.sends(id, limit).await?, |j| output::jobs(j));
        }
        Command::Sends(SendsCommand::Show { id }) => {
            output::print(json, &engine.send(id).await?, output::job);
        }
        Command::Sends(SendsCommand::Approve { id }) => {
            engine.approve_send(id).await?;
            let job = engine.deliver(id).await?;
            return Ok(delivered(json, &job));
        }
        Command::Sends(SendsCommand::Reject { id }) => {
            output::print(json, &engine.reject_send(id).await?, output::job);
        }
        Command::Sends(SendsCommand::Retry { id, resend_unknown }) => {
            engine.retry_send(id, resend_unknown).await?;
            let job = engine.deliver(id).await?;
            return Ok(delivered(json, &job));
        }
        Command::Events { after, limit } => {
            output::print(json, &engine.events(after, limit).await?, |e| {
                output::events(e)
            });
        }
        Command::Serve => engine.run(shutdown()).await?,
    }
    Ok(ExitCode::SUCCESS)
}

fn delivered(json: bool, job: &SendJob) -> ExitCode {
    output::print(json, job, output::job);
    if matches!(job.status, SendStatus::Failed | SendStatus::Unknown) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn invalid(detail: impl Into<String>) -> Error {
    Error::Invalid(detail.into())
}

async fn resolve(engine: &Engine, account: Option<String>) -> Result<i64> {
    let accounts = engine.accounts().await?;
    let choices = || {
        accounts
            .iter()
            .map(|a| format!("{} ({})", a.id, a.email))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match account {
        Some(wanted) => accounts
            .iter()
            .find(|a| a.email == wanted || a.id.to_string() == wanted)
            .map(|a| a.id)
            .ok_or_else(|| Error::NotFound(format!("account {wanted}; accounts: {}", choices()))),
        None => match accounts.as_slice() {
            [only] => Ok(only.id),
            [] => Err(invalid("no accounts: connect one with `account add`")),
            _ => Err(invalid(format!("choose one with --account: {}", choices()))),
        },
    }
}

fn new_account(args: AddArgs) -> Result<NewAccount> {
    let password = if args.password_stdin {
        let mut input = String::new();
        std::io::stdin()
            .read_to_string(&mut input)
            .map_err(|e| invalid(format!("cannot read the password from standard input: {e}")))?;
        input.trim_end_matches(['\r', '\n']).to_owned()
    } else {
        std::env::var("MAILSPINE_PASSWORD").map_err(|_| {
            invalid("no password: set MAILSPINE_PASSWORD or pass --password-stdin and write it to standard input")
        })?
    };
    Ok(NewAccount {
        username: args.username.unwrap_or_else(|| args.email.clone()),
        email: args.email,
        name: args.name,
        password,
        imap: Server {
            host: args.imap_host,
            port: args.imap_port,
            security: args.imap_security.into(),
        },
        smtp: Server {
            host: args.smtp_host,
            port: args.smtp_port,
            security: args.smtp_security.into(),
        },
        permission: args.permission.into(),
    })
}

async fn new_message(engine: &Engine, args: SendArgs) -> Result<NewMessage> {
    let account_id = resolve(engine, args.account).await?;
    let text = match (args.body, args.body_file) {
        (Some(body), _) => body,
        (None, Some(path)) if path.as_os_str() == "-" => {
            let mut input = String::new();
            std::io::stdin()
                .read_to_string(&mut input)
                .map_err(|e| invalid(format!("cannot read the body from standard input: {e}")))?;
            input
        }
        (None, Some(path)) => read_file(&path)?,
        (None, None) => return Err(invalid("a body is required: --body or --body-file")),
    };
    let html = args.html_file.map(|path| read_file(&path)).transpose()?;
    Ok(NewMessage {
        account_id,
        to: args.to,
        cc: args.cc,
        bcc: args.bcc,
        subject: args.subject,
        text,
        html,
        reply_to_message: args.reply_to,
        idempotency_key: args.idempotency_key,
    })
}

fn read_file(path: &Path) -> Result<String> {
    std::fs::read_to_string(path)
        .map_err(|e| invalid(format!("cannot read {}: {e}", path.display())))
}

async fn shutdown() {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        tracing::error!("cannot listen for SIGTERM");
        return;
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
    tracing::info!("shutting down");
}

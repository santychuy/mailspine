//! Output: JSON for machines, compact text for people.

use std::fmt::Write;

use mailspine_core::model::{
    Account, AccountState, Address, Error, Event, Folder, Message, MessageSummary, Page, SendJob,
    SyncReport, Timestamp,
};
use serde::Serialize;

pub fn print<T: Serialize>(json: bool, value: &T, human: impl FnOnce(&T) -> String) {
    if json {
        println!(
            "{}",
            serde_json::to_string(value).expect("engine types serialize to JSON")
        );
    } else {
        println!("{}", human(value));
    }
}

pub fn error(json: bool, error: &Error) {
    eprintln!("error: {error}");
    if json {
        let kind = match error {
            Error::NotFound(_) => "not_found",
            Error::Invalid(_) => "invalid",
            Error::Auth(_) => "auth",
            Error::Network(_) => "network",
            Error::Protocol(_) => "protocol",
            Error::Storage(_) => "storage",
            Error::Denied(_) => "denied",
        };
        let detail = error.to_string();
        let message = detail
            .split_once(": ")
            .map_or(detail.as_str(), |(_, rest)| rest);
        println!(
            "{}",
            serde_json::json!({ "error": { "kind": kind, "message": message } })
        );
    }
}

fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let clean = |cell: &str| cell.replace(|c: char| c.is_control(), " ");
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|r| r.iter().map(|c| clean(c)).collect())
        .collect();
    let widths: Vec<usize> = (0..headers.len())
        .map(|i| {
            rows.iter()
                .map(|r| r[i].chars().count())
                .chain([headers[i].len()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |cells: &[String]| {
        let line: Vec<String> = cells
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{c:<w$}"))
            .collect();
        line.join("  ").trim_end().to_owned()
    };
    let head: Vec<String> = headers.iter().map(|h| (*h).to_owned()).collect();
    let mut out = line(&head);
    for row in &rows {
        out.push('\n');
        out.push_str(&line(row));
    }
    out
}

fn when(at: Option<Timestamp>) -> String {
    at.map_or_else(|| "never".into(), |t| t.to_string())
}

fn state(state: AccountState) -> &'static str {
    match state {
        AccountState::Ok => "ok",
        AccountState::AuthFailed => "auth_failed",
        AccountState::Error => "error",
    }
}

fn address(a: &Address) -> String {
    match &a.name {
        Some(name) => format!("{name} <{}>", a.email),
        None => a.email.clone(),
    }
}

fn addresses(list: &[Address]) -> String {
    list.iter().map(address).collect::<Vec<_>>().join(", ")
}

fn name<T: Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

pub fn accounts(list: &[Account]) -> String {
    if list.is_empty() {
        return "no accounts".into();
    }
    let rows: Vec<Vec<String>> = list
        .iter()
        .map(|a| {
            vec![
                a.id.to_string(),
                a.email.clone(),
                state(a.state).into(),
                name(a.permission),
                when(a.synced_at),
                a.last_error.clone().unwrap_or_default(),
            ]
        })
        .collect();
    table(
        &["ID", "EMAIL", "STATE", "PERMISSION", "SYNCED", "ERROR"],
        &rows,
    )
}

pub fn account(a: &Account) -> String {
    let mut out = format!(
        "id: {}\nemail: {}\nstate: {}\npermission: {}\nsynced: {}",
        a.id,
        a.email,
        state(a.state),
        name(a.permission),
        when(a.synced_at)
    );
    if let Some(error) = &a.last_error {
        let _ = write!(out, "\nerror: {error}");
    }
    out
}

pub fn folders(list: &[Folder]) -> String {
    let rows: Vec<Vec<String>> = list
        .iter()
        .map(|f| {
            let synced = if f.synced_at.is_some() {
                when(f.synced_at)
            } else {
                "never synced".into()
            };
            vec![
                f.name.clone(),
                f.role.map_or_default(name),
                f.total.to_string(),
                f.unread.to_string(),
                synced,
                f.last_error.clone().unwrap_or_default(),
            ]
        })
        .collect();
    table(
        &["FOLDER", "ROLE", "TOTAL", "UNREAD", "SYNCED", "ERROR"],
        &rows,
    )
}

pub fn report(r: &SyncReport) -> String {
    format!(
        "folders synced: {}\nfolders failed: {}\nmessages added: {}\nmessages removed: {}\nflags changed: {}",
        r.folders_synced, r.folders_failed, r.messages_added, r.messages_removed, r.flags_changed
    )
}

pub fn messages(page: &Page<MessageSummary>) -> String {
    let rows: Vec<Vec<String>> = page
        .items
        .iter()
        .map(|m| {
            vec![
                m.id.to_string(),
                if m.seen { " " } else { "*" }.into(),
                when(Some(m.date.unwrap_or(m.received_at))),
                addresses(&m.from),
                m.subject.clone().unwrap_or_default(),
            ]
        })
        .collect();
    let mut out = table(&["ID", "NEW", "DATE", "FROM", "SUBJECT"], &rows);
    if let Some(cursor) = &page.next_cursor {
        let _ = write!(out, "\nnext cursor: {cursor}");
    }
    out
}

pub fn message(m: &Message) -> String {
    let s = &m.summary;
    let mut out = format!(
        "id: {}\nfolder: {}\nfrom: {}\nto: {}\ncc: {}\ndate: {}\nsubject: {}",
        s.id,
        s.folder,
        addresses(&s.from),
        addresses(&s.to),
        addresses(&s.cc),
        when(Some(s.date.unwrap_or(s.received_at))),
        s.subject.clone().unwrap_or_default()
    );
    for a in &m.attachments {
        let _ = write!(
            out,
            "\nattachment: {} ({}, {} bytes)",
            a.name.as_deref().unwrap_or("unnamed"),
            a.content_type,
            a.size
        );
    }
    if let Some(text) = &m.text {
        let _ = write!(out, "\n\n{text}");
    }
    if let Some(html) = &m.html {
        let _ = write!(out, "\n\n--- html ---\n{html}");
    }
    if m.truncated {
        out.push_str("\n\n[truncated: raise --max-chars to read more]");
    }
    out
}

pub fn job(j: &SendJob) -> String {
    let mut out = format!(
        "send: {}\naccount: {}\nstatus: {}\nattempts: {}\nto: {}\nsubject: {}\nmessage id: {}\nsent copy: {}\nupdated: {}",
        j.id,
        j.account_id,
        name(j.status),
        j.attempts,
        j.recipients.join(", "),
        j.subject,
        j.message_id,
        name(j.sent_copy),
        j.updated_at
    );
    if let Some(approved) = j.approved_at {
        let _ = write!(out, "\napproved: {approved}");
    }
    if let Some(error) = &j.error {
        let _ = write!(out, "\nerror: {error}");
    }
    out
}

pub fn jobs(list: &[SendJob]) -> String {
    let rows: Vec<Vec<String>> = list
        .iter()
        .map(|j| {
            vec![
                j.id.to_string(),
                name(j.status),
                j.updated_at.to_string(),
                j.recipients.join(","),
                j.subject.clone(),
                j.error.clone().unwrap_or_default(),
            ]
        })
        .collect();
    table(
        &["ID", "STATUS", "UPDATED", "TO", "SUBJECT", "ERROR"],
        &rows,
    )
}

pub fn events(list: &[Event]) -> String {
    let rows: Vec<Vec<String>> = list
        .iter()
        .map(|e| {
            vec![
                e.id.to_string(),
                e.at.to_string(),
                e.account_id.to_string(),
                name(e.kind),
                e.data.to_string(),
            ]
        })
        .collect();
    table(&["ID", "AT", "ACCOUNT", "KIND", "DATA"], &rows)
}

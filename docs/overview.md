# Technical overview

Mailspine is in early development. Nothing has been released, and the interface can still change.

## Shape

Mailspine is a Cargo workspace with two crates:

- `mailspine-core`: the engine library. It owns accounts, sync, sending and events, and knows nothing about any UI.
- `mailspine`: the executable. It runs the engine as a service and provides the command line.

Agents, the CLI and future clients all use the same public interface. Our own clients get no private access.

## First version

The first version connects existing mailboxes over IMAP and SMTP. It is not a mail server and does not host addresses or domains.

An account is a host, port and security mode for IMAP and for SMTP, plus a username and password. Nothing in the engine is specific to one provider.

## What works today

Built from source, the `mailspine` command can:

- connect an account, after logging in to both of its servers
- sync folders and messages, and show per folder when it last synced and why it failed
- list and read messages, with bounded output
- send mail as a job you can inspect and retry, and save a copy to the Sent folder
- limit each account to read-only, to sends you approve one by one, or to full access
- record events for new mail, changes and sends
- run as a service (`mailspine serve`) that picks up new mail when the server announces it

Every command takes `--json`. The engine keeps its data in one SQLite file in a directory on your machine, and the command line works on that directory directly.

Not built yet: webhooks, MCP, attachment download, and finding an account's servers from its email address.

## What the engine promises

- **Sync health is visible.** An inbox never looks empty because sync failed silently.
- **Every send can be inspected.** It has a status, an error if it fails, and a retry. If the outcome is uncertain, the engine says so and does not send again on its own.
- **Permissions cover everything.** Read-only also applies to scheduled and background work. A new account starts at `approval`: nothing is sent until you approve it.
- **Responses are bounded.** One call can't flood an agent's context.
- **Message content is faithful.** HTML and multipart mail is parsed properly.
- **File access is confined.** Attachments stay inside a directory you choose.

## Roadmap

1. IMAP and SMTP accounts, running as a 24/7 service an agent can drive
2. Microsoft, Google, Yahoo and other providers with their own sign-in and approval
3. Desktop and mobile clients

## Versions

The version says how ready Mailspine is:

| Stage | Version | What you can expect |
|---|---|---|
| Alpha | `1.0.0-alpha.1` | Try it with a test account. Anything can change and data may be reset. |
| Beta | `1.0.0-beta.1` | Usable with a real account. Upgrades keep your data, but keep backups. |
| Stable | `1.0.0` | Safe to rely on. Breaking changes only come with a new major version. |

Nothing has been released yet. The first release will be an alpha.

## Still open

The network API that clients on other machines will use and the client technology are not decided yet. Decisions are recorded in [AGENTS.md](../AGENTS.md) as they are made.

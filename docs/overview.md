# Technical overview

Mailspine is in early development. This page describes the design we're building toward, not features you can use today.

## Shape

Mailspine is a Cargo workspace with two crates:

- `mailspine-core`: the engine library. It owns accounts, sync, sending and events, and knows nothing about any UI.
- `mailspine`: the executable. It runs the engine as a service and provides the command line.

Agents, the CLI and future clients all use the same public interface. Our own clients get no private access.

## First version

The first version connects existing mailboxes over IMAP and SMTP. It is not a mail server and does not host addresses or domains.

## What the engine promises

- **Sync health is visible.** An inbox never looks empty because sync failed silently.
- **Every send can be inspected.** It has a status, an error if it fails, and a retry. If the outcome is uncertain, the engine says so and does not send again on its own.
- **Permissions cover everything.** Read-only also applies to scheduled and background work.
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

The IMAP and SMTP libraries, the storage design, the public API and the client technology are not decided yet. Decisions are recorded in [AGENTS.md](../AGENTS.md) as they are made.

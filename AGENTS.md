# Mailspine

Open-source, agent-first email. The name means the backbone that agents and clients build on.
Two parts, in strict priority order:

1. **Core engine** (the product). A headless server that owns everything needed to receive and send email. No UI. An agent must be able to operate an inbox end to end through it.
2. **Clients** (consumers). Our own desktop and mobile email clients, built later on the engine's public interface. They are clients among many; anyone can build their own.

The product goal is an open alternative to clients like Spark and Superhuman: the engine is free and open, and anyone can build a desktop or mobile client on it.

## Philosophy

- **Engine first.** The engine is the primary focus and where design effort goes. When engine and UI needs conflict, the engine wins.
- **Primitives, not features.** Build small, composable building blocks (accounts, mailboxes, messages, send, webhooks) that solve the problem of spinning up and running an email server. Higher-level behavior is composed on top, not baked in.
- **Headless by design.** Every capability is reachable without a UI. If a human can do it in a client, an agent can do it through the engine.
- **Agents have full control.** The goal is to hand an agent a tool that connects an email account so it can read, send, manage, and automate any inbox.
- **Automation is first-class.** Webhooks and events exist so external systems and agents can react to mail without polling.
- **The engine is UI-agnostic.** The engine never depends on, or knows about, any UI. Our UI uses only the same public interface available to third parties, with no private back doors.

## How we stand out

We differentiate by execution, not by a new idea. Every individual feature (MCP, skills, scoped permissions, approvals, webhooks, a Rust binary) already exists in some project. Nobody ships them together as one small, MIT, fully headless Rust engine that clients can also be built on, so reliability and care are the product.

## Requirements learned from existing tools

These are the failures users report in comparable projects. Each one is a requirement for the MVP:

- **Sync health is always visible.** Never show an empty inbox when sync has silently failed. Expose freshness and errors per account and folder.
- **Every send is an inspectable job.** It has a status, an error when it fails, and a retry. An uncertain outcome is reported as uncertain, never silently re-sent.
- **Permissions gate everything, including background work.** Read-only means nothing leaves: scheduled and resumed jobs obey the same permissions as direct calls.
- **Responses are bounded.** Pagination, field selection, and size limits, so one call cannot flood an agent's context.
- **Message content is faithful.** HTML and multipart mail is parsed and returned properly, never as placeholder text.
- **File access is confined.** Attachment upload and download stay inside an explicit directory and can never read arbitrary host paths.

## What the engine must enable

- Set up and run the server with everything required to receive and send email
- Connect email accounts
- Read and manage inboxes
- Send email
- Register webhooks and subscribe to events
- Be driven entirely by an agent

## Guidance for agents working in this repo

- Default to engine work. Do not add UI concerns, assumptions, or dependencies to the engine.
- Before adding something, ask whether it is a primitive or a feature. Features belong in a client or a layer above the core.
- Anything the UI needs that the engine lacks is a gap in the engine's public interface. Fix it there, publicly.
- This is a public project meant to be published and maintained long-term: favor clear, stable, documented interfaces over clever internals.

## Repository layout

A Cargo workspace. Dependencies point inward: the executable depends on the engine, never the reverse.

- `crates/mailspine-core`: the engine library. Accounts, sync, sending, events. No command line, HTTP or UI code.
- `crates/mailspine`: the `mailspine` executable. Runs the engine as a service and provides the command line.
- `rules/`: our own lint rules, one ast-grep YAML file each. `rule-tests/` holds the cases for each rule. `sgconfig.yml` points ast-grep at both.
- `scripts/`: helpers that a workflow and a person both run.
- `docs/overview.md`: the public technical overview. Keep it in step with Decisions below.
Add a new crate only when a real boundary appears (for example a second consumer of the same code), not in advance.

## Development

Tools are pinned: the Rust toolchain in `rust-toolchain.toml`, other tools in `mise.toml`. Run `mise install` once; it also installs the Git hooks.

- `cargo test -p <crate>`: the tests for the crate you changed. This is the everyday command.
- `mise run lint`: Clippy.
- `mise run check`: the full pull request gate (formatting, our own lint rules, Clippy, all tests, dependency policy). CI runs it; run it locally only to reproduce a CI failure or after a change that cuts across crates.
- `mise run fmt`: format the code.
- `mise run dev`: run the executable with debug logs.
- `cargo run -p mailspine -- <command>`: drive the engine. `--help` lists the commands; the data directory is `~/.mailspine` or `MAILSPINE_DATA_DIR`.

### What runs where

Fast, free checks run locally. Heavy work runs in CI, which is the only gate that counts: hooks can be skipped, and outside contributors may not have them.

| When | What runs | Where |
|---|---|---|
| While working | Tests for the crate you changed, and running the affected path | You |
| Commit | Commit message, formatting, our own lint rules | Git hook |
| Push | Clippy | Git hook |
| Pull request | `mise run check`, and the title as a Conventional Commit | CI |
| Pull request that changes `Cargo.lock`, and daily | Known vulnerabilities (`mise run advisories`) | CI |
| Push to `main` | `mise run check`, and the tests on macOS | CI |
| Release, started by the maintainer | Version, tag, and release notes | CI |

- **Do not repeat what a later stage covers.** Test what you changed, let the hooks do their part, and leave the full suite to CI.
- **A change is done when CI is green.**
- **Hooks stay fast.** Commit hooks never compile. If the push hook becomes slow enough that people want to skip it, move that check to CI only.
- **A check that can fail without a code change does not block pull requests.** It runs on a schedule.

### Releases

The maintainer starts a release and picks its stage. Everything else is automatic: `gh workflow run release.yml -f stage=alpha`, or the Release workflow on GitHub.

- **Never pick or edit a version by hand.** The workflow works it out from the tags and commits. `scripts/next-version.sh alpha` previews it.
- **The Git tag is the version.** `Cargo.toml` stays at `0.0.0`.
- **Agents do not start a release** unless the maintainer asks for it.
- **The maintainer decides when the stage changes:**
  - Alpha: receiving, reading, and sending work end to end, and sync errors are visible.
  - Beta: upgrades keep user data, and it has run unattended for weeks on real accounts.
  - Stable: no known bug that loses data, sends twice, or exposes credentials.

What each stage promises to users is in `docs/overview.md`.

### Enforced and unenforced rules

Rules the tools enforce:

- **No `unsafe`**, and no `.unwrap()` outside tests. Handle the error or use `.expect("why this cannot fail")`.
- **Clippy pedantic is on and warnings fail the check.** To relax a lint, change it in the root `Cargo.toml` with a one-line reason. Do not scatter `#[allow]` through the code.
- **Dependencies must be permissively licensed.** `deny.toml` lists the allowed licenses, and `cargo deny` rejects everything else. Never add a license to the list to make a dependency pass without the owner's approval.

- **Commit messages follow [Conventional Commits](https://www.conventionalcommits.org).** A commit-msg hook rejects anything else. Format: `type(optional scope): summary`, with type one of `feat`, `fix`, `docs`, `test`, `refactor`, `perf`, `style`, `build`, `ci`, `chore`, `revert`. Add `!` before the colon for a breaking change. Git's default revert message is rejected: write `revert: ...` yourself.
- **Committed code is formatted and follows our own lint rules.** A pre-commit hook checks both.
- **Do not bypass the hooks** (`--no-verify`, `LEFTHOOK=0`) without the owner's approval.

Rules the tools cannot enforce:

- Declare shared dependencies once under `[workspace.dependencies]` in the root `Cargo.toml` and inherit them in crates. Do not add a dependency for a few lines of code.
- Check a library's current documentation before using its API. Do not rely on memory.
- A change in behavior comes with a test that meets the bar in Testing below.
- Record a decision in this file when it is made. Do not commit research reports.

### Our own lint rules

When a bad pattern shows up, in review or in an agent's work, turn it into a rule so it cannot come back. A sentence in this file is a request; a lint is a guarantee.

- **A banned function or macro** goes in `clippy.toml` (`disallowed-methods`, `disallowed-macros`) with a `reason`.
- **Any other code shape** is an ast-grep rule: one YAML file in `rules/`, plus a file in `rule-tests/` listing code that must pass and code that must be flagged. `mise run check` runs the cases and then scans the code.
- **Write the `message` for the agent that will hit it:** what is wrong and what to do instead.
- **Keep rules narrow.** ast-grep matches syntax, not types. A rule that flags correct code gets fixed or removed.
- **Do not suppress a rule** without the owner's approval.

## Run and observe

Whoever changes this project, agent or human, must be able to run it and see what it did. A change is not finished because it compiles: run the affected path and read the result.

- **Run it.** `mise run dev` runs the executable with debug logs. Start anything long-lived in its own terminal pane and read that pane's output, rather than blocking your own shell. The maintainer works in Rex, so use `rex` to open the pane and `rex capture` to read it; without a multiplexer, run it in the background with stderr redirected to a file.
- **Read the logs.** Logs go to stderr; stdout is kept for command output.
  - `MAILSPINE_LOG` sets what is logged, with the same syntax as `RUST_LOG`: `debug`, or per module such as `mailspine_core=trace,info`. The default is `info`.
  - `MAILSPINE_LOG_FORMAT=json` prints one JSON object per line, with the source file and line. Use it when you need to filter or parse.
- **Make new work observable.** Log with `tracing`, at the point where the thing happens, with structured fields (`account_id`, `folder`, `uid`, counts, durations) rather than values baked into the message. Every capability needs a real way to exercise it, such as a command or an API call. If you cannot observe what your change does, add the observability first.
- **Never log secrets or mail content.** No passwords, tokens, message bodies, or attachment data. Log identifiers, sizes, and counts.
- **Report what you saw.** Before handing work over: the tests for what you changed pass, and you ran the affected path and read its output. Say what you ran and what it showed. If you could not run something, say that instead.

## Testing

Few tests, each one earning its place. The aim is confidence that the engine works, not a high test count. If the `test-audit` skill is available, load it before writing, changing, or reviewing tests; it is the full version of this bar.

Before adding a test, answer four questions. If one has no answer, do not add it yet:

1. What observable behavior or contract does it protect?
2. What realistic regression would make it fail?
3. Why does an existing test not already catch that? Each contract has one owner, at the strongest boundary. Extend a table of cases instead of writing a near-duplicate.
4. Does it need a hook in production code that no production caller needs? If so, test at the real boundary instead.

### Where tests live

Each contract is tested once, in the layer that owns it:

| Layer | Location | Owns | Talks to |
|---|---|---|---|
| Engine tests (the default) | `crates/mailspine-core/tests/it/` | What the engine promises through its public API: sync, send outcomes, permissions, events, restart behavior | A scripted fake mail server on `127.0.0.1` and a temporary database |
| Unit tests | `#[cfg(test)] mod tests` in the same file | Pure logic with many input shapes, such as parsing, as one table of cases | Nothing |
| CLI tests | `crates/mailspine/tests/it/` | What only the command line adds: arguments, output shape, exit codes | The built binary, through `CARGO_BIN_EXE_mailspine` |
| Real-server tests | Same folders, marked `#[ignore]` | That the fake behaves like a real IMAP/SMTP server. A handful at most | A real server in a container (which one is open) |

- **Start with an engine test.** Drop to a unit test only when the logic is pure and the list of cases is long. Do not repeat an engine contract in the CLI tests.
- **One test target per crate.** Tests are modules under `tests/it/main.rs`, with shared helpers as ordinary modules beside them. Cargo compiles every file directly under `tests/` as a separate program, which slows builds and scatters helpers.
- **The fake mail server is the shared test helper.** It is a scripted listener that replays a conversation, so a test can produce what a real server will not produce on demand: a dropped connection after `DATA`, a rejected recipient, a sync that fails halfway. Fake only the outside world (network, clock, disk location), never the engine's own parts.
- **Tests are fast and independent.** No real sleeping: pause the clock (`#[tokio::test(start_paused = true)]`) for retries and timeouts. No network beyond localhost. Each test gets its own port and temporary directory, so tests run in parallel.
- **`mise run check` never needs Docker or a real account.** Real-server tests run separately. Tests against live providers are never part of the check.

### Rules

- **A test survives a refactor that preserves behavior.** If it would break, it is testing the implementation: move it to the boundary.
- **No tests that restate the code:** asserting constants or declared flags, mocks that implement the behavior being asserted, or expected values produced by the code under test.
- **A bug fix gets one regression test** that failed before the fix, in the layer that owns the bug. Do not replay it at every layer.
- **Skip tests for trivial glue.** Configuration and wiring are verified by running the project.
- **Doc tests are examples, not a test layer.** Use one only where a public API needs a compiled example.
- **No coverage target.** A percentage rewards test count, which is the opposite of the aim.
- **No test dependency until a test needs it.** `cargo test` is the runner. A flaky test is fixed, not retried.

## Minimal solutions, verified recommendations

Solve the real problem with the least that works. Every dependency, tool, and abstraction is something this project maintains for years, so each one has to earn its place.

- **Build the minimal functional part.** Write what the problem needs today. No layers, options, or flexibility for needs that have not appeared.
- **Add a dependency or tool only when it is needed.** If a small amount of our own code does the job, write it. Take a dependency when it solves a real, current problem that would be costly or risky to build ourselves, such as a protocol, cryptography, or parsing.
- **Verify before recommending.** Do not propose adopting something from memory or from a first impression. Check it against these criteria first, and say what you checked:
  1. It solves a problem we have now, and nothing already in the project does.
  2. It is actively maintained and used by real projects.
  3. Its license passes `deny.toml`.
  4. Its upkeep is low: stable Rust, no pinned nightly compiler, little configuration.
  5. You tried it, on this project or a throwaway copy, and saw it work.
- **Label what is unverified.** An option you have not checked is an option, not a recommendation. Say so plainly, so the owner does not plan around something that later falls away.

Example: for writing our own lint rules, Dylint and ast-grep were both put on the table before either had been checked. Checking showed that Dylint needs a pinned nightly compiler and that projects rarely need what it adds, while ast-grep passed a hands-on test on this repository. Only ast-grep was added.

## Unsolicited writing

Do not write text nobody asked for. Models tend to fill source files with comments that explain the solution, give examples of it, or claim it is validated. That text proves nothing. Whether an implementation is good is measured by deterministic checks: tests, lints, `mise run check`, and evals. Never by prose.

- **No comments in source code by default.** Names and structure carry the meaning.
- **Write a comment only when it gives important context the code cannot show:** why a non-obvious choice was made, a protocol or provider quirk, a constraint a later change would otherwise break. One line where possible.
- **Never write a comment that** restates what the code does, narrates the change ("added", "fixed", "now handles"), gives examples to explain the solution, or asserts correctness ("validated", "safe", "handles all cases"). If something needs proving, write the check.
- **Public API docs are the one exception.** A short doc comment on a public item of `mailspine-core` is part of the interface: what it does and what a caller must know, nothing more.

## Decisions

- **The engine is written in Rust.**
- **Connect existing accounts.** The engine connects mailboxes people already have. Onboarding must be simple for an ordinary user.
- **MVP: IMAP and SMTP only.** A working engine that connects any IMAP/SMTP account (for example Namecheap Private Email) to receive, read, and send mail, runs as a 24/7 service on any machine, and can be driven by an agent. The MVP builds the foundational layers the later connectors plug into.
- **Roadmap, after the MVP:** Microsoft/Outlook, Google, Yahoo, and other providers whose access depends on that provider's own sign-in and approval rather than on us.
- **Follow provider terms.** Use the compliant route for Google and Microsoft. No workarounds that dodge their rules.
- **Agents and humans have equal control.** Everything the engine can do is reachable by an agent and by a person, transparently. The interfaces are MCP, skills, and a CLI.
- **Built for agents first.** Humans still need to read and act on mail, so offering desktop and mobile UIs is our job as a project, later, on top of the engine.
- **Client technology is undecided** and must not block or shape engine work.
- **Fast checks run locally, heavy checks run in CI, and CI decides what merges.** See What runs where.
- **Three stages toward 1.0: alpha, beta, stable.** Versions are automatic, and the maintainer picks the stage. See Releases.
- **Linux on pull requests, macOS on `main`.** Windows is not tested yet.
- **Not used, on purpose:** coverage targets, benchmarks, semver checks, and merge queues.
- **Our own lint rules use Clippy's ban lists and ast-grep.** Dylint only if a rule ever needs type information.
- **Accounts are generic.** An account is a host, port and security mode for IMAP and for SMTP, plus a username and password. The engine has no provider-specific code. A connection without TLS is accepted only to a loopback address.
- **Libraries, chosen by a hands-on trial against Dovecot and Mailpit:** `async-imap` for IMAP, the low-level connection of `lettre` for SMTP, `mail-parser` and `mail-builder` for messages, `rusqlite` with bundled SQLite for storage, and `rustls` with aws-lc-rs and the operating system's root certificates. `io-imap` is the fallback if `async-imap` holds sync back.
- **Do not enable `rustls-platform-verifier`, `webpki-roots` or lettre's `builder` feature.** Each pulls a license that `deny.toml` rejects.
- **The engine does not trust a library's success on its own.** An IMAP command counts as done only when its tagged OK was read, every network wait has our own timeout, and a connection is dropped after any error. The trial showed both mail libraries can otherwise hang forever or report a cut-short answer as complete.
- **One SQLite file in the data directory holds everything,** raw messages included. The account password is in it too for now, readable only by its owner; it moves to the operating system keychain before beta.
- **The command line works directly on the data directory.** The service and every other command share the database, so nothing needs a network API yet. An HTTP API comes before the first client that cannot share a directory.
- **A send is all or nothing.** If the server rejects any recipient, nothing is sent. A send whose outcome is unknown is retried only when the caller asks for exactly that.
- **Each account has one permission level: `read_only`, `approval` or `full`.** Reading and syncing are always allowed. The level gates sending: refused, held until the owner approves, or sent. A new account starts at `approval`.
- **Permissions are decided in `permissions.rs` and enforced where the effect happens.** The check runs in the same transaction as the action, when a send is submitted and again when delivery starts, so a queued send obeys a level that was tightened later: it fails and is not released when the level is loosened again. Code that transmits takes a `Permit` that only `permissions.rs` can create. A new operation that changes a mailbox adds an `Action` there.
- **The owner is whoever has the command line.** Changing a level, approving or rejecting a send, and adding or removing an account are owner operations. An interface meant for agents, such as MCP, must not expose them. Per-caller tokens come with the HTTP API.

## Status

Pre-alpha. The engine connects a generic IMAP/SMTP account, syncs folders and messages, reads messages, sends through inspectable jobs, gates sends by account permission, records events, and runs as a service that reacts to new mail. It has been run end to end against a local Dovecot and Mailpit, and against a Namecheap Private Email mailbox.

Still missing for alpha: webhooks, MCP, attachment download, and finding an account's servers from its email address.

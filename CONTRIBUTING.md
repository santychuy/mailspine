# Contributing

Mailspine is at an early stage and the design is still moving. For anything bigger than a small fix, please open an issue first so we can agree on the approach.

## Setup

You need [rustup](https://rustup.rs) and [mise](https://mise.jdx.dev).

```sh
mise install            # pinned tools and Git hooks
cargo test -p <crate>   # tests for the crate you changed
mise run dev            # run it with debug logs
```

Git hooks check your commit message, formatting and lints. CI runs everything else on your pull request. To reproduce a CI failure, use `mise run check`.

## Pull requests

- Keep each one to a single change.
- Write the title as a [Conventional Commit](https://www.conventionalcommits.org), for example `fix(sync): resume after a dropped connection`. It becomes the commit message on `main`.
- Say what you ran and what you saw.
- Add a test only when it protects behavior someone relies on. [AGENTS.md](AGENTS.md) has the full testing and code rules, for people and agents alike.

## Using AI

You can use AI to write code; this project does too. You need to understand the change, have run it, and be able to explain it.

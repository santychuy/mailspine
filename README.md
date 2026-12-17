# Mailspine

Connect your email to an agent, and let it read, send and automate your inbox.

Mailspine is an open-source email engine. It runs on your own machine or server, connects to the email account you already have, and stays on 24/7. It doesn't need a UI: whatever you can do with your inbox, your agent can do too.

I'm building it because connecting an agent to your inbox costs more than it should. The engine is the main piece. Later I want to build desktop and mobile clients on top of it, using the same interface that's open to everyone, so you can build your own too.

## What comes first

- Connect any account that supports IMAP and SMTP
- Read, send and reply to email
- Tell your other tools when something happens, through webhooks
- Give you and your agent the same control, through a CLI, MCP and skills

Google, Microsoft and other providers come after that.

## Learn more

- [Technical overview](docs/overview.md): how it's built, what it promises and what's still open
- [Contributing](CONTRIBUTING.md): how to set it up and send a change
- [Security](SECURITY.md): how to report a vulnerability

## License

[MIT](LICENSE)

//! The Mailspine engine.
//!
//! Everything that makes an inbox operable lives here: accounts, sync, sending
//! and events. This crate has no command line, HTTP server or UI of its own;
//! those are thin layers in other crates that call into it.

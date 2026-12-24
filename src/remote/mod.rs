//! Remote control (self-hosted MCP and phone web UI): who is let in. Threat: whoever gets in can record the screen and
//! microphone, so every check here fails closed. Tokens, codes and cookies are never logged or put in error strings.

mod api;
mod assets;
pub mod guard;
pub mod limit;
mod mcp;
pub mod server;
pub mod store;

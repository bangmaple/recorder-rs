//! Linux-only backends behind the `platform` facades (portal client, restore-token store).
pub mod lock;
pub mod outputs;
pub mod portal;
pub mod shortcuts;
pub mod token_store;
pub mod pw_stream;
pub mod tray;

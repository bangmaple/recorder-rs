pub mod settings;
pub mod i18n;
pub mod engine;
pub mod capture;
pub mod audio;
pub mod videos;
pub mod editor;
pub mod videos_state;
pub mod control;
#[cfg(any(feature = "mcp", feature = "remote"))]
pub mod mcp_tools;
pub mod meeting;
pub mod update;
pub mod transcript;
pub mod workflow;
pub mod games;
pub mod platform;
pub mod app;

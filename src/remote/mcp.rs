//! `/mcp`: the shared MCP tools over stateless Streamable HTTP, answered by the app behind `Gate`. Every request runs
//! as `Caller::Agent`, so start and delete still need the click on the PC.

use crate::control::{Gate, Reply, Request};
use crate::mcp_tools::{Backend, RecorderMcp};
use hyper::body::Bytes;
use http_body_util::{combinators::BoxBody, Full};
use rmcp::transport::streamable_http_server::{session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// The gate, and the name of the token the request came with.
struct GateBackend(Arc<dyn Gate>, String);

impl Backend for GateBackend {
    fn call(&self, req: Request, cancel: Arc<AtomicBool>) -> Result<Reply, String> {
        Ok(self.0.call_network(&self.1, req, &cancel))
    }
    fn videos_dir(&self) -> PathBuf {
        self.0.videos_dir()
    }
    fn settings_json(&self) -> serde_json::Value {
        self.0.settings_json()
    }
    fn read(&self, req: &Request) {
        self.0.read(&self.1, req)
    }
}

/// `host` and `origin` are the ones the server's own checks have passed; rmcp checks them again. Dropping the returned
/// future (client gone, device removed, server stopping) cancels the tool call, which turns the gate's `gone` true.
pub(super) async fn handle(
    gate: Arc<dyn Gate>,
    token: String,
    req: hyper::Request<Full<Bytes>>,
    host: String,
    origin: String,
    max_body: usize,
) -> hyper::Response<BoxBody<Bytes, Infallible>> {
    let backend: Arc<dyn Backend> = Arc::new(GateBackend(gate, token));
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_allowed_hosts([host])
        .with_allowed_origins([origin])
        .enforce_origin_validation()
        .with_max_request_body_bytes(max_body);
    // no sessions in stateless mode: a service per request follows a changed public name at once
    StreamableHttpService::new(move || Ok(RecorderMcp::with_backend(backend.clone())), Arc::new(LocalSessionManager::default()), config).handle(req).await
}

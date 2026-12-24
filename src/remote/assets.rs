//! The phone page (`web/dist`), embedded by `build.rs`. Exact names only: the filesystem is never touched.

include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

/// Content type and bytes of the file served at `path`.
pub fn get(path: &str) -> Option<(&'static str, &'static [u8])> {
    let path = if path == "/" { "/index.html" } else { path };
    let &(name, bytes) = FILES.iter().find(|f| f.0 == path)?;
    let kind = match name.rsplit_once('.').map(|(_, ext)| ext) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        _ => "application/octet-stream",
    };
    Some((kind, bytes))
}

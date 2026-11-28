//! The web UI, compiled into the binary.
//!
//! `build.rs` lists the files under `ui/`; they are served under
//! `/assets/…` (and `index.html` at `/`). With `--ui-dir` the files are read
//! from disk on every request instead, which makes working on the UI a
//! matter of saving and reloading.

use crate::app::App;
use crate::error::ApiError;
use crate::http::{Request, Response};
use finales_core::crypto::{hex_encode, sha256};
use std::borrow::Cow;

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

/// Everything is loaded from this origin; nothing inline, nothing foreign.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; \
                                       object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webmanifest" => "application/manifest+json",
        "bpmn" | "xml" => "application/xml",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The first heading of a Markdown document.
fn title_of(text: &str) -> &str {
    text.lines().find_map(|line| line.strip_prefix("# ")).map_or("Untitled", str::trim)
}

/// The pages of the guide: `[{id, title}]`, in reading order.
pub fn guide_index() -> finales_core::Json {
    finales_core::Json::Arr(
        GUIDE
            .iter()
            .map(|(id, group, text)| finales_core::obj! { "id" => *id, "group" => *group, "title" => title_of(text) })
            .collect(),
    )
}

/// One page of the guide, as Markdown.
pub fn guide_page(id: &str) -> Option<finales_core::Json> {
    GUIDE.iter().find(|(known, _, _)| *known == id).map(|(id, group, text)| {
        finales_core::obj! { "id" => *id, "group" => *group, "title" => title_of(text), "markdown" => *text }
    })
}

pub fn embedded(path: &str) -> Option<&'static [u8]> {
    EMBEDDED.iter().find(|(name, _)| *name == path).map(|(_, bytes)| *bytes)
}

fn listed(dir: &std::path::Path, prefix: &str, found: &mut Vec<(String, Vec<u8>)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        let path = entry.path();
        if path.is_dir() {
            listed(&path, &format!("{name}/"), found);
        } else if let Ok(bytes) = std::fs::read(&path) {
            found.push((name, sha256(&bytes).to_vec()));
        }
    }
}

/// The service worker. The server puts two constants in front of the
/// script: the paths of the interface's files, and a version that changes
/// when any of them does. With them an installed app keeps everything it
/// needs to start without the network, and replaces it after an update.
pub fn service_worker(app: &App, req: &Request) -> Result<Response, ApiError> {
    let missing = || ApiError::not_found("Not Found");
    let (script, mut files) = match &app.config.ui_dir {
        Some(dir) => {
            let mut found = Vec::new();
            listed(dir, "", &mut found);
            (std::fs::read(dir.join("sw.js")).map_err(|_| missing())?, found)
        }
        None => (
            embedded("sw.js").ok_or_else(missing)?.to_vec(),
            EMBEDDED.iter().map(|(name, bytes)| (name.to_string(), sha256(bytes).to_vec())).collect(),
        ),
    };
    files.sort();
    let mut fingerprint = Vec::new();
    let mut paths = Vec::new();
    for (name, hash) in &files {
        // The worker itself and the API reference are not part of the app.
        if name == "sw.js" || name == "docs.html" {
            continue;
        }
        fingerprint.extend_from_slice(name.as_bytes());
        fingerprint.extend_from_slice(hash);
        paths.push(finales_core::Json::from(if name == "index.html" {
            "/".to_string()
        } else {
            format!("/assets/{name}")
        }));
    }
    let version = hex_encode(&sha256(&fingerprint))[..12].to_string();
    let mut body =
        format!("const VERSION = \"{version}\";\nconst ASSETS = {};\n", finales_core::Json::Arr(paths).to_compact())
            .into_bytes();
    body.extend_from_slice(&script);
    let etag = format!("\"{}\"", &hex_encode(&sha256(&body))[..20]);
    if req.header("if-none-match") == Some(etag.as_str()) {
        return Ok(Response::bytes(304, content_type("sw.js"), Vec::new()).header("etag", etag));
    }
    Ok(Response::bytes(200, content_type("sw.js"), body).header("etag", etag).header("cache-control", "no-cache"))
}

pub fn serve(app: &App, path: &str, req: &Request) -> Result<Response, ApiError> {
    let missing = || ApiError::not_found("Not Found");
    let bytes: Cow<'static, [u8]> = match &app.config.ui_dir {
        // The HTTP layer has already refused paths containing "..".
        Some(dir) => Cow::Owned(std::fs::read(dir.join(path)).map_err(|_| missing())?),
        None => Cow::Borrowed(embedded(path).ok_or_else(missing)?),
    };
    let etag = format!("\"{}\"", &hex_encode(&sha256(&bytes))[..20]);
    if req.header("if-none-match") == Some(etag.as_str()) {
        return Ok(Response::bytes(304, content_type(path), Vec::new()).header("etag", etag));
    }
    let mut response = Response::bytes(200, content_type(path), bytes.into_owned())
        .header("etag", etag)
        // Always revalidate: a new server version must not run with a
        // stale script.
        .header("cache-control", "no-cache");
    if path.ends_with(".html") {
        response = response.header("content-security-policy", CONTENT_SECURITY_POLICY);
    }
    Ok(response)
}

//! Routes for what goes beyond brokering and processes: attachments and
//! notes, the work of human tenants, run records and replay, the NOMAD
//! export, and branding.

use crate::access;
use crate::api::{admin, body, flag, ok, optional_body, request_row, tenant_names, text_param, uuid, Reply};
use crate::app::App;
use crate::blobs::Stored;
use crate::broker;
use crate::entities::*;
use crate::error::ApiError;
use crate::formgen::{self, Purpose};
use crate::http::{Request as HttpRequest, Response};
use crate::market;
use crate::nomad;
use crate::process::{self, Work};
use crate::record;
use crate::store::Db;
use finales_core::crypto::uuid7;
use finales_core::{obj, Json, Map, Timestamp, ToJson};
use std::collections::VecDeque;

const MAX_ATTACHMENT: usize = 30 * 1024 * 1024;
/// The chunk size clients are told to use for uploads in parts. A chunk
/// is one request body, so it must stay under the limit for those.
const UPLOAD_CHUNK: usize = 8 * 1024 * 1024;
const TARGETS: [&str; 6] = ["task", "instance", "request", "note", "form", "none"];

// ----------------------------------------------------------------- branding

/// What an administrator can change about the look, with its defaults.
pub fn branding(db: &Db) -> Json {
    let stored = db.meta_value("branding").and_then(Json::as_object).cloned().unwrap_or_default();
    let text = |key: &str, default: &str| stored.get(key).and_then(Json::as_str).unwrap_or(default).to_string();
    obj! {
        "name" => text("name", "finales"),
        "tagline" => text("tagline", "Research requests and business processes, brokered in one place."),
        "accent" => stored.get("accent").and_then(Json::as_str),
        "logo" => stored.get("logo").and_then(Json::as_str),
        "notice" => text("notice", ""),
        "android_package" => stored.get("android_package").and_then(Json::as_str),
        "android_fingerprints" => stored.get("android_fingerprints").cloned().unwrap_or_else(|| Json::Arr(Vec::new())),
    }
}

/// A SHA-256 certificate fingerprint as Android prints it: 32 pairs of
/// hexadecimal digits with colons between them.
fn is_fingerprint(text: &str) -> bool {
    let pairs: Vec<&str> = text.split(':').collect();
    pairs.len() == 32 && pairs.iter().all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_package_name(text: &str) -> bool {
    text.len() <= 200
        && text.contains('.')
        && text.split('.').all(|part| {
            part.starts_with(|c: char| c.is_ascii_alphabetic())
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// The statement that lets an Android app built around this site (a
/// Trusted Web Activity) open it without the browser's address bar. It
/// is served only once an administrator has named the app.
pub fn asset_links(db: &Db) -> Option<Json> {
    let brand = branding(db);
    let package = brand.str_at("android_package")?;
    let fingerprints = brand["android_fingerprints"].as_array().filter(|list| !list.is_empty())?;
    Some(Json::Arr(vec![obj! {
        "relation" => vec!["delegate_permission/common.handle_all_urls"],
        "target" => obj! {
            "namespace" => "android_app",
            "package_name" => package,
            "sha256_cert_fingerprints" => Json::Arr(fingerprints.clone()),
        },
    }]))
}

fn is_colour(text: &str) -> bool {
    text.len() == 7 && text.starts_with('#') && text[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn set_branding(db: &mut Db, value: &Json) -> Result<(), ApiError> {
    let mut stored = Map::new();
    for (key, limit) in [("name", 40), ("tagline", 160), ("notice", 400)] {
        if let Some(text) = value.str_at(key).map(str::trim).filter(|t| !t.is_empty()) {
            if text.chars().count() > limit {
                return Err(ApiError::invalid(&["body", key], format!("use at most {limit} characters")));
            }
            stored.insert(key, Json::from(text));
        }
    }
    if let Some(accent) = value.str_at("accent").filter(|a| !a.is_empty()) {
        if !is_colour(accent) {
            return Err(ApiError::invalid(&["body", "accent"], "give the colour as #rrggbb"));
        }
        stored.insert("accent", Json::from(accent.to_ascii_lowercase()));
    }
    if let Some(logo) = value.str_at("logo").filter(|l| !l.is_empty()) {
        // An image as a data URL. It is only ever shown through <img>,
        // where an SVG cannot run scripts.
        let allowed = [
            "data:image/png;base64,",
            "data:image/jpeg;base64,",
            "data:image/webp;base64,",
            "data:image/svg+xml;base64,",
        ];
        if !allowed.iter().any(|prefix| logo.starts_with(prefix)) {
            return Err(ApiError::invalid(&["body", "logo"], "the logo must be a PNG, JPEG, WebP or SVG image"));
        }
        if logo.len() > 300_000 {
            return Err(ApiError::invalid(&["body", "logo"], "the logo is too large; keep it under 200 kB"));
        }
        stored.insert("logo", Json::from(logo));
    }
    if let Some(package) = value.str_at("android_package").map(str::trim).filter(|p| !p.is_empty()) {
        if !is_package_name(package) {
            return Err(ApiError::invalid(
                &["body", "android_package"],
                "give the app's package name, as in org.example.lab",
            ));
        }
        let given: Vec<String> = match value.get("android_fingerprints") {
            Some(Json::Arr(list)) => {
                list.iter().filter_map(Json::as_str).map(|f| f.trim().to_ascii_uppercase()).collect()
            }
            Some(Json::Str(text)) => text.split_whitespace().map(str::to_ascii_uppercase).collect(),
            _ => Vec::new(),
        };
        if given.is_empty() || !given.iter().all(|f| is_fingerprint(f)) {
            return Err(ApiError::invalid(
                &["body", "android_fingerprints"],
                "give the SHA-256 fingerprint of the app's signing certificate: 32 pairs of hexadecimal digits with colons between them",
            ));
        }
        stored.insert("android_package", Json::from(package));
        stored.insert("android_fingerprints", Json::Arr(given.into_iter().map(Json::from).collect()));
    }
    db.set_meta("branding", Json::Obj(stored));
    Ok(())
}

/// The web app manifest, which lets browsers install the interface as an
/// application. It carries the configured name and colour.
pub fn manifest(db: &Db) -> Response {
    let brand = branding(db);
    let name = brand.str_at("name").unwrap_or("finales").to_string();
    let icon = |size: &str, file: &str, purpose: &str| {
        obj! { "src" => format!("/assets/icons/{file}"), "sizes" => size, "type" => "image/png", "purpose" => purpose }
    };
    let document = obj! {
        "name" => name,
        "short_name" => name.chars().take(12).collect::<String>(),
        "description" => brand.str_at("tagline"),
        "start_url" => "/",
        "scope" => "/",
        "display" => "standalone",
        "background_color" => "#f4f7fb",
        "theme_color" => brand.str_at("accent").unwrap_or("#1f4fb5"),
        "icons" => vec![
            icon("192x192", "icon-192.png", "any"),
            icon("512x512", "icon-512.png", "any"),
            icon("512x512", "icon-maskable-512.png", "maskable"),
        ],
        "shortcuts" => vec![
            obj! { "name" => "Capture", "url" => "/#/capture" },
            obj! { "name" => "Tasks", "url" => "/#/tasks" },
        ],
    };
    Response::bytes(200, "application/manifest+json", document.to_compact().into_bytes())
        .header("cache-control", "no-cache")
}

// -------------------------------------------------------------- attachments

fn clean_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base.chars().filter(|c| !c.is_control()).take(120).collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.to_string()
    }
}

/// The type to serve a stored file as, and whether a browser may show it
/// in place. Anything that could carry script is handed out as a download.
fn serving(content_type: &str) -> (&'static str, bool) {
    match content_type {
        "image/png" => ("image/png", true),
        "image/jpeg" => ("image/jpeg", true),
        "image/webp" => ("image/webp", true),
        "image/gif" => ("image/gif", true),
        "audio/mpeg" => ("audio/mpeg", true),
        "audio/mp4" | "audio/x-m4a" | "audio/aac" => ("audio/mp4", true),
        "audio/ogg" => ("audio/ogg", true),
        "audio/webm" => ("audio/webm", true),
        "audio/wav" | "audio/x-wav" => ("audio/wav", true),
        "video/mp4" => ("video/mp4", true),
        "video/webm" => ("video/webm", true),
        "application/pdf" => ("application/pdf", false),
        "application/x-hdf5" => ("application/x-hdf5", false),
        "text/plain" | "text/csv" => ("text/plain; charset=utf-8", false),
        _ => ("application/octet-stream", false),
    }
}

fn target(req: &HttpRequest) -> Result<(String, String), ApiError> {
    let kind = text_param(req, "target_kind").unwrap_or("none");
    if !TARGETS.contains(&kind) {
        return Err(ApiError::invalid(&["query", "target_kind"], "use task, instance, request, note, form or none"));
    }
    Ok((kind.to_string(), text_param(req, "target_id").unwrap_or_default().to_string()))
}

// ------------------------------------------------- files that come in parts

fn upload_error(error: crate::uploads::UploadError) -> ApiError {
    use crate::uploads::UploadError::*;
    match error {
        NotFound => ApiError::not_found("there is no such upload"),
        Offset(at) => ApiError {
            status: 409,
            detail: obj! { "msg" => format!("the upload has {at} bytes; send the chunk that starts there"), "offset" => at },
        },
        Busy => ApiError::conflict("another chunk of this upload is being written; send them one after the other"),
        TooLarge(limit) => ApiError {
            status: 413,
            detail: Json::from(format!("this server takes files of up to {} MiB", limit / (1024 * 1024))),
        },
        TooMany(limit) => over_limit(format!(
            "you have {limit} uploads open, the most a user may have at a time; finish or cancel one first"
        )),
        Full => storage_error(crate::blobs::DISK_FULL.to_string()),
        Io(message) => ApiError::internal(message),
    }
}

/// A limit on what is kept was reached: 413 and a sentence that names it.
fn over_limit(message: String) -> ApiError {
    ApiError { status: 413, detail: Json::from(message) }
}

/// A file could not be stored. A full disk is not a fault of the server
/// program: 507, so that a client can tell it apart.
fn storage_error(message: String) -> ApiError {
    if message == crate::blobs::DISK_FULL {
        ApiError::new(507, message)
    } else {
        ApiError::internal(message)
    }
}

/// Refuses `more` bytes for `user` if their files would then take more
/// than a user may keep: the attachments they added and the uploads they
/// have open (see `Config::user_quota_bytes`). Administrators are exempt.
fn check_quota(app: &App, user: &User, more: u64) -> Result<(), ApiError> {
    let quota = app.config.user_quota_bytes;
    if quota == 0 || user.is_admin() {
        return Ok(());
    }
    let kept: u64 = app.lock().attachments.iter().filter(|a| a.created_by == user.username).map(|a| a.size).sum();
    let (_, open) = app.uploads.usage(&user.username);
    if kept.saturating_add(open).saturating_add(more) > quota {
        return Err(over_limit(format!(
            "your files would take more than the {} a user may keep on this server; remove some first",
            nomad::amount(quota)
        )));
    }
    Ok(())
}

/// Removes the stored content of `digests` that no attachment names any
/// more. Content is kept once per digest, so the rows are looked at with
/// the store locked: no attachment that names it can be committed in
/// between, and one that is on its way holds on to its content.
fn remove_unreferenced(app: &App, digests: &[String]) {
    for digest in digests {
        let db = app.lock();
        if !db.attachments.iter().any(|a| a.sha256 == *digest) {
            app.blobs.remove(digest);
        }
    }
}

/// Only whoever began an upload, or an administrator, goes on with it.
fn own_upload(app: &App, id: &str, user: &User) -> Result<(u64, Map), ApiError> {
    let (offset, meta) = app.uploads.status(id).map_err(upload_error)?;
    if meta.get("created_by").and_then(Json::as_str) != Some(user.username.as_str()) && !user.is_admin() {
        return Err(ApiError::forbidden("this upload was begun by someone else"));
    }
    Ok((offset, meta))
}

fn upload_json(id: &str, offset: u64, meta: &Map) -> Json {
    obj! {
        "id" => id, "offset" => offset, "size" => meta.get("size"), "filename" => meta.get("filename"),
        "chunk_bytes" => UPLOAD_CHUNK,
    }
}

fn begin_upload(app: &App, req: &HttpRequest, user: &User) -> Reply {
    let value = body(req)?;
    let kind = value.str_at("target_kind").unwrap_or("none");
    if !TARGETS.contains(&kind) {
        return Err(ApiError::invalid(&["body", "target_kind"], "use task, instance, request, note, form or none"));
    }
    let size = value.get("size").filter(|s| !s.is_null());
    let mut announced = 0;
    if let Some(size) = size {
        let size = size
            .as_i64()
            .filter(|s| *s >= 0)
            .ok_or_else(|| ApiError::invalid(&["body", "size"], "give the size in bytes"))?;
        if size as u64 > app.uploads.max_bytes {
            return Err(upload_error(crate::uploads::UploadError::TooLarge(app.uploads.max_bytes)));
        }
        announced = size as u64;
    }
    // What is announced is set aside at once; what is not, chunk by chunk.
    check_quota(app, user, announced)?;
    let sha256 = value.str_at("sha256").map(str::to_ascii_lowercase);
    if sha256.as_ref().is_some_and(|d| d.len() != 64 || !d.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err(ApiError::invalid(&["body", "sha256"], "give the SHA-256 as 64 hexadecimal digits"));
    }
    let now = Timestamp::now();
    let id = uuid7(now);
    let meta = obj! {
        "filename" => clean_file_name(value.str_at("filename").unwrap_or("file")),
        "content_type" => value.str_at("content_type").and_then(|t| t.split(';').next()).map(|t| t.trim().to_ascii_lowercase()).filter(|t| !t.is_empty()),
        "size" => size,
        "sha256" => sha256,
        "target_kind" => kind,
        "target_id" => value.str_at("target_id").unwrap_or_default(),
        "caption" => value.str_at("caption").map(|c| c.chars().take(500).collect::<String>()),
        "created_by" => user.username,
    };
    let meta = meta.as_object().cloned().unwrap_or_default();
    app.uploads.begin(&id, meta.clone(), app.config.max_open_uploads_per_user).map_err(upload_error)?;
    ok(upload_json(&id, 0, &meta))
}

/// HDF5 files say so in their first eight bytes.
fn is_hdf5(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut signature = [0u8; 8];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut signature)).is_ok()
        && signature == *b"\x89HDF\r\n\x1a\n"
}

fn finish_upload(app: &App, req: &HttpRequest, id: &str, user: &User) -> Reply {
    let (offset, meta) = own_upload(app, id, user)?;
    // The hash may be given now instead of at the start: a client that
    // reads the file once knows it only at the end.
    let given = optional_body(req)?.str_at("sha256").map(str::to_ascii_lowercase);
    // What was announced must be what arrived; otherwise the upload stays
    // open, to be completed or cancelled.
    if let Some(size) = meta.get("size").and_then(Json::as_i64) {
        if size as u64 != offset {
            return Err(ApiError::conflict(format!("{offset} of {size} bytes have arrived; send the rest first")));
        }
    }
    // The upload is counted already; this refuses one that grew past the
    // quota some other way (a lowered quota, requests in parallel).
    check_quota(app, user, 0)?;
    let done = app.uploads.finish(id).map_err(upload_error)?;
    if let Some(expected) = given.as_deref().or(done.meta.get("sha256").and_then(Json::as_str)) {
        if expected != done.sha256 {
            let _ = std::fs::remove_file(&done.path);
            return Err(ApiError::bad_request(format!(
                "the file arrived damaged: its SHA-256 is {}, not {expected}. Upload it again",
                done.sha256
            )));
        }
    }
    let text = |key: &str| done.meta.get(key).and_then(Json::as_str).map(str::to_string);
    let content_type = match text("content_type") {
        Some(given) if given != "application/octet-stream" => given,
        _ if is_hdf5(&done.path) => "application/x-hdf5".to_string(),
        _ => "application/octet-stream".to_string(),
    };
    // Held until the attachment is committed: the removal of another
    // attachment with the same content must not take the file away. The
    // file is synced to disk in `adopt`, before the row that names it.
    let held = app.blobs.hold(&done.sha256);
    if let Err(message) = app.blobs.adopt(&done.path, &done.sha256) {
        let _ = std::fs::remove_file(&done.path);
        return Err(storage_error(message));
    }
    let now = Timestamp::now();
    let attachment = Attachment {
        id: uuid7(now),
        filename: text("filename").unwrap_or_else(|| "file".to_string()),
        content_type,
        size: done.size,
        sha256: done.sha256,
        target_kind: text("target_kind").unwrap_or_else(|| "none".to_string()),
        target_id: text("target_id").unwrap_or_default(),
        caption: text("caption"),
        created_by: user.username.clone(),
        created_at: now.to_rfc3339(),
    };
    let committed = app.transact(|db| {
        db.attachments.put(attachment.clone());
        Ok(())
    });
    drop(held);
    if let Err(error) = committed {
        remove_unreferenced(app, std::slice::from_ref(&attachment.sha256));
        return Err(error);
    }
    ok(attachment.to_json())
}

/// The part of a file of `size` bytes that a `Range` header asks for:
/// `(first, length)`. `Err` when it asks for nothing that is there.
fn byte_range(header: Option<&str>, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else { return Ok(None) };
    // Several ranges at once are answered with the whole file.
    if spec.contains(',') {
        return Ok(None);
    }
    let (first, last) = spec.split_once('-').ok_or(())?;
    let (first, last) = (first.trim(), last.trim());
    let (start, end) = if first.is_empty() {
        // The last n bytes.
        let n: u64 = last.parse().map_err(|_| ())?;
        (size.saturating_sub(n), size)
    } else {
        let start: u64 = first.parse().map_err(|_| ())?;
        let end = if last.is_empty() { size } else { last.parse::<u64>().map_err(|_| ())?.saturating_add(1).min(size) };
        (start, end)
    };
    if start >= end {
        return Err(());
    }
    Ok(Some((start, end - start)))
}

fn upload(app: &App, req: &HttpRequest, user: &User) -> Reply {
    if req.body.is_empty() {
        return Err(ApiError::invalid(&["body"], "send the file as the body of the request"));
    }
    if req.body.len() > MAX_ATTACHMENT {
        return Err(ApiError::invalid(
            &["body"],
            "the file is larger than 30 MB; send it in parts through /api/v1/uploads",
        ));
    }
    let (target_kind, target_id) = target(req)?;
    let content_type = req
        .header("content-type")
        .and_then(|t| t.split(';').next())
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty());
    check_quota(app, user, req.body.len() as u64)?;
    // Synced to disk before the row that names it is committed, and held
    // until then (see `finish_upload`).
    let held = app.blobs.put_held(&req.body).map_err(storage_error)?;
    let sha256 = held.digest().to_string();
    let now = Timestamp::now();
    let attachment = Attachment {
        id: uuid7(now),
        filename: clean_file_name(text_param(req, "filename").unwrap_or("file")),
        content_type: content_type.unwrap_or_else(|| "application/octet-stream".to_string()),
        size: req.body.len() as u64,
        sha256,
        target_kind,
        target_id,
        caption: text_param(req, "caption").map(|c| c.chars().take(500).collect()),
        created_by: user.username.clone(),
        created_at: now.to_rfc3339(),
    };
    let committed = app.transact(|db| {
        db.attachments.put(attachment.clone());
        Ok(())
    });
    drop(held);
    if let Err(error) = committed {
        remove_unreferenced(app, std::slice::from_ref(&attachment.sha256));
        return Err(error);
    }
    ok(attachment.to_json())
}

fn download(app: &App, req: &HttpRequest, id: &str) -> Reply {
    let attachment =
        app.lock().attachments.get(id).cloned().ok_or_else(|| ApiError::not_found("there is no such attachment"))?;
    let stored = app
        .blobs
        .locate(&attachment.sha256)
        .ok_or_else(|| ApiError::not_found("the file of this attachment is missing"))?;
    let (content_type, inline) = serving(&attachment.content_type);
    let name: String = attachment.filename.chars().filter(|c| c.is_ascii() && !matches!(c, '"' | '\\')).collect();
    // A part of the file, for readers that look at a slice of a large one.
    let size = stored.len();
    let Ok(range) = byte_range(req.header("range"), size) else {
        return Ok(Response::bytes(
            416,
            "application/json",
            b"{\"detail\":\"the range is outside the file\"}".to_vec(),
        )
        .header("content-range", format!("bytes */{size}")));
    };
    let (start, length) = range.unwrap_or((0, size));
    let status = if range.is_some() { 206 } else { 200 };
    let mut response = match stored {
        Stored::Memory(bytes) => {
            let (from, to) = (start as usize, (start + length) as usize);
            Response::bytes(status, content_type, if range.is_some() { bytes[from..to].to_vec() } else { bytes })
        }
        Stored::File(path, _) => Response::file(status, content_type, path, start, length),
    };
    if range.is_some() {
        response = response.header("content-range", format!("bytes {start}-{}/{size}", start + length - 1));
    }
    Ok(response
        .header("accept-ranges", "bytes")
        .header("etag", format!("\"{}\"", attachment.sha256))
        .header("content-disposition", format!("{}; filename=\"{name}\"", if inline { "inline" } else { "attachment" }))
        // Even if a browser were to open it as a page, nothing in it may run.
        .header("content-security-policy", "default-src 'none'; sandbox")
        .header("cache-control", "private, max-age=3600"))
}

// ------------------------------------------------- forms from tenant specs

fn schemas_of<'a>(db: &'a Db, quantity: &str, method: &str) -> Option<formgen::Schemas<'a>> {
    let mut known: Vec<&Capability> =
        db.capabilities.iter().filter(|c| c.quantity == quantity && c.method == method).collect();
    // A deactivated capability still says what its forms would look like.
    known.sort_by_key(|c| !c.is_active);
    known
        .first()
        .map(|c| formgen::Schemas { parameters: &c.json_schema_specifications, result: &c.json_schema_result_output })
}

/// The forms a tenant spec gives: a request form and a result form for
/// each capability in `offers` (the spec's `limitations` list), optionally
/// only those that `only` names (`quantity`, `method`, `purpose`).
fn spec_forms(db: &Db, name: &str, offers: &Json, only: &Json) -> Json {
    let (forms, unknown) = formgen::for_tenant(name, offers, |quantity, method| schemas_of(db, quantity, method));
    let wanted = |key: &str, value: &str| only.str_at(key).is_none_or(|w| w == value);
    let rows: Vec<Json> = forms
        .iter()
        .filter(|f| {
            wanted("quantity", &f.quantity) && wanted("method", &f.method) && wanted("purpose", f.purpose.as_str())
        })
        .map(|f| {
            let mut row = f.to_json();
            if let Some(map) = row.as_object_mut() {
                // Whether a form is stored under the suggested id already.
                map.insert("saved", Json::Bool(db.forms.contains(&f.id)));
            }
            row
        })
        .collect();
    obj! { "tenant" => name, "forms" => Json::Arr(rows), "unknown" => unknown }
}

/// The form a human tenant answers with when it has none of its own: the
/// one its spec gives for the result.
fn made_result_form(db: &Db, tenant: &Tenant, quantity: &str, method: &str) -> Option<formgen::Generated> {
    let schemas = schemas_of(db, quantity, method)?;
    Some(formgen::form(&tenant.name, quantity, method, schemas.result, &Json::Null, Purpose::Result))
}

// --------------------------------------------------------- human tenants

/// What a member of a human tenant can do about a request, if anything:
/// `open` (take it or answer it), `mine`, `taken` (a colleague has it) or
/// `offers` (it asks for offers and none is accepted yet).
fn work_state(request: &Request, tenant: &Tenant, user: &User) -> Option<&'static str> {
    let methods = tenant.methods_for(&request.quantity, &request.methods);
    if methods.is_empty() {
        return None;
    }
    // What the tenant serves with a process comes to its people as the
    // tasks of that process, not as a request to answer.
    let by_process = methods.iter().all(|m| tenant.workflow_for(&request.quantity, m).is_some());
    let ours = request.served_by.as_deref() == Some(tenant.uuid.as_str());
    match request.status {
        RequestStatus::Pending if request.allocation == "offers" => Some("offers"),
        RequestStatus::Pending if !by_process => Some("open"),
        RequestStatus::Reserved if ours && !by_process && request.handler.is_none() => {
            Some(match request.assignee.as_deref() {
                None => "open",
                Some(name) if name == user.username => "mine",
                Some(_) => "taken",
            })
        }
        _ => None,
    }
}

fn work_item(db: &Db, request: &Request, tenant: &Tenant, state: &str) -> Json {
    let names = tenant_names(db);
    let methods = tenant.methods_for(&request.quantity, &request.methods);
    let instructions = methods
        .iter()
        .find_map(|m| tenant.instructions.str_at(&format!("{}/{m}", request.quantity)))
        .or_else(|| tenant.instructions.str_at("*"));
    let offer = market::offers_of(db, &request.uuid)
        .into_iter()
        .rfind(|o| o.tenant_uuid == tenant.uuid && o.status == "open")
        .map(|o| market::offer_json(db, request, o));
    let forms: Map = methods
        .iter()
        .filter_map(|m| Some((m.to_string(), Json::from(tenant.form_for(&request.quantity, m)?))))
        .collect();
    obj! {
        "request" => request_row(db, request, &names, 0, true),
        "asked_by" => process::asked_by(db, request),
        "parameters" => request.parameters,
        "tenant" => obj! { "uuid" => tenant.uuid, "name" => tenant.name },
        "methods" => methods,
        "instructions" => instructions,
        "forms" => Json::Obj(forms),
        "state" => state,
        "taken_by" => request.assignee,
        "offer" => offer,
    }
}

/// What the people of human tenants have to do: open requests for the
/// capabilities their tenants offer, the most urgent first.
fn work(db: &Db, user: &User) -> Json {
    let mut found: Vec<(&Request, Json)> = Vec::new();
    for request in db.requests.iter().filter(|r| matches!(r.status, RequestStatus::Pending | RequestStatus::Reserved)) {
        for tenant in db.tenants.iter().filter(|t| t.kind == "human" && t.is_active && t.may_act(user)) {
            let Some(state) = work_state(request, tenant, user) else { continue };
            found.push((request, work_item(db, request, tenant, state)));
            break;
        }
    }
    found.sort_by(|(a, _), (b, _)| {
        market::priority_rank(&b.priority).cmp(&market::priority_rank(&a.priority)).then(a.ctime.cmp(&b.ctime))
    });
    // Within that list, the requests of each tenant stand in the order its
    // advertised rule gives. (`random` keeps one order per day, so that the
    // list does not jump while somebody reads it.)
    let day = Timestamp::now().to_rfc3339();
    for tenant in db.tenants.iter().filter(|t| t.kind == "human" && t.prioritisation != "priority") {
        let places: Vec<usize> =
            (0..found.len()).filter(|i| found[*i].1["tenant"]["uuid"] == Json::from(tenant.uuid.as_str())).collect();
        let mut theirs: Vec<&Request> = places.iter().map(|i| found[*i].0).collect();
        market::prioritise(&tenant.prioritisation, &mut theirs, &day.as_bytes()[..10]);
        let mut ordered: Vec<(&Request, Json)> = theirs
            .iter()
            .filter_map(|r| places.iter().map(|i| &found[*i]).find(|(known, _)| known.uuid == r.uuid).cloned())
            .collect();
        for place in places.into_iter().rev() {
            if let Some(item) = ordered.pop() {
                found[place] = item;
            }
        }
    }
    Json::Arr(found.into_iter().map(|(_, item)| item).collect())
}

fn human_tenant_for<'a>(
    db: &'a Db,
    user: &User,
    request: &Request,
    wanted: Option<&str>,
) -> Result<&'a Tenant, ApiError> {
    db.tenants
        .iter()
        .filter(|t| t.kind == "human" && t.is_active && t.may_act(user))
        .filter(|t| wanted.is_none_or(|w| t.uuid == w))
        .filter(|t| request.served_by.as_ref().is_none_or(|s| *s == t.uuid))
        .find(|t| !t.methods_for(&request.quantity, &request.methods).is_empty())
        .ok_or_else(|| ApiError::forbidden("none of your tenants can answer this request"))
}

/// The variables a tenant's form for a request is shown with.
fn work_context(db: &Db, request: &Request, tenant: &Tenant, method: &str) -> Map {
    let mut context = Map::new();
    context.insert("parameters", request.parameters[method].clone());
    context.insert(
        "request",
        obj! {
            "uuid" => request.uuid,
            "quantity" => request.quantity,
            "method" => method,
            "tenant_name" => db.tenants.get(&request.tenant_uuid).map(|t| t.name.clone()),
            "asked_by" => process::asked_by(db, request),
            "ctime" => request.ctime,
            "priority" => request.priority,
            "budget" => request.budget,
            "needed_by" => request.needed_by,
        },
    );
    context.insert("tenant", obj! { "uuid" => tenant.uuid, "name" => tenant.name });
    context
}

/// What an answer is checked against: the request, the tenant and method
/// it is given for, the tenant's form and the variables it is shown with.
struct Answering {
    request: Request,
    tenant: Tenant,
    method: String,
    form: Json,
    context: Map,
}

/// Who answers `id` with what form. Looks things up and copies them;
/// evaluating the form is left to the caller, with the store unlocked.
fn answering(db: &Db, id: &str, value: &Json, user: &User) -> Result<Answering, ApiError> {
    let request = db.requests.get(id).cloned().ok_or_else(|| ApiError::not_found("there is no such request"))?;
    let tenant = human_tenant_for(db, user, &request, value.str_at("tenant_uuid"))?.clone();
    if !matches!(work_state(&request, &tenant, user), Some("open" | "mine")) && !user.is_admin() {
        return Err(ApiError::conflict("this request is not waiting for your answer"));
    }
    let offered = tenant.methods_for(&request.quantity, &request.methods);
    let method = match value.str_at("method") {
        Some(wanted) => offered.iter().find(|m| **m == wanted).copied(),
        None => offered.first().copied(),
    }
    .ok_or_else(|| {
        ApiError::invalid(&["body", "method"], "name one of the methods your tenant offers for this request")
    })?
    .to_string();
    let form = match tenant.form_for(&request.quantity, &method) {
        Some(form_id) => db.forms.get(form_id).map(|f| f.schema.clone()).ok_or_else(|| {
            ApiError::conflict(format!("the form {form_id} that {} answers with no longer exists", tenant.name))
        })?,
        // Without a form of its own, the one its spec gives.
        None => made_result_form(db, &tenant, &request.quantity, &method).map(|made| made.form).ok_or_else(|| {
            ApiError::bad_request(format!(
                "there is no form for {}/{method}; post the result to /results/ instead",
                request.quantity
            ))
        })?,
    };
    let context = work_context(db, &request, &tenant, &method);
    Ok(Answering { request, tenant, method, form, context })
}

/// Posts the result of a request from what a member of a human tenant
/// entered into the tenant's form for the capability.
///
/// What was entered is checked against the form before the store is
/// locked for writing: evaluating a form (its conditions, patterns and
/// schemas) on data from a request must not hold everybody else up. The
/// transaction then makes sure that the request is still waiting for the
/// same tenant, method and form.
fn answer(app: &App, settings: process::Settings, id: &str, value: &Json, user: &User) -> Result<String, ApiError> {
    let Answering { form, context, method, .. } = answering(&app.lock(), id, value, user)?;
    let submitted = value.get("variables").and_then(Json::as_object).cloned().unwrap_or_default();
    let data = crate::forms::validate_submission(&form, &submitted, &context).map_err(|violations| {
        let entries = violations
            .iter()
            .map(|v| {
                let mut location = vec![Json::from("variables")];
                location.extend(v.path.split('/').filter(|p| !p.is_empty()).map(Json::from));
                obj! { "loc" => Json::Arr(location), "msg" => v.message, "type" => v.keyword }
            })
            .collect();
        ApiError { status: 422, detail: Json::Arr(entries) }
    })?;
    app.transact(|db| {
        let now = answering(db, id, value, user)?;
        if now.form != form || now.method != method {
            return Err(ApiError::conflict("the form for this request has changed; open it again"));
        }
        post_answer(db, settings, now, data, user)
    })
}

fn post_answer(
    db: &mut Db,
    settings: process::Settings,
    answering: Answering,
    data: Map,
    user: &User,
) -> Result<String, ApiError> {
    let Answering { request, tenant, method, .. } = answering;
    let mut parameters = Map::new();
    parameters.insert(method.as_str(), request.parameters[method.as_str()].clone());
    let new = broker::NewResult {
        data: Json::Obj(data),
        quantity: request.quantity.clone(),
        method: vec![method],
        parameters: Json::Obj(parameters),
        tenant_uuid: tenant.uuid.clone(),
        request_uuid: request.uuid.clone(),
    };
    let result = broker::create_result(db, new, false, Some(user), settings.validation, settings.now)?;
    process::drive(
        db,
        settings,
        VecDeque::from([Work::ResultPosted { request: request.uuid.clone(), result: result.clone() }]),
    );
    Ok(result)
}

/// The tenant `user` speaks for about `request`: the one that serves it,
/// the one named, or the only one of theirs that offers the capability.
fn acting_tenant(db: &Db, user: &User, request: &Request, wanted: Option<&str>) -> Result<Tenant, ApiError> {
    let candidates: Vec<&Tenant> = db
        .tenants
        .iter()
        .filter(|t| t.is_active && t.kind != "engine" && t.may_act(user))
        .filter(|t| !t.methods_for(&request.quantity, &request.methods).is_empty())
        .collect();
    let named = wanted.or(request.served_by.as_deref());
    match (named, candidates.as_slice()) {
        (Some(uuid), _) => candidates
            .iter()
            .find(|t| t.uuid == uuid)
            .map(|t| (*t).clone())
            .ok_or_else(|| ApiError::forbidden("you cannot act for that tenant on this request")),
        (None, [only]) => Ok((*only).clone()),
        (None, []) => Err(ApiError::forbidden("none of your tenants offers what this request asks for")),
        (None, _) => Err(ApiError::invalid(&["body", "tenant_uuid"], "name the tenant you act for")),
    }
}

// -------------------------------------------------------------------- routes

/// Routes that need no sign-in. `segments` is the whole path.
pub fn public(app: &App, method: &str, segments: &[&str]) -> Option<Reply> {
    match (method, segments) {
        ("GET", ["api", "v1", "branding"]) => Some(ok(branding(&app.lock()))),
        ("GET", ["manifest.webmanifest"]) => Some(Ok(manifest(&app.lock()))),
        ("GET", [".well-known", "assetlinks.json"]) => Some(match asset_links(&app.lock()) {
            Some(statement) => ok(statement),
            None => Err(ApiError::not_found("no Android app is named for this installation")),
        }),
        _ => None,
    }
}

/// Routes under `/api/v1`. `segments` starts after `api`.
pub fn route(app: &App, req: &HttpRequest, user: &User, method: &str, segments: &[&str]) -> Option<Reply> {
    let settings = app.settings();
    let now = settings.now.to_rfc3339();
    Some(match (method, segments) {
        ("PUT", ["v1", "branding"]) => (|| {
            admin(user)?;
            let value = body(req)?;
            app.transact(|db| set_branding(db, &value))?;
            ok(branding(&app.lock()))
        })(),

        // ---- attachments and notes
        ("POST", ["v1", "attachments"]) => {
            access::check_attach_query(app, req, user).and_then(|()| upload(app, req, user))
        }
        ("GET", ["v1", "attachments", id, "content"]) => {
            access::check_read_attachment(app, user, id).and_then(|()| download(app, req, id))
        }
        ("GET", ["v1", "attachments", id]) => access::check_read_attachment(app, user, id)
            .and_then(|()| {
                app.lock()
                    .attachments
                    .get(id)
                    .map(|a| a.to_json())
                    .ok_or_else(|| ApiError::not_found("there is no such attachment"))
            })
            .and_then(ok),
        // Large files: begin, send chunks at increasing offsets, finish.
        ("POST", ["v1", "uploads"]) => {
            access::check_attach_body(app, req, user).and_then(|()| begin_upload(app, req, user))
        }
        ("GET", ["v1", "uploads", id]) => {
            own_upload(app, id, user).and_then(|(offset, meta)| ok(upload_json(id, offset, &meta)))
        }
        ("PUT", ["v1", "uploads", id]) => (|| {
            let (at, meta) = own_upload(app, id, user)?;
            let offset = match text_param(req, "offset") {
                Some(given) => {
                    given.parse().map_err(|_| ApiError::invalid(&["query", "offset"], "give the offset in bytes"))?
                }
                None => at,
            };
            // Room that was not set aside when the upload began.
            let counted = meta.get("size").and_then(Json::as_i64).map_or(0, |size| size.max(0) as u64).max(at);
            let more = offset.saturating_add(req.body.len() as u64).saturating_sub(counted);
            if more > 0 {
                check_quota(app, user, more)?;
            }
            let offset = app.uploads.append(id, offset, &req.body).map_err(upload_error)?;
            ok(upload_json(id, offset, &meta))
        })(),
        ("POST", ["v1", "uploads", id, "finish"]) => finish_upload(app, req, id, user),
        ("DELETE", ["v1", "uploads", id]) => own_upload(app, id, user)
            .and_then(|_| app.uploads.cancel(id).map_err(upload_error))
            .and_then(|()| ok(obj! { "cancelled" => *id })),
        ("DELETE", ["v1", "attachments", id]) => app
            .transact(|db| {
                let attachment = db
                    .attachments
                    .get(id)
                    .cloned()
                    .ok_or_else(|| ApiError::not_found("there is no such attachment"))?;
                if attachment.created_by != user.username && !user.is_admin() {
                    return Err(ApiError::forbidden("only whoever added a file can remove it"));
                }
                db.attachments.remove(id);
                Ok(attachment.sha256)
            })
            .and_then(|digest| {
                // The file goes with the last attachment that names it.
                remove_unreferenced(app, &[digest]);
                ok(obj! { "deleted" => *id })
            }),
        ("GET", ["v1", "journal"]) => (|| {
            let db = app.lock();
            if flag(req, "mine", false)? {
                // What this user wrote or attached lately, wherever it belongs.
                let mut notes: Vec<Json> = db
                    .notes
                    .iter()
                    .rev()
                    .filter(|n| n.created_by == user.username)
                    .take(50)
                    .map(|n| {
                        let mut row = n.to_json();
                        if let Some(map) = row.as_object_mut() {
                            let files: Vec<Json> = db
                                .attachments
                                .iter()
                                .filter(|a| a.target_kind == "note" && a.target_id == n.id)
                                .map(|a| a.to_json())
                                .collect();
                            map.insert("attachments", Json::Arr(files));
                        }
                        row
                    })
                    .collect();
                notes.truncate(50);
                let loose: Vec<Json> = db
                    .attachments
                    .iter()
                    .rev()
                    .filter(|a| a.created_by == user.username && a.target_kind != "note" && a.target_kind != "form")
                    .take(50)
                    .map(|a| a.to_json())
                    .collect();
                return ok(obj! { "notes" => Json::Arr(notes), "attachments" => Json::Arr(loose) });
            }
            let (kind, id) = target(req)?;
            access::check_journal(&db, user, &kind, &id)?;
            ok(record::journal_for(&db, &kind, &id, Some(user)))
        })(),
        ("POST", ["v1", "notes"]) => (|| {
            let value = body(req)?;
            let text = value.str_at("text").map(str::trim).unwrap_or_default();
            if text.chars().count() > 20_000 {
                return Err(ApiError::invalid(&["body", "text"], "a note holds at most 20,000 characters"));
            }
            let kind = value.str_at("target_kind").unwrap_or("none");
            if !TARGETS.contains(&kind) || kind == "note" || kind == "form" {
                return Err(ApiError::invalid(&["body", "target_kind"], "use task, instance, request or none"));
            }
            let note = Note {
                id: uuid7(settings.now),
                text: text.to_string(),
                target_kind: kind.to_string(),
                target_id: value.str_at("target_id").unwrap_or_default().to_string(),
                created_by: user.username.clone(),
                created_at: now.clone(),
            };
            app.transact(|db| {
                access::check_attach(db, user, &note.target_kind, &note.target_id)?;
                db.notes.put(note.clone());
                Ok(())
            })?;
            ok(note.to_json())
        })(),
        ("DELETE", ["v1", "notes", id]) => app
            .transact(|db| {
                let note = db.notes.get(id).cloned().ok_or_else(|| ApiError::not_found("there is no such note"))?;
                if note.created_by != user.username && !user.is_admin() {
                    return Err(ApiError::forbidden("only its author can remove a note"));
                }
                let files: Vec<(String, String)> = db
                    .attachments
                    .iter()
                    .filter(|a| a.target_kind == "note" && a.target_id == *id)
                    .map(|a| (a.id.clone(), a.sha256.clone()))
                    .collect();
                for (file, _) in &files {
                    db.attachments.remove(file);
                }
                db.notes.remove(id);
                Ok(files.into_iter().map(|(_, digest)| digest).collect::<Vec<_>>())
            })
            .and_then(|digests| {
                remove_unreferenced(app, &digests);
                ok(obj! { "deleted" => *id })
            }),

        // ---- the work of human tenants
        ("GET", ["v1", "work"]) => ok(work(&app.lock(), user)),
        ("GET", ["v1", "work", id]) => (|| {
            let id = uuid(id)?;
            let db = app.lock();
            let request = db.requests.get(&id).ok_or_else(|| ApiError::not_found("there is no such request"))?;
            let tenant = human_tenant_for(&db, user, request, text_param(req, "tenant_uuid"))?;
            let state = work_state(request, tenant, user)
                .ok_or_else(|| ApiError::conflict("this request is no longer waiting"))?;
            let mut item = work_item(&db, request, tenant, state);
            let methods = tenant.methods_for(&request.quantity, &request.methods);
            let method = methods.first().copied().unwrap_or_default();
            let form = match tenant.form_for(&request.quantity, method) {
                Some(id) => db.forms.get(id).map(|f| obj! { "id" => f.id, "name" => f.name, "schema" => f.schema }),
                None => made_result_form(&db, tenant, &request.quantity, method).map(
                    |made| obj! { "id" => Json::Null, "name" => made.name, "schema" => made.form, "generated" => true },
                ),
            };
            if let Some(map) = item.as_object_mut() {
                map.insert("form", form.to_json());
                map.insert("context", Json::Obj(work_context(&db, request, tenant, method)));
                map.insert("status_log", request.status_log.to_json());
            }
            ok(item)
        })(),
        ("POST", ["v1", "work", id, "take"]) => (|| {
            let id = uuid(id)?;
            let value = optional_body(req)?;
            app.transact(|db| {
                let request =
                    db.requests.get(&id).cloned().ok_or_else(|| ApiError::not_found("there is no such request"))?;
                let tenant = human_tenant_for(db, user, &request, value.str_at("tenant_uuid"))?.clone();
                match work_state(&request, &tenant, user) {
                    Some("open") if request.status == RequestStatus::Pending => {
                        let message = format!("Taken by {} for {}", user.username, tenant.name);
                        broker::change_request_status(
                            db,
                            &id,
                            RequestStatus::Reserved,
                            Some(message),
                            Some(&user.username),
                            settings.now,
                        )?;
                    }
                    Some("open") => {
                        broker::annotate_request(db, &id, format!("Taken by {}", user.username), settings.now)
                    }
                    Some("mine") => return Ok(()),
                    _ => return Err(ApiError::conflict("this request cannot be taken now")),
                }
                db.requests.update(&id, |r| {
                    r.served_by = Some(tenant.uuid.clone());
                    r.assignee = Some(user.username.clone());
                });
                Ok(())
            })?;
            ok(obj! { "taken" => id })
        })(),
        ("POST", ["v1", "work", id, "release"]) => (|| {
            let id = uuid(id)?;
            app.transact(|db| {
                let request =
                    db.requests.get(&id).cloned().ok_or_else(|| ApiError::not_found("there is no such request"))?;
                let tenant = human_tenant_for(db, user, &request, None)?.clone();
                if request.status != RequestStatus::Reserved
                    || request.served_by.as_deref() != Some(tenant.uuid.as_str())
                {
                    return Err(ApiError::conflict("this request is not with your tenant"));
                }
                if request.awarded.is_some() && !flag(req, "whole", false)? {
                    // Awarded to the tenant: a member steps back, the tenant keeps it.
                    db.requests.update(&id, |r| r.assignee = None);
                    broker::annotate_request(
                        db,
                        &id,
                        format!("Given back to {} by {}", tenant.name, user.username),
                        settings.now,
                    );
                    return Ok(());
                }
                let message = format!("Given back by {}", user.username);
                broker::change_request_status(
                    db,
                    &id,
                    RequestStatus::Pending,
                    Some(message),
                    Some(&user.username),
                    settings.now,
                )?;
                process::drive(db, settings, VecDeque::from([Work::RouteRequest(id.clone())]));
                Ok(())
            })?;
            ok(obj! { "released" => id })
        })(),
        ("POST", ["v1", "work", id, "answer"]) => (|| {
            let id = uuid(id)?;
            let value = body(req)?;
            let result = answer(app, settings, &id, &value, user)?;
            ok(obj! { "result" => result })
        })(),

        // ---- offers, awards and schedules
        ("GET", ["v1", "requests", id, "offers"]) => (|| {
            let id = uuid(id)?;
            let db = app.lock();
            let request = db.requests.get(&id).ok_or_else(|| ApiError::not_found("there is no such request"))?;
            let all = market::may_award(&db, request, user);
            // Offers are between each tenant and the requester.
            let offers: Vec<Json> = market::visible_offers(&db, request, Some(user))
                .into_iter()
                .map(|o| market::offer_json(&db, request, o))
                .collect();
            ok(obj! { "offers" => Json::Arr(offers), "may_award" => all, "sees_all" => all })
        })(),
        ("POST", ["v1", "requests", id, "offers"]) => (|| {
            let id = uuid(id)?;
            let mut value = body(req)?;
            let offer = app.transact(|db| {
                let request =
                    db.requests.get(&id).cloned().ok_or_else(|| ApiError::not_found("there is no such request"))?;
                let tenant = acting_tenant(db, user, &request, value.str_at("tenant_uuid"))?;
                if let Some(map) = value.as_object_mut() {
                    map.insert("tenant_uuid", Json::from(tenant.uuid.as_str()));
                }
                let offer = market::post_offer(db, &id, &value, Some(user), settings.now)?;
                let mut queue = VecDeque::new();
                process::try_award(db, settings, &mut queue, &id);
                process::drive(db, settings, queue);
                Ok(db.offers.get(&offer.id).cloned().unwrap_or(offer))
            })?;
            ok(offer.to_json())
        })(),
        ("DELETE", ["v1", "offers", id]) => app
            .transact(|db| market::withdraw_offer(db, id, user, settings.now))
            .and_then(|()| ok(obj! { "withdrawn" => *id })),
        ("POST", ["v1", "requests", id, "award"]) => (|| {
            let id = uuid(id)?;
            let value = body(req)?;
            let offer = value
                .str_at("offer")
                .ok_or_else(|| ApiError::invalid(&["body", "offer"], "name the offer to accept"))?;
            let accepted = app.transact(|db| {
                let request =
                    db.requests.get(&id).cloned().ok_or_else(|| ApiError::not_found("there is no such request"))?;
                if !market::may_award(db, &request, user) {
                    return Err(ApiError::forbidden("only whoever asked can accept an offer"));
                }
                let accepted = market::accept(db, &id, offer, Some(&user.username), settings.now)?;
                process::drive(db, settings, VecDeque::from([Work::Awarded(id.clone())]));
                Ok(accepted)
            })?;
            ok(accepted.to_json())
        })(),
        ("PUT", ["v1", "requests", id, "schedule"]) => (|| {
            let id = uuid(id)?;
            let value = body(req)?;
            let schedule = app.transact(|db| {
                let request =
                    db.requests.get(&id).cloned().ok_or_else(|| ApiError::not_found("there is no such request"))?;
                let tenant = acting_tenant(db, user, &request, value.str_at("tenant_uuid"))?;
                market::set_schedule(db, &id, &tenant.uuid, &value, Some(&user.username), settings.now)
            })?;
            ok(schedule)
        })(),
        // ---- the guide
        ("GET", ["v1", "guide"]) => ok(crate::assets::guide_index()),
        ("GET", ["v1", "guide", id]) => {
            crate::assets::guide_page(id).ok_or_else(|| ApiError::not_found("there is no such page")).and_then(ok)
        }
        // ---- forms from tenant specs
        ("GET", ["v1", "tenants", id, "forms"]) => (|| {
            let id = uuid(id)?;
            let db = app.lock();
            let tenant = db.tenants.get(&id).ok_or_else(|| ApiError::not_found("there is no such tenant"))?;
            let only: Map = ["quantity", "method", "purpose"]
                .into_iter()
                .filter_map(|key| Some((key.to_string(), Json::from(text_param(req, key)?))))
                .collect();
            ok(spec_forms(&db, &tenant.name, &tenant.limitations, &Json::Obj(only)))
        })(),
        ("POST", ["v1", "forms", "generate"]) => (|| {
            let value = body(req)?;
            if let Some(purpose) = value.str_at("purpose") {
                Purpose::parse(purpose)
                    .ok_or_else(|| ApiError::invalid(&["body", "purpose"], "use \"request\" or \"result\""))?;
            }
            let db = app.lock();
            // A registered tenant, or a spec as it would be registered:
            // {name, limitations}, given as "tenant" or as the body itself.
            let reply = match value.str_at("tenant_uuid") {
                Some(given) => {
                    let id = uuid(given)?;
                    let tenant = db.tenants.get(&id).ok_or_else(|| ApiError::not_found("there is no such tenant"))?;
                    spec_forms(&db, &tenant.name, &tenant.limitations, &value)
                }
                None => {
                    let spec = value.get("tenant").filter(|t| t.as_object().is_some()).unwrap_or(&value);
                    let offers = spec.get("limitations").filter(|l| l.as_array().is_some()).ok_or_else(|| {
                        ApiError::invalid(
                            &["body", "limitations"],
                            "give a tenant_uuid, or a tenant spec with its list of {quantity, method, limitations}",
                        )
                    })?;
                    spec_forms(
                        &db,
                        spec.str_at("name").map(str::trim).filter(|n| !n.is_empty()).unwrap_or("Tenant"),
                        offers,
                        &value,
                    )
                }
            };
            ok(reply)
        })(),
        ("GET", ["v1", "tenants", id, "sheet"]) => (|| {
            let id = uuid(id)?;
            let db = app.lock();
            let tenant = db.tenants.get(&id).ok_or_else(|| ApiError::not_found("there is no such tenant"))?;
            ok(obj! {
                "tenant" => obj! { "uuid" => tenant.uuid, "name" => tenant.name, "kind" => tenant.kind, "member" => tenant.may_act(user), "prioritisation" => tenant.prioritisation },
                "rows" => market::sheet(&db, &id, tenant.kind != "engine" && tenant.may_act(user)),
            })
        })(),
        // For tenant programs: what asks for offers, and what was awarded.
        ("GET", ["v1", "market"]) => (|| {
            let wanted = text_param(req, "tenant_uuid")
                .ok_or_else(|| ApiError::invalid(&["query", "tenant_uuid"], "name the tenant"))?;
            let id = uuid(wanted)?;
            let db = app.lock();
            let tenant = db
                .tenants
                .get(&id)
                .filter(|t| t.may_act(user))
                .ok_or_else(|| ApiError::forbidden("you cannot act for that tenant"))?;
            let mut open = Vec::new();
            let mut awarded = Vec::new();
            for request in db.requests.iter().filter(|r| r.allocation == "offers") {
                if tenant.methods_for(&request.quantity, &request.methods).is_empty() {
                    continue;
                }
                let mut info = broker::request_info(request);
                match request.status {
                    RequestStatus::Pending => {
                        let mine = market::offers_of(&db, &request.uuid)
                            .into_iter()
                            .rfind(|o| o.tenant_uuid == tenant.uuid && o.status == "open");
                        if let Some(map) = info.as_object_mut() {
                            map.insert("my_offer", mine.map(|o| o.to_json()).to_json());
                        }
                        open.push((market::priority_rank(&request.priority), request.ctime.clone(), info));
                    }
                    RequestStatus::Reserved
                        if request.served_by.as_deref() == Some(tenant.uuid.as_str()) && request.handler.is_none() =>
                    {
                        awarded.push((market::priority_rank(&request.priority), request.ctime.clone(), info));
                    }
                    _ => {}
                }
            }
            let sorted = |mut rows: Vec<(usize, String, Json)>| {
                rows.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                Json::Arr(rows.into_iter().map(|(_, _, info)| info).collect())
            };
            ok(obj! { "open" => sorted(open), "awarded" => sorted(awarded) })
        })(),

        // ---- records and replay
        ("GET", ["v1", "instances", key, "record"]) => (|| {
            // Collected with the store locked, written out without.
            let found = {
                let db = app.lock();
                access::check_read_instance(&db, user, key)?;
                record::instance_record(&db, key, Some(user))
            }
                .ok_or_else(|| ApiError::not_found("there is no such process instance"))?;
            Ok(Response::bytes(200, "application/json", found.to_pretty().into_bytes())
                .header("content-disposition", format!("attachment; filename=\"{key}.record.json\""))
                .header("cache-control", "no-store"))
        })(),
        ("GET", ["v1", "instances", key, "replays"]) => (|| {
            let db = app.lock();
            access::check_read_instance(&db, user, key)?;
            let of_this: Vec<Json> = db
                .replays
                .iter()
                .filter(|r| r.source == *key && r.root == r.instance)
                .map(|r| obj! { "instance" => r.instance, "created_at" => r.created_at, "created_by" => r.created_by, "outcome" => r.outcome })
                .collect();
            let this =
                db.replays.get(key).map(|r| obj! { "source" => r.source, "root" => r.root, "outcome" => r.outcome });
            ok(obj! { "replays" => Json::Arr(of_this), "replay_of" => this })
        })(),
        ("POST", ["v1", "instances", key, "replay"]) => {
            app.transact(|db| process::replay_instance(db, settings, key, user)).and_then(ok)
        }

        // ---- export
        ("GET", ["v1", "export", "nomad"]) => (|| {
            let list = |name: &str| -> Vec<String> {
                req.query.iter().filter(|(k, v)| k == name && !v.is_empty()).map(|(_, v)| v.clone()).collect()
            };
            let scope = nomad::Scope {
                instances: list("instance"),
                requests: list("request").iter().map(|id| uuid(id)).collect::<Result<_, _>>()?,
                all: flag(req, "all", false)?,
                units: flag(req, "units", true)?,
                viewer: Some(user.clone()),
            };
            if scope.all {
                admin(user)?;
            }
            let limits = nomad::Limits {
                max_file_bytes: app.config.export_max_file_bytes,
                max_total_bytes: app.config.export_max_total_bytes,
            };
            // An export is put together in memory, up to `max_total_bytes`
            // of it: one at a time, the next one waits.
            static BUILDING: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _one_at_a_time = BUILDING.lock().unwrap_or_else(|e| e.into_inner());
            // The entries are written from the rows with the store locked.
            // The attachments are read after it is unlocked again, and
            // none of them that is above the limit.
            let prepared = {
                let mut db = app.lock();
                access::check_export(&db, user, &scope.instances, &scope.requests)?;
                // The export names elements by what the models call them.
                let keys: Vec<String> = db.definitions.iter().map(|d| d.key.clone()).collect();
                for key in keys {
                    let _ = process::model_of(&mut db, &key);
                }
                nomad::prepare(&db, &app.blobs, &scope, settings.now, limits).map_err(ApiError::bad_request)?
            };
            let bytes = prepared.finish(&app.blobs).map_err(ApiError::bad_request)?;
            Ok(Response::bytes(200, "application/zip", bytes)
                .header("content-disposition", "attachment; filename=\"finales-export.zip\"")
                .header("cache-control", "no-store"))
        })(),
        _ => return None,
    })
}

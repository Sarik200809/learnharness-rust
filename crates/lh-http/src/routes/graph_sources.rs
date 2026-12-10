//! Graph sources + notes import routes: the source directory read
//! and organization actions, batch/folder source deletion, and the
//! multipart notes-import front door. parity:
//! `app/api/graph/sources/route.ts`, `.../sources/folders/[id]/route.ts`,
//! `app/api/graph/import/route.ts`, `lib/notes-import-limits.ts`,
//! `lib/bounded-form-data.ts`, `src/server/source-organization.ts`
//! (`readOrganizationAction`) — spec 03 Appendix A, spec 04 §2.11/§2.16/§2.17.
//!
//! The bounded-body reads stream the request body (declared
//! `Content-Length` first, then bytes actually read) exactly as TS
//! `readBoundedFormData` / `readOrganizationAction` do, so oversize
//! refusals carry the TS JSON shapes rather than an axum rejection.
//! Multipart is hand-parsed (no multer dependency): the body is
//! already hard-capped before parsing, parts split on the boundary
//! delimiter lines, and a missing closing delimiter refuses the
//! whole upload as malformed/truncated (TS `formData()` behaviour).

use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{delete, get, post};
use axum::Router;
use futures_util::StreamExt as _;
use lh_core::notes_limits::{
    check_plain_text_bytes, is_pdf_bytes, supported_import_extension, valid_notes_path,
    IMPORT_BODY_TOO_LARGE_MESSAGE, MAX_IMPORT_BODY_BYTES, MAX_IMPORT_BYTES, NOT_PLAIN_TEXT_MESSAGE,
    NO_FILES_MESSAGE, TOO_BIG_MESSAGE, UNSAFE_IMPORT_PATH_MESSAGE, UNSUPPORTED_TYPE_MESSAGE,
};
use lh_server::app_h3s::{SourceChangeError, SourceDirectory, SourceEntry, SourceEntryKind};
use lh_server::extraction::{ImportFileResult, ImportOutcome, ImportedFile};
use lh_server::App;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::HttpState;

/// `readOrganizationAction`'s bound. TS:
/// `src/server/source-organization.ts:77` (`64 * 1024`).
const MAX_ORGANIZATION_ACTION_BYTES: usize = 64 * 1024;

/// TS: `"Could not read the upload…"` (`app/api/graph/import/route.ts:92`).
const COULD_NOT_READ_UPLOAD_MESSAGE: &str =
    "Could not read the upload. It may be incomplete; please select the files again.";

fn json_at(status: StatusCode, value: Value) -> Response {
    (status, Json(value)).into_response()
}

fn ok(value: Value) -> Response {
    json_at(StatusCode::OK, value)
}

// ─── source directory serialization ─────────────────────────────────────────

/// One `SourceEntry` in the TS `read()` literal order per kind
/// (`server/source-organization.ts:18-25`): chats carry `chatKind`,
/// notes carry `filePath` before `createdAt`, missing ghosts carry
/// explicit `null`s.
fn entry_json(entry: &SourceEntry) -> Value {
    let mut obj = Map::new();
    obj.insert("id".into(), json!(entry.id));
    let opt = |value: &Option<String>| match value {
        Some(text) => Value::String(text.clone()),
        None => Value::Null,
    };
    match entry.kind {
        SourceEntryKind::Chat => {
            obj.insert("kind".into(), json!("chat"));
            if let Some(chat_kind) = &entry.chat_kind {
                obj.insert("chatKind".into(), json!(chat_kind));
            }
            obj.insert("label".into(), opt(&entry.label));
            obj.insert("createdAt".into(), opt(&entry.created_at));
        }
        SourceEntryKind::Notes => {
            obj.insert("kind".into(), json!("notes"));
            obj.insert("label".into(), opt(&entry.label));
            if let Some(file_path) = &entry.file_path {
                obj.insert("filePath".into(), json!(file_path));
            }
            obj.insert("createdAt".into(), opt(&entry.created_at));
        }
        SourceEntryKind::Missing => {
            obj.insert("kind".into(), json!("missing"));
            obj.insert("label".into(), Value::Null);
            obj.insert("createdAt".into(), Value::Null);
        }
    }
    Value::Object(obj)
}

/// `{organization, sources, ...extra}` — TS spreads
/// `sourceDirectory.read()` and appends its extras in call order.
fn directory_json(directory: &SourceDirectory, extra: Vec<(String, Value)>) -> Value {
    let mut obj = Map::new();
    obj.insert("organization".into(), directory.organization.to_value());
    obj.insert(
        "sources".into(),
        Value::Array(directory.sources.iter().map(entry_json).collect()),
    );
    for (key, value) in extra {
        obj.insert(key, value);
    }
    Value::Object(obj)
}

// ─── bounded body reads ─────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundedError {
    TooLarge,
    Incomplete,
}

fn declared_content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Stream `body` under a hard byte cap: a declared `Content-Length`
/// over the cap refuses before reading, and bytes actually read over
/// the cap refuse mid-stream (the stream is then dropped/cancelled).
/// parity: `lib/bounded-form-data.ts:6-43`,
/// `src/server/source-organization.ts:76-105`.
async fn read_bounded_body(
    headers: &HeaderMap,
    body: Body,
    max_bytes: usize,
) -> Result<Vec<u8>, BoundedError> {
    if let Some(declared) = declared_content_length(headers) {
        if declared > max_bytes as u64 {
            return Err(BoundedError::TooLarge);
        }
    }
    let mut stream = body.into_data_stream();
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut total: usize = 0;
    while let Some(item) = stream.next().await {
        match item {
            Ok(chunk) => {
                total += chunk.len();
                if total > max_bytes {
                    return Err(BoundedError::TooLarge);
                }
                chunks.push(chunk.to_vec());
            }
            Err(_) => return Err(BoundedError::Incomplete),
        }
    }
    Ok(chunks.concat())
}

/// `readOrganizationAction`: the bounded JSON action read. Errors are
/// the `SourceOrganizationInputError` messages (the route maps them
/// per-handler). parity: `src/server/source-organization.ts:76-105`.
async fn read_organization_action(request: Request) -> Result<Value, String> {
    let (parts, body) = request.into_parts();
    let bytes = match read_bounded_body(&parts.headers, body, MAX_ORGANIZATION_ACTION_BYTES).await {
        Ok(bytes) => bytes,
        Err(BoundedError::TooLarge) => {
            return Err("Source organization request is too large.".into())
        }
        Err(BoundedError::Incomplete) => {
            return Err("Could not read source organization action.".into())
        }
    };
    serde_json::from_slice(&bytes)
        .map_err(|_| "Could not read source organization action.".to_string())
}

// ─── GET / POST / DELETE /api/graph/sources ─────────────────────────────────

/// `GET /api/graph/sources` — `sourceDirectory.read()`. parity:
/// `app/api/graph/sources/route.ts:6-9` (any read failure → the
/// generic 500).
pub async fn get_sources(State(state): State<HttpState>) -> Response {
    match state.app.source_directory() {
        Ok(directory) => ok(directory_json(&directory, Vec::new())),
        Err(_) => json_at(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "Could not read source organization." }),
        ),
    }
}

/// `POST /api/graph/sources` — `sourceDirectory.change(...)`.
/// parity: `app/api/graph/sources/route.ts:22-28` with
/// `change()` in `lh_server::app_h3s` (validation → 400 with the
/// `SourceOrganizationInputError` message; anything else → the
/// generic 500). The TS route has no `finally` emit; its
/// `sources-changed`/`chats-changed` frames come from the store
/// write / chat rename inside `change()` (see `app_h3s`).
pub async fn post_sources(State(state): State<HttpState>, request: Request) -> Response {
    let raw = match read_organization_action(request).await {
        Ok(raw) => raw,
        Err(message) => return json_at(StatusCode::BAD_REQUEST, json!({ "error": message })),
    };
    match state.app.source_directory_change(&raw).await {
        Ok(outcome) => {
            let mut extra = Vec::new();
            if let Some(created) = outcome.created_folder_id {
                extra.push(("createdFolderId".into(), json!(created)));
            }
            ok(directory_json(&outcome.directory, extra))
        }
        Err(SourceChangeError::Input(message)) => {
            json_at(StatusCode::BAD_REQUEST, json!({ "error": message }))
        }
        Err(SourceChangeError::Other(_)) => json_at(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "Could not save source organization." }),
        ),
    }
}

/// `DELETE /api/graph/sources` — `deleteSources(...)`. parity:
/// `app/api/graph/sources/route.ts:11-20`: `SourceDeletionError` →
/// `{error, code}` at its status; `SourceOrganizationInputError`
/// (the bounded read) → 400 `{error}`; anything else → the generic
/// 500. The Rust service surfaces store failures as a 500
/// `SourceDeletionError` (code `"error"`, D64); the route's generic
/// text is restored here. `finally` emits run on every path.
pub async fn delete_sources(State(state): State<HttpState>, request: Request) -> Response {
    let response = async {
        let raw = match read_organization_action(request).await {
            Ok(raw) => raw,
            Err(message) => return json_at(StatusCode::BAD_REQUEST, json!({ "error": message })),
        };
        match state.app.delete_sources(&raw).await {
            Ok(out) => ok(directory_json(
                &out.directory,
                vec![("graphRevision".into(), json!(out.graph_revision))],
            )),
            Err(e) if e.status == 500 => json_at(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                    "error": "Could not finish source deletion. Some entries may already have been removed; refresh or retry."
                }),
            ),
            Err(e) => {
                let status =
                    StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                json_at(status, json!({ "error": e.message, "code": e.code }))
            }
        }
    }
    .await;
    state.app.emit_deletion_finally_events();
    response
}

#[derive(Debug, Deserialize)]
pub struct FolderDeleteQuery {
    pub mode: Option<String>,
}

/// `DELETE /api/graph/sources/folders/{id}?mode=…` — the sidebar's
/// folder delete under the reviewed scope. parity:
/// `.../sources/folders/[id]/route.ts:13-24`: the bounded body read
/// (`readOrganizationAction`) runs first — its failures map to 400
/// `{error, code: "bad_folder_scope"}` — then `mode` validation and
/// the scope check inside `App::delete_folder_with_sessions`
/// (`bad_mode`/`bad_folder_scope`/… as `SourceDeletionError`s);
/// other failures → the generic 500 with `code: "error"`. Success
/// spreads `{ok: true, …}` over the directory + revision +
/// `deletedChatIds`. `finally` emits run on every path.
pub async fn delete_folder(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    Query(query): Query<FolderDeleteQuery>,
    request: Request,
) -> Response {
    let response = async {
        let raw = match read_organization_action(request).await {
            Ok(raw) => raw,
            Err(message) => {
                return json_at(
                    StatusCode::BAD_REQUEST,
                    json!({ "error": message, "code": "bad_folder_scope" }),
                )
            }
        };
        let mode = query.mode.unwrap_or_default();
        match state.app.delete_folder_with_sessions(&id, &mode, &raw).await {
            Ok(out) => ok(directory_json(
                &out.directory,
                vec![
                    ("ok".into(), json!(true)),
                    ("graphRevision".into(), json!(out.graph_revision)),
                    ("deletedChatIds".into(), json!(out.deleted_chat_ids)),
                ],
            )),
            Err(e) if e.status == 500 => json_at(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                    "error": "Could not finish deleting the folder. Some sessions may already have been removed; refresh or retry.",
                    "code": "error"
                }),
            ),
            Err(e) => {
                let status =
                    StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                json_at(status, json!({ "error": e.message, "code": e.code }))
            }
        }
    }
    .await;
    state.app.emit_deletion_finally_events();
    response
}

// ─── multipart parsing (hand-rolled, bounded by the caller) ─────────────────

#[derive(Debug, Clone, PartialEq)]
struct MultipartPart {
    name: String,
    /// `Some` (even empty) for file parts, `None` for text fields —
    /// TS `File` vs string in the `FormData` (`route.ts:94,105`).
    filename: Option<String>,
    data: Vec<u8>,
}

fn find_subslice(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() || from > haystack.len() - needle.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|index| index + from)
}

fn multipart_boundary(content_type: &str) -> Option<String> {
    let mut params = content_type.split(';');
    let mime = params.next()?.trim();
    if !mime.eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    for param in params {
        let Some((key, value)) = param.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("boundary") {
            let value = value.trim();
            let value = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
                &value[1..value.len() - 1]
            } else {
                value
            };
            if value.is_empty() {
                return None;
            }
            return Some(value.to_string());
        }
    }
    None
}

fn split_header_params(value: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in value.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
        } else if in_quotes && ch == '\\' {
            current.push(ch);
            escaped = true;
        } else if ch == '"' {
            in_quotes = !in_quotes;
            current.push(ch);
        } else if ch == ';' && !in_quotes {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    parts.push(current);
    parts
}

fn unquote_header_value(value: &str) -> String {
    let inner = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        &value[1..value.len() - 1]
    } else {
        value
    };
    let mut out = String::with_capacity(inner.len());
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else {
            out.push(ch);
        }
    }
    out
}

/// `(name, filename)` from a part's `Content-Disposition` header.
fn parse_disposition(headers: &str) -> Option<(String, Option<String>)> {
    for line in headers.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("content-disposition") {
            continue;
        }
        let mut name = None;
        let mut filename = None;
        for token in split_header_params(value) {
            let Some((param, param_value)) = token.trim().split_once('=') else {
                continue;
            };
            let parsed = unquote_header_value(param_value.trim());
            match param.trim().to_ascii_lowercase().as_str() {
                "name" => name = Some(parsed),
                "filename" => filename = Some(parsed),
                _ => {}
            }
        }
        return name.map(|name| (name, filename));
    }
    None
}

/// Parse a whole multipart body. Refuses (TS `formData()` throwing)
/// when the content type has no boundary, a part has no header/body
/// separator or disposition name, or the closing `--boundary--`
/// never arrives (truncated upload). A part body is everything up to
/// the CRLF preceding the next delimiter line, as in RFC 7578.
fn parse_multipart(body: &[u8], content_type: &str) -> Result<Vec<MultipartPart>, ()> {
    let boundary = multipart_boundary(content_type).ok_or(())?;
    let delimiter = format!("--{boundary}").into_bytes();
    let mut crlf_delimiter = b"\r\n".to_vec();
    crlf_delimiter.extend_from_slice(&delimiter);
    let mut position = find_subslice(body, &delimiter, 0).ok_or(())?;
    let mut parts = Vec::new();
    loop {
        let after = position + delimiter.len();
        if body.get(after..after + 2) == Some(b"--") {
            return Ok(parts);
        }
        let mut cursor = after;
        while matches!(body.get(cursor), Some(b' ' | b'\t')) {
            cursor += 1;
        }
        if body.get(cursor..cursor + 2) == Some(b"\r\n") {
            cursor += 2;
        } else if body.get(cursor) == Some(&b'\n') {
            cursor += 1;
        } else {
            return Err(());
        }
        let (header_len, separator_len) = match find_subslice(&body[cursor..], b"\r\n\r\n", 0) {
            Some(index) => (index, 4),
            None => (find_subslice(&body[cursor..], b"\n\n", 0).ok_or(())?, 2),
        };
        let headers = String::from_utf8_lossy(&body[cursor..cursor + header_len]).into_owned();
        let data_start = cursor + header_len + separator_len;
        let data_end = find_subslice(body, &crlf_delimiter, data_start).ok_or(())?;
        let (name, filename) = parse_disposition(&headers).ok_or(())?;
        parts.push(MultipartPart {
            name,
            filename,
            data: body[data_start..data_end].to_vec(),
        });
        position = data_end + 2;
    }
}

// ─── POST /api/graph/import ─────────────────────────────────────────────────

fn whole_request_error(status: StatusCode, error: &str) -> Response {
    json_at(status, json!({ "results": [], "error": error }))
}

/// One file's `ImportResult` wire shape. parity:
/// `app/api/graph/import/route.ts:36-53` — `stats` only when the
/// service carries stats (completed + pipeline failures), `code`/
/// `missing`/`provider`/`slots` only for the config refusals,
/// `notice` only for converted PDFs, `error` only on failure.
fn import_result_json(result: &ImportFileResult) -> Value {
    let mut obj = Map::new();
    obj.insert("requestIndex".into(), json!(result.request_index));
    obj.insert("outcome".into(), json!(result.outcome.as_str()));
    obj.insert("filePath".into(), json!(result.file_path));
    obj.insert("ok".into(), json!(result.ok));
    if let Some(stats) = &result.stats {
        obj.insert(
            "stats".into(),
            serde_json::to_value(stats).unwrap_or(Value::Null),
        );
    }
    if let Some(error) = &result.error {
        obj.insert("error".into(), json!(error));
    }
    if let Some(code) = &result.code {
        obj.insert("code".into(), json!(code));
    }
    if !result.missing.is_empty() {
        obj.insert("missing".into(), json!(result.missing));
    }
    if let Some(provider) = &result.provider {
        obj.insert("provider".into(), json!(provider));
        obj.insert("slots".into(), json!(result.slots));
    }
    if let Some(notice) = &result.notice {
        obj.insert("notice".into(), json!(notice));
    }
    Value::Object(obj)
}

fn refused_result(request_index: usize, file_path: String, error: &str) -> ImportFileResult {
    ImportFileResult {
        request_index,
        file_path,
        outcome: ImportOutcome::Failed,
        ok: false,
        stats: None,
        error: Some(error.to_string()),
        code: None,
        missing: Vec::new(),
        provider: None,
        slots: Vec::new(),
        notice: None,
    }
}

struct ImportWorkItem {
    request_index: usize,
    file_path: String,
    file_name: String,
    bytes: Vec<u8>,
}

/// One file through the 3-wide pool: the route-level refusals first
/// (extension gate, then — for non-PDFs — the plain-text zero-byte
/// heuristic), exactly as TS `readNotesFile` (`route.ts:61-82`).
/// Accepted bytes go through the `lh-server` import seam
/// (`App::import_notes`), which performs the PDF sniff + page-marked
/// Markdown conversion (`PdfiumEngine` extract reshaped to
/// `joinPages` form, `extraction.rs pdf_notes_text`), the text
/// decode, and the pipeline — carrying the same refusal strings and
/// the PDF `notice`. A refusal here submits nothing (no source
/// record, no model call), in both layers.
async fn import_one_file(app: App, item: ImportWorkItem) -> ImportFileResult {
    // TS route `finally { emit("sources-changed", {}) }` (`route.ts:140`)
    // has no `AppEvent` variant to ride yet (see `app_h3s`).
    let ImportWorkItem {
        request_index,
        file_path,
        file_name,
        bytes,
    } = item;
    let result = if !supported_import_extension(&file_name) {
        refused_result(request_index, file_path.clone(), UNSUPPORTED_TYPE_MESSAGE)
    } else if !is_pdf_bytes(&bytes) && check_plain_text_bytes(&bytes).is_err() {
        refused_result(request_index, file_path.clone(), NOT_PLAIN_TEXT_MESSAGE)
    } else {
        match app
            .import_notes(vec![ImportedFile {
                path: file_path.clone(),
                bytes,
            }])
            .await
        {
            Ok(mut results) if !results.is_empty() => {
                let mut result = results.remove(0);
                result.request_index = request_index;
                result
            }
            Ok(_) => refused_result(request_index, file_path.clone(), NO_FILES_MESSAGE),
            Err(e) => ImportFileResult {
                request_index,
                file_path: file_path.clone(),
                outcome: e.outcome(),
                ok: false,
                stats: Some(e.partial_stats()),
                error: Some(e.message()),
                code: None,
                missing: Vec::new(),
                provider: None,
                slots: Vec::new(),
                notice: None,
            },
        }
    };
    result
}

/// `POST /api/graph/import` — multipart `files` (+ optional `paths`)
/// in, one `{results}` out. parity: `app/api/graph/import/route.ts:84-145`:
/// bounded body (`MAX_IMPORT_BODY_BYTES`, declared then streamed →
/// 413 `FormBodyLimitError` shape; unreadable/malformed → 400),
/// aggregate `MAX_IMPORT_BYTES` → 413, no files → 400 `"no files"`,
/// `paths` shape + `validNotesPath` for every file → 400, all before
/// any conversion or model call; then a 3-wide completion-order
/// pool whose results are keyed by `requestIndex`.
pub async fn post_import(State(state): State<HttpState>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body_bytes =
        match read_bounded_body(&parts.headers, body, MAX_IMPORT_BODY_BYTES as usize).await {
            Ok(bytes) => bytes,
            Err(BoundedError::TooLarge) => {
                return whole_request_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    IMPORT_BODY_TOO_LARGE_MESSAGE,
                )
            }
            Err(BoundedError::Incomplete) => {
                return whole_request_error(StatusCode::BAD_REQUEST, COULD_NOT_READ_UPLOAD_MESSAGE)
            }
        };
    let form = match parse_multipart(&body_bytes, &content_type) {
        Ok(parts) => parts,
        Err(()) => {
            return whole_request_error(StatusCode::BAD_REQUEST, COULD_NOT_READ_UPLOAD_MESSAGE)
        }
    };
    // `form.getAll("files")` filtered to File parts (`route.ts:94`).
    let files: Vec<&MultipartPart> = form
        .iter()
        .filter(|part| part.name == "files" && part.filename.is_some())
        .collect();
    let total_size: u64 = files.iter().map(|part| part.data.len() as u64).sum();
    if total_size > MAX_IMPORT_BYTES {
        return whole_request_error(StatusCode::PAYLOAD_TOO_LARGE, TOO_BIG_MESSAGE);
    }
    if files.is_empty() {
        return whole_request_error(StatusCode::BAD_REQUEST, NO_FILES_MESSAGE);
    }
    // Supplied `paths`: a file part in this field is a non-string
    // entry (`route.ts:104-107`).
    let supplied: Vec<Option<String>> = form
        .iter()
        .filter(|part| part.name == "paths")
        .map(|part| match &part.filename {
            Some(_) => None,
            None => Some(String::from_utf8_lossy(&part.data).into_owned()),
        })
        .collect();
    if !supplied.is_empty()
        && (supplied.len() != files.len() || supplied.iter().any(Option::is_none))
    {
        return whole_request_error(StatusCode::BAD_REQUEST, "Invalid import paths");
    }
    let file_names: Vec<String> = files
        .iter()
        .map(|part| part.filename.clone().unwrap_or_default())
        .collect();
    let paths: Vec<String> = if supplied.is_empty() {
        file_names.clone()
    } else {
        supplied.into_iter().map(Option::unwrap).collect()
    };
    if paths
        .iter()
        .zip(&file_names)
        .any(|(path, name)| !valid_notes_path(path, name))
    {
        return whole_request_error(StatusCode::BAD_REQUEST, UNSAFE_IMPORT_PATH_MESSAGE);
    }
    let queue: Vec<ImportWorkItem> = files
        .iter()
        .enumerate()
        .map(|(index, part)| ImportWorkItem {
            request_index: index,
            file_path: paths[index].clone(),
            file_name: file_names[index].clone(),
            bytes: part.data.clone(),
        })
        .collect();
    let app = state.app.clone();
    let results: Vec<Value> = futures_util::stream::iter(queue)
        .map(|item| {
            let app = app.clone();
            async move { import_result_json(&import_one_file(app, item).await) }
        })
        .buffer_unordered(3)
        .collect()
        .await;
    ok(json!({ "results": results }))
}

/// The graph-sources/import router (paths relative to the `/api`
/// nest): mount-ready for `routes.rs` or direct use in tests.
pub fn router(state: HttpState) -> Router {
    Router::new()
        .route(
            "/graph/sources",
            get(get_sources).post(post_sources).delete(delete_sources),
        )
        .route("/graph/sources/folders/{id}", delete(delete_folder))
        .route("/graph/import", post(post_import))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::future::Future;
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    use axum::body::{to_bytes, Body};
    use axum::http::Request as HttpRequest;
    use lh_core::chat::ChatRecord;
    use lh_core::graph::NotesSource;
    use lh_core::ids::now_iso;
    use lh_core::notes_limits::notes_source_id;
    use lh_pi_client::SidecarConfig;
    use lh_pi_protocol::{FauxScript, FauxStep};
    use lh_server::extraction::ExtractionPhase;
    use lh_server::{Aborted, PrepareStages};
    use serde_json::json;
    use tower::ServiceExt;

    // ─── harness (temp data dir + faux queues, the conformance shape) ───

    fn step(content: Vec<Value>) -> FauxStep {
        FauxStep {
            content,
            ..Default::default()
        }
    }

    fn tool_call(id: &str, name: &str, args: Value) -> Value {
        json!({"type": "toolCall", "id": id, "name": name, "arguments": args})
    }

    fn extractor_script(call_id: &str, propositions: Value) -> FauxScript {
        FauxScript {
            steps: vec![step(vec![tool_call(
                call_id,
                "submit_findings",
                json!({"propositions": propositions, "chains": []}),
            )])],
        }
    }

    fn review_script(call_id: &str) -> FauxScript {
        FauxScript {
            steps: vec![step(vec![tool_call(
                call_id,
                "submit_review",
                json!({"links": []}),
            )])],
        }
    }

    fn prop(id: &str, name: &str, statement: &str) -> Value {
        json!({"id": id, "name": name, "statement": statement})
    }

    async fn app_with(
        job_scripts: Vec<(&str, Vec<FauxScript>)>,
        prepare_stages: Option<PrepareStages>,
    ) -> (App, tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let settings = json!({
            "version": 1,
            "models": {"cheap": {"model": {"provider": "faux", "id": "faux"}}},
        });
        std::fs::write(
            data_dir.join("settings.json"),
            serde_json::to_string(&settings).unwrap(),
        )
        .unwrap();
        let mut map: HashMap<String, VecDeque<FauxScript>> = HashMap::new();
        for (kind, scripts) in job_scripts {
            map.insert(kind.to_string(), VecDeque::from(scripts));
        }
        let config = lh_server::AppConfig {
            data_dir: data_dir.clone(),
            auth_file: dir.path().join("auth.json"),
            sidecar: SidecarConfig::discover(),
            faux_scripts: Some(Arc::new(Mutex::new(VecDeque::new()))),
            job_faux_scripts: Some(Arc::new(Mutex::new(map))),
            enable_compaction: true,
            enable_extraction: true,
            prepare_stages,
        };
        (App::start(config).await.expect("start"), dir, data_dir)
    }

    fn test_router(app: &App) -> Router {
        router(HttpState::new(app.clone()))
    }

    async fn call(router: Router, request: HttpRequest<Body>) -> (StatusCode, Value) {
        let response = router.oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1 << 20).await.unwrap();
        let value =
            serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("not JSON ({e}): {bytes:?}"));
        (parts.status, value)
    }

    fn json_request(method: &str, path: &str, value: &Value) -> HttpRequest<Body> {
        HttpRequest::builder()
            .method(method)
            .uri(format!("http://localhost{path}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(value).unwrap()))
            .unwrap()
    }

    fn raw_request(
        method: &str,
        path: &str,
        headers: &[(&str, String)],
        bytes: Vec<u8>,
    ) -> HttpRequest<Body> {
        let mut builder = HttpRequest::builder()
            .method(method)
            .uri(format!("http://localhost{path}"));
        for (name, value) in headers {
            builder = builder.header(*name, value.clone());
        }
        builder.body(Body::from(bytes)).unwrap()
    }

    fn seed_chat(data_dir: &Path, id: &str, title: &str) {
        let mut record = ChatRecord::new(id.into(), title.into(), now_iso());
        record.0.insert("title".into(), json!(title));
        lh_store::ChatStore::new(data_dir).save(&record).unwrap();
    }

    fn seed_notes_source(data_dir: &Path, file_path: &str) -> String {
        let id = notes_source_id(file_path);
        lh_store::GraphStore::new(data_dir)
            .upsert_source(&NotesSource {
                id: id.clone(),
                file_path: file_path.into(),
                imported_at: now_iso(),
                content_fp: None,
                extractions: None,
                extra: Default::default(),
            })
            .unwrap();
        id
    }

    /// Build a multipart body the way a browser `FormData` would.
    fn multipart_body(files: &[(&str, &[u8])], paths: Option<&[&str]>) -> (Vec<u8>, String) {
        let boundary = "lhTestBoundary42";
        let mut body: Vec<u8> = Vec::new();
        for (name, bytes) in files {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; \
                     filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(bytes);
            body.extend_from_slice(b"\r\n");
        }
        if let Some(paths) = paths {
            for path in paths {
                body.extend_from_slice(
                    format!(
                        "--{boundary}\r\nContent-Disposition: form-data; \
                         name=\"paths\"\r\n\r\n{path}\r\n"
                    )
                    .as_bytes(),
                );
            }
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        (body, format!("multipart/form-data; boundary={boundary}"))
    }

    fn import_request(bytes: Vec<u8>, content_type: &str) -> HttpRequest<Body> {
        raw_request(
            "POST",
            "/graph/import",
            &[(header::CONTENT_TYPE.as_str(), content_type.to_string())],
            bytes,
        )
    }

    fn result_by_index(results: &[Value], index: u64) -> &Value {
        results
            .iter()
            .find(|r| r["requestIndex"] == json!(index))
            .unwrap_or_else(|| panic!("result for requestIndex {index} in {results:?}"))
    }

    // parity: `app/api/graph/sources/route.ts:6-9` GET over
    // `sourceDirectory.read()` — the empty directory shape.
    #[tokio::test]
    async fn get_sources_empty_directory() {
        let (app, _dir, _data) = app_with(vec![], None).await;
        let request = HttpRequest::builder()
            .method("GET")
            .uri("http://localhost/graph/sources")
            .body(Body::empty())
            .unwrap();
        let (status, body) = call(test_router(&app), request).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({
                "organization": {"version": 1, "folders": [], "placements": {}},
                "sources": []
            })
        );
    }

    // parity: `app/api/graph/sources/route.ts:22-28` POST →
    // `sourceDirectory.change()` (`server/source-organization.ts:29-53`):
    // create/rename folder, move a source, rename a chat and a notes
    // source; invalid actions 400 with the parser's message.
    #[tokio::test]
    async fn post_org_actions_rename_move_and_invalid() {
        let (app, _dir, data_dir) = app_with(vec![], None).await;
        seed_chat(&data_dir, "chat_org", "Original Title");
        let src_id = seed_notes_source(&data_dir, "refs/alpha.md");
        let router = test_router(&app);

        let (status, body) = call(
            router.clone(),
            json_request(
                "POST",
                "/graph/sources",
                &json!({"action": "create-folder", "name": "Study", "parentId": null}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let folder_id = body["createdFolderId"]
            .as_str()
            .expect("createdFolderId")
            .to_string();
        assert_eq!(body["organization"]["folders"][0]["name"], "Study");

        let (status, body) = call(
            router.clone(),
            json_request(
                "POST",
                "/graph/sources",
                &json!({"action": "rename-folder", "id": folder_id, "name": "Renamed"}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["organization"]["folders"][0]["name"], "Renamed");
        assert!(
            body["createdFolderId"].is_null(),
            "only creates carry it: {body}"
        );

        let (status, body) = call(
            router.clone(),
            json_request("POST", "/graph/sources", &json!({"action": "move", "kind": "source", "id": "chat_org", "parentId": folder_id})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["organization"]["placements"]["chat_org"]["folderId"],
            json!(folder_id)
        );

        // Chat rename routes to the chat store (title is the label).
        let (status, body) = call(
            router.clone(),
            json_request(
                "POST",
                "/graph/sources",
                &json!({"action": "rename-source", "id": "chat_org", "name": "New Title"}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let chat = body["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == "chat_org")
            .unwrap();
        assert_eq!(chat["label"], "New Title");
        assert_eq!(chat["kind"], "chat");

        // Notes rename writes the placement name (label projection).
        let (status, body) = call(
            router.clone(),
            json_request(
                "POST",
                "/graph/sources",
                &json!({"action": "rename-source", "id": src_id, "name": "Renamed Alpha"}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let notes = body["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == src_id)
            .unwrap();
        assert_eq!(notes["label"], "Renamed Alpha");
        assert_eq!(notes["filePath"], "refs/alpha.md");

        // Invalid action + unknown source → 400 parser messages.
        let (status, body) = call(
            router.clone(),
            json_request("POST", "/graph/sources", &json!({"action": "bogus"})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body,
            json!({"error": "Unknown source organization action."})
        );

        let (status, body) = call(
            router.clone(),
            json_request(
                "POST",
                "/graph/sources",
                &json!({"action": "move", "kind": "source", "id": "nope", "parentId": null}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, json!({"error": "Source no longer exists."}));
    }

    // parity: `app/api/graph/sources/route.ts:11-20` DELETE →
    // `deleteSources(parseSourceDeletion)` (`server/source-deletion.ts:14-25`):
    // the boolean gate runs before the id arrays.
    #[tokio::test]
    async fn delete_sources_bad_scope_400() {
        let (app, _dir, _data) = app_with(vec![], None).await;
        let router = test_router(&app);

        let (status, body) = call(
            router.clone(),
            json_request("DELETE", "/graph/sources", &json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body,
            json!({
                "error": "Session deletion must be explicitly selected or declined.",
                "code": "invalid_source_deletion"
            })
        );

        let (status, body) = call(
            router.clone(),
            json_request(
                "DELETE",
                "/graph/sources",
                &json!({"sourceIds": [], "folderIds": [], "deleteSessions": false}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Select at least one source or folder.");
        assert_eq!(body["code"], "invalid_source_deletion");
    }

    // parity: `server/source-deletion.ts:34` — a selected source
    // while any extraction runs refuses 409 `extraction_running`
    // (the import's queued preparation row is the running run).
    #[tokio::test]
    async fn delete_sources_blocked_409_while_extracting() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let gate2 = gate.clone();
        let prepare: PrepareStages = Arc::new(move || {
            let gate = gate2.clone();
            Box::pin(async move {
                gate.notified().await;
                Ok(())
            }) as Pin<Box<dyn Future<Output = Result<(), Aborted>> + Send>>
        });
        let (app, _dir, data_dir) = app_with(vec![], Some(prepare)).await;
        seed_chat(&data_dir, "chat_blocked", "Blocked Chat");

        let src_id = notes_source_id("blocked.md");
        let app_spawn = app.clone();
        let import = tokio::spawn(async move {
            app_spawn
                .import_notes(vec![lh_server::extraction::ImportedFile {
                    path: "blocked.md".into(),
                    bytes: b"# Blocked\nText.\n".to_vec(),
                }])
                .await
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !app
            .extraction_statuses()
            .iter()
            .any(|run| run.chat_id == src_id && run.phase == ExtractionPhase::Queued)
        {
            assert!(
                std::time::Instant::now() < deadline,
                "queued row never appeared"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        let (status, body) = call(
            test_router(&app),
            json_request(
                "DELETE",
                "/graph/sources",
                &json!({"sourceIds": ["chat_blocked"], "folderIds": [], "deleteSessions": false}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(
            body,
            json!({
                "error": "An extraction is running — try again when the activity dock drains.",
                "code": "extraction_running"
            })
        );

        assert!(app.abort_extraction(&src_id));
        let _ = import.await.expect("import task");
    }

    // parity: `.../sources/folders/[id]/route.ts:13-24` — bad mode
    // 400 `bad_mode`; missing/invalid scope body 400
    // `bad_folder_scope`; a reviewed-scope success deletes the
    // folder and its session (`{ok: true, …deletedChatIds}`).
    #[tokio::test]
    async fn delete_folder_bad_mode_scope_and_success() {
        let (app, _dir, data_dir) = app_with(vec![], None).await;
        seed_chat(&data_dir, "chat_folder", "Folder Chat");
        let router = test_router(&app);

        let (status, body) = call(
            router.clone(),
            json_request(
                "POST",
                "/graph/sources",
                &json!({"action": "create-folder", "name": "F", "parentId": null}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let folder_id = body["createdFolderId"].as_str().unwrap().to_string();

        let path = format!("/graph/sources/folders/{folder_id}");
        let scope =
            json!({"parentId": null, "folderIds": [folder_id], "chatIds": [], "noteIds": []});

        let (status, body) = call(
            router.clone(),
            json_request("DELETE", &format!("{path}?mode=bogus"), &scope),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body,
            json!({"error": "mode must be \"preserve-graph\" or \"delete-nodes\"", "code": "bad_mode"})
        );

        let (status, body) = call(
            router.clone(),
            json_request("DELETE", &format!("{path}?mode=preserve-graph"), &json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body,
            json!({"error": "A folder deletion must include the reviewed scope.", "code": "bad_folder_scope"})
        );

        // Unreadable JSON body: readOrganizationAction's InputError,
        // mapped by the folder route to bad_folder_scope.
        let (status, body) = call(
            router.clone(),
            raw_request(
                "DELETE",
                &format!("{path}?mode=preserve-graph"),
                &[(header::CONTENT_TYPE.as_str(), "application/json".into())],
                b"{not json".to_vec(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["code"], "bad_folder_scope");
        assert_eq!(body["error"], "Could not read source organization action.");

        // Reviewed-scope success: move the chat in, then delete.
        let (status, body) = call(
            router.clone(),
            json_request("POST", "/graph/sources", &json!({"action": "move", "kind": "source", "id": "chat_folder", "parentId": folder_id})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let scope = json!({"parentId": null, "folderIds": [folder_id], "chatIds": ["chat_folder"], "noteIds": []});
        let (status, body) = call(
            router.clone(),
            json_request("DELETE", &format!("{path}?mode=preserve-graph"), &scope),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], json!(true));
        assert_eq!(body["deletedChatIds"], json!(["chat_folder"]));
        assert_eq!(body["organization"]["folders"], json!([]));
        assert!(
            !body["sources"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["id"] == "chat_folder"),
            "session gone: {body}"
        );
    }

    // parity: `app/api/graph/import/route.ts:84-111` whole-request
    // preflight — malformed upload 400, declared-oversize 413,
    // no-files 400, unsafe supplied path 400.
    #[tokio::test]
    async fn import_whole_request_preflight_refusals() {
        let (app, _dir, _data) = app_with(vec![], None).await;
        let router = test_router(&app);

        // Non-multipart body.
        let (status, body) = call(
            router.clone(),
            import_request(b"not multipart".to_vec(), "text/plain"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body,
            json!({"results": [], "error": COULD_NOT_READ_UPLOAD_MESSAGE})
        );

        // Declared Content-Length over the body cap → 413 before
        // parsing (bounded-form-data.ts:8-11).
        let (bytes, content_type) = multipart_body(&[("a.md", b"# A\n")], None);
        let req = raw_request(
            "POST",
            "/graph/import",
            &[
                (header::CONTENT_TYPE.as_str(), content_type),
                (
                    header::CONTENT_LENGTH.as_str(),
                    (MAX_IMPORT_BODY_BYTES + 1).to_string(),
                ),
            ],
            bytes,
        );
        let (status, body) = call(router.clone(), req).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(
            body,
            json!({"results": [], "error": IMPORT_BODY_TOO_LARGE_MESSAGE})
        );

        // Valid multipart, no files.
        let (bytes, content_type) = multipart_body(&[], None);
        let (status, body) = call(router.clone(), import_request(bytes, &content_type)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, json!({"results": [], "error": "no files"}));

        // Unsafe supplied relative path refuses the whole request.
        let (bytes, content_type) =
            multipart_body(&[("notes.md", b"# Notes\n")], Some(&["../notes.md"]));
        let (status, body) = call(router.clone(), import_request(bytes, &content_type)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body,
            json!({"results": [], "error": UNSAFE_IMPORT_PATH_MESSAGE})
        );
    }

    // parity: `app/api/graph/import/route.ts:61-82,114-143` — the
    // 3-wide pool's per-file outcomes keyed by requestIndex:
    // unsupported extension and unreadable PDF refuse before the
    // pipeline; the .md completes through the faux extractor.
    #[tokio::test]
    async fn import_mixed_results_keyed_by_request_index() {
        let (app, _dir, _data) = app_with(
            vec![
                (
                    "extractor",
                    vec![extractor_script(
                        "c1",
                        json!([prop("p1", "Alpha", "Alpha is the foundation.",)]),
                    )],
                ),
                ("auditor", vec![review_script("r1")]),
            ],
            None,
        )
        .await;
        let (bytes, content_type) = multipart_body(
            &[
                ("deck.pptx", b"plain words"),
                ("notes.md", b"# Alpha\nAlpha is the foundation.\n"),
                ("broken.pdf", b"%PDF-1.4\nnot really a pdf"),
            ],
            None,
        );
        let (status, body) = call(test_router(&app), import_request(bytes, &content_type)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let results = body["results"].as_array().expect("results").clone();
        assert_eq!(results.len(), 3);

        let refused = result_by_index(&results, 0);
        assert_eq!(refused["filePath"], "deck.pptx");
        assert_eq!(refused["outcome"], "failed");
        assert_eq!(refused["ok"], json!(false));
        assert_eq!(refused["error"], UNSUPPORTED_TYPE_MESSAGE);
        assert!(refused["stats"].is_null());

        let done = result_by_index(&results, 1);
        assert_eq!(done["filePath"], "notes.md");
        assert_eq!(done["outcome"], "completed");
        assert_eq!(done["ok"], json!(true));
        assert_eq!(done["stats"]["nodes"], 1);

        let pdf = result_by_index(&results, 2);
        assert_eq!(pdf["filePath"], "broken.pdf");
        assert_eq!(pdf["outcome"], "failed");
        assert_eq!(pdf["error"], "Could not open this PDF.");
    }

    // parity: `app/api/graph/import/route.ts:64-79` — a %PDF- file
    // converts to page-marked Markdown in the seam and completes
    // with the scanner notice (oracle fixture, faux extractor).
    #[tokio::test]
    async fn import_pdf_completes_with_notice() {
        let (app, _dir, _data) = app_with(
            vec![
                (
                    "extractor",
                    vec![extractor_script(
                        "c1",
                        json!([prop("p1", "Calculus", "Calculus studies change.",)]),
                    )],
                ),
                ("auditor", vec![review_script("r1")]),
            ],
            None,
        )
        .await;
        let fixture = PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../learnharness/tests/fixtures/sample-3page.pdf"
        ));
        let pdf = std::fs::read(&fixture).expect("oracle fixture readable (read-only)");
        let (bytes, content_type) = multipart_body(&[("lecture.pdf", &pdf)], None);
        let (status, body) = call(test_router(&app), import_request(bytes, &content_type)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let results = body["results"].as_array().expect("results");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["outcome"], "completed");
        assert_eq!(results[0]["ok"], json!(true));
        assert_eq!(results[0]["stats"]["nodes"], 1);
        assert_eq!(results[0]["notice"], "Scanned pages may have errors.");
    }
}

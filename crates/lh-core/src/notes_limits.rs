//! Notes-import limits and validators (pure). TS:
//! `learnharness/lib/notes-import-limits.ts` (constants, extension list,
//! `validNotesPath`), the import route's per-request checks
//! (`app/api/graph/import/route.ts:55,84-111`, PDF classification at
//! `:60-82`), and the client queue's per-file classification order
//! (`components/notes-import-queue.ts:4-17,74-84`). Spec 04 §2.16.
//!
//! The TS limits live in `lib/` and in the route; they are ported here
//! core-side so the import pipeline validates against the same numbers
//! and error strings without HTTP types. There is no file-count limit
//! in TS: the aggregate byte limit (25 MiB per request) and the body
//! limit (26 MiB) are the only count-adjacent bounds.

use sha2::{Digest, Sha256};

use crate::compaction::utf16_len;

/// Per-request file bytes and the client per-file cap. 25 MiB (the
/// user-facing wording says "25 MB"; the value is mebibytes).
/// TS: `MAX_IMPORT_BYTES` (`lib/notes-import-limits.ts:2`).
pub const MAX_IMPORT_BYTES: u64 = 25 * 1024 * 1024;

/// Per-request body cap (multipart overhead allowance), checked on the
/// declared `Content-Length` and on bytes actually read.
/// TS: `MAX_IMPORT_BODY_BYTES` (`lib/notes-import-limits.ts:3`),
/// enforced in `lib/bounded-form-data.ts:6-43`.
pub const MAX_IMPORT_BODY_BYTES: u64 = 26 * 1024 * 1024;

/// PDF page cap for conversion.
/// TS: `MAX_PDF_PAGES` (`app/api/graph/import/route.ts:55`).
pub const MAX_PDF_PAGES: usize = 1000;

/// Maximum notes-path length in UTF-16 code units (JS `String.length`).
/// TS: the `<= 1024` bound in `validNotesPath`
/// (`lib/notes-import-limits.ts:15`).
pub const MAX_NOTES_PATH_UTF16_LEN: usize = 1024;

/// Accepted filename extensions (lowercase, no dot), in TS order.
/// TS: `IMPORT_EXTENSION_NAMES` (`lib/notes-import-limits.ts:6`).
pub const IMPORT_EXTENSION_NAMES: [&str; 8] =
    ["txt", "md", "markdown", "rst", "org", "adoc", "tex", "pdf"];

/// The picker `accept` attribute value derived from the extension list.
/// TS: `IMPORT_ACCEPT` (`lib/notes-import-limits.ts:8`).
pub const IMPORT_ACCEPT: &str = ".txt,.md,.markdown,.rst,.org,.adoc,.tex,.pdf";

/// Refusal for an off-list extension.
/// TS: `UNSUPPORTED_TYPE_MESSAGE` (`lib/notes-import-limits.ts:9`).
pub const UNSUPPORTED_TYPE_MESSAGE: &str =
    "This file type isn't supported. Use text, Markdown, or PDF.";

/// Aggregate/per-file size refusal. The wording says MB; the value is
/// MiB. TS: `notes-import-queue.ts:80`, `route.ts:96`.
pub const TOO_BIG_MESSAGE: &str = "Too big. Max 25 MB.";

/// Body-too-large refusal (413). TS: `route.ts:91`.
pub const IMPORT_BODY_TOO_LARGE_MESSAGE: &str = "Import request is too large. Select fewer files.";

/// Binary-heuristic refusal (zero byte in the first 8 KiB).
/// TS: `route.ts:65`.
pub const NOT_PLAIN_TEXT_MESSAGE: &str = "This file isn't plain text.";

/// PDF page-cap refusal. TS: `route.ts:73`.
pub const PDF_TOO_LONG_MESSAGE: &str = "Too long. Max 1,000 pages.";

/// PDF open failure. TS: `route.ts:71`.
pub const PDF_UNREADABLE_MESSAGE: &str = "Could not open this PDF.";

/// PDF with nothing extractable (no text pages). TS: `route.ts:76`.
pub const PDF_OCR_UNSUPPORTED_MESSAGE: &str = "OCR not supported yet.";

/// Any invalid supplied path (400). TS: `route.ts:110`.
pub const UNSAFE_IMPORT_PATH_MESSAGE: &str =
    "Import contains an unsafe or mismatched relative path";

/// Supplied `paths` field shape refusal (400). TS: `route.ts:106`.
pub const INVALID_IMPORT_PATHS_MESSAGE: &str = "Invalid import paths";

/// No-files refusal (400). TS: `route.ts:99`.
pub const NO_FILES_MESSAGE: &str = "no files";

/// A PDF is spotted by these bytes at offset 0, regardless of name.
/// TS: `PDF_MAGIC` (`route.ts:56`).
pub const PDF_MAGIC: &[u8; 5] = b"%PDF-";

/// Bytes scanned for the plain-text zero-byte heuristic.
/// TS: `bytes.subarray(0, 8192)` (`route.ts:65`).
pub const PLAIN_TEXT_SCAN_BYTES: usize = 8192;

/// The client/server extension test: `IMPORT_EXTENSIONS`
/// (`\.(?:txt|md|markdown|rst|org|adoc|tex|pdf)$`, case-insensitive,
/// (`lib/notes-import-limits.ts:7`). The dot must precede the extension
/// and the extension must end the name; a name that is exactly an
/// extension (`.md`) matches, as the regex does.
pub fn supported_import_extension(file_name: &str) -> bool {
    let bytes = file_name.as_bytes();
    IMPORT_EXTENSION_NAMES.iter().any(|ext| {
        let suffix_len = ext.len() + 1;
        bytes.len() >= suffix_len
            && bytes[bytes.len() - suffix_len] == b'.'
            && bytes[bytes.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes())
    })
}

/// [`supported_import_extension`] as a validator with the TS message.
pub fn check_supported_extension(file_name: &str) -> Result<(), String> {
    if supported_import_extension(file_name) {
        Ok(())
    } else {
        Err(UNSUPPORTED_TYPE_MESSAGE.to_string())
    }
}

/// One file over 25 MiB. TS (client): `file.size > MAX_IMPORT_BYTES`
/// (`notes-import-queue.ts:80`). Exactly the cap passes.
pub fn check_file_size(size: u64) -> Result<(), String> {
    if size > MAX_IMPORT_BYTES {
        Err(TOO_BIG_MESSAGE.to_string())
    } else {
        Ok(())
    }
}

/// Sum of file sizes over 25 MiB for one request. TS (server):
/// `files.reduce(...) > MAX_IMPORT_BYTES` (`route.ts:95-97`), checked
/// before the no-files and path checks. Exactly the cap passes.
pub fn check_total_file_size(sizes: &[u64]) -> Result<(), String> {
    let total = sizes
        .iter()
        .fold(0u64, |acc, size| acc.saturating_add(*size));
    if total > MAX_IMPORT_BYTES {
        Err(TOO_BIG_MESSAGE.to_string())
    } else {
        Ok(())
    }
}

/// Declared `Content-Length` over the body cap refuses before reading.
/// TS: `lib/bounded-form-data.ts:11` rejects when the header parses
/// greater than the cap; an absent or non-numeric header is not a
/// number greater than the cap, so it passes (`None` here).
pub fn check_declared_body_length(content_length: Option<u64>) -> Result<(), String> {
    match content_length {
        Some(declared) if declared > MAX_IMPORT_BODY_BYTES => {
            Err(IMPORT_BODY_TOO_LARGE_MESSAGE.to_string())
        }
        _ => Ok(()),
    }
}

/// Bytes actually read over the body cap refuse mid-stream.
/// TS: `lib/bounded-form-data.ts:25` (`bytes > maxBytes`).
pub fn check_body_bytes_read(total: u64) -> Result<(), String> {
    if total > MAX_IMPORT_BODY_BYTES {
        Err(IMPORT_BODY_TOO_LARGE_MESSAGE.to_string())
    } else {
        Ok(())
    }
}

/// Page count over the PDF cap. TS: the `too-long` conversion outcome
/// (`route.ts:72-73`), named `Too long. Max 1,000 pages.`
pub fn check_pdf_page_count(pages: usize) -> Result<(), String> {
    if pages > MAX_PDF_PAGES {
        Err(PDF_TOO_LONG_MESSAGE.to_string())
    } else {
        Ok(())
    }
}

/// `true` when the bytes start with `%PDF-` at offset 0. A PDF with
/// leading junk is not a PDF. TS: `route.ts:64`.
pub fn is_pdf_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(PDF_MAGIC)
}

/// `true` when the first [`PLAIN_TEXT_SCAN_BYTES`] bytes contain a zero
/// byte (index 8191 is inside the window, 8192 is not). TS:
/// `route.ts:65`.
pub fn has_zero_byte_in_scan_window(bytes: &[u8]) -> bool {
    bytes.len().min(PLAIN_TEXT_SCAN_BYTES) > 0
        && bytes[..PLAIN_TEXT_SCAN_BYTES.min(bytes.len())].contains(&0)
}

/// The plain-text heuristic as a validator (non-PDF files only; PDFs
/// are classified by magic first and may hold zero bytes).
pub fn check_plain_text_bytes(bytes: &[u8]) -> Result<(), String> {
    if has_zero_byte_in_scan_window(bytes) {
        Err(NOT_PLAIN_TEXT_MESSAGE.to_string())
    } else {
        Ok(())
    }
}

/// The notices shown beside a completed PDF import. TS: `route.ts:77-79`
/// — always the scanner caveat, plus the image-only omission with the
/// singular/plural `page(s)` split.
pub fn pdf_import_notice(skipped_image_only_pages: usize) -> String {
    if skipped_image_only_pages == 0 {
        "Scanned pages may have errors.".to_string()
    } else {
        format!(
            "Scanned pages may have errors. Skipped {} image-only {}; OCR is not supported.",
            skipped_image_only_pages,
            if skipped_image_only_pages == 1 {
                "page"
            } else {
                "pages"
            }
        )
    }
}

/// The relative-path contract: identity only, never a disk path.
/// TS: `validNotesPath` (`lib/notes-import-limits.ts:13-18`) — length
/// 1..=1024 UTF-16 units, no `\`, `:`, or control characters
/// (0x00-0x1f, 0x7f), every `/`-segment non-empty and neither `.` nor
/// `..`, and the last segment equal to the filename (or the whole path
/// equal to the filename, for Chromium's full-relative filenames).
pub fn valid_notes_path(path: &str, filename: &str) -> bool {
    let utf16_len = utf16_len(path);
    if utf16_len == 0 || utf16_len > MAX_NOTES_PATH_UTF16_LEN {
        return false;
    }
    if path
        .chars()
        .any(|c| c == '\\' || c == ':' || ('\u{0}'..='\u{1f}').contains(&c) || c == '\u{7f}')
    {
        return false;
    }
    let mut last: Option<&str> = None;
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return false;
        }
        last = Some(part);
    }
    last == Some(filename) || path == filename
}

/// [`valid_notes_path`] as a validator with the route's 400 message.
pub fn validate_notes_path(path: &str, filename: &str) -> Result<(), String> {
    if valid_notes_path(path, filename) {
        Ok(())
    } else {
        Err(UNSAFE_IMPORT_PATH_MESSAGE.to_string())
    }
}

/// Resolve the per-file identity paths for one request. TS:
/// `route.ts:104-111` — a supplied `paths` field must have exactly one
/// entry per file (`Invalid import paths`); when absent, basenames are
/// used; every path must then satisfy [`valid_notes_path`]
/// (`Import contains an unsafe or mismatched relative path`), checked
/// before any conversion or write. (TS also refuses a non-string
/// `paths` entry; the typed `&[String]` cannot express that.)
pub fn resolve_import_paths(
    supplied: Option<&[String]>,
    file_names: &[String],
) -> Result<Vec<String>, String> {
    let paths: Vec<String> = match supplied {
        Some(supplied) if !supplied.is_empty() => {
            if supplied.len() != file_names.len() {
                return Err(INVALID_IMPORT_PATHS_MESSAGE.to_string());
            }
            supplied.to_vec()
        }
        _ => file_names.to_vec(),
    };
    for (path, name) in paths.iter().zip(file_names.iter()) {
        validate_notes_path(path, name)?;
    }
    Ok(paths)
}

/// The notes source id for a file path: `src_` plus the first 12 hex
/// characters of `sha256(filePath)` over the path's UTF-8 bytes.
/// TS: `extraction.ts:1635`, `server/source-organization.ts:57`.
pub fn notes_source_id(file_path: &str) -> String {
    let digest = Sha256::digest(file_path.as_bytes());
    let mut id = String::with_capacity(16);
    id.push_str("src_");
    for byte in digest.iter().take(6) {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

/// From the last dot of the file name, lower-cased; a dot that starts
/// the name (`.DS_Store`) or ends it (`notes.`) is not an extension.
/// TS: `extensionLabel` (`components/notes-import-queue.ts:9-12`) —
/// used only to word the client's unsupported-type summary.
pub fn extension_label(name: &str) -> String {
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot < name.len() - 1 => name[dot..].to_lowercase(),
        _ => "no extension".to_string(),
    }
}

/// Folder imports silently exclude dot-prefixed files and directories
/// below the chosen root; the root (segment 0) stays importable even
/// when hidden. TS: `hiddenInFolder` (`notes-import-queue.ts:7`).
pub fn hidden_in_folder(webkit_relative_path: &str) -> bool {
    webkit_relative_path
        .split('/')
        .skip(1)
        .any(|part| part.starts_with('.'))
}

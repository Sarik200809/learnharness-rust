//! Notes-import limit validators.
//! parity: learnharness/lib/notes-import-limits.ts,
//! learnharness/app/api/graph/import/route.ts,
//! learnharness/components/notes-import-queue.ts — spec 04 §2.16;
//! learnharness/tests/notes-import-paths.test.ts,
//! learnharness/tests/notes-import-route.test.ts (limits cases).

use lh_core::notes_limits::*;

// parity: notes-import-limits.ts:2-9 — exact constants.
#[test]
fn constants_match_ts() {
    assert_eq!(MAX_IMPORT_BYTES, 25 * 1024 * 1024);
    assert_eq!(MAX_IMPORT_BODY_BYTES, 26 * 1024 * 1024);
    assert_eq!(MAX_PDF_PAGES, 1000);
    assert_eq!(MAX_NOTES_PATH_UTF16_LEN, 1024);
    assert_eq!(
        IMPORT_EXTENSION_NAMES,
        ["txt", "md", "markdown", "rst", "org", "adoc", "tex", "pdf"]
    );
    assert_eq!(
        IMPORT_ACCEPT,
        ".txt,.md,.markdown,.rst,.org,.adoc,.tex,.pdf"
    );
    assert_eq!(
        UNSUPPORTED_TYPE_MESSAGE,
        "This file type isn't supported. Use text, Markdown, or PDF."
    );
    assert_eq!(TOO_BIG_MESSAGE, "Too big. Max 25 MB.");
}

// parity: notes-import-paths.test.ts:71 — every unsafe/mismatched shape
// is refused; :59-65 — Chromium full-relative and basename forms pass.
#[test]
fn notes_path_rules() {
    for valid in [
        ("notes.md", "notes.md"),
        ("loose.md", "loose.md"),
        ("Folder/Sub/notes.txt", "Folder/Sub/notes.txt"),
        ("Folder/Sub/notes.txt", "notes.txt"),
        ("Course/Week 1/same.md", "same.md"),
        ("a b/c-d_e.md", "c-d_e.md"),
    ] {
        assert!(valid_notes_path(valid.0, valid.1), "{valid:?}");
        assert_eq!(validate_notes_path(valid.0, valid.1), Ok(()));
    }
    for invalid in [
        ("../notes.md", "notes.md"),
        ("/notes.md", "notes.md"),
        ("C:/notes.md", "notes.md"),
        ("a\\notes.md", "notes.md"),
        ("a//notes.md", "notes.md"),
        ("a/./notes.md", "notes.md"),
        ("a/\u{1}notes.md", "notes.md"),
        ("wrong.md", "notes.md"),
        ("a/\u{7f}notes.md", "notes.md"),
        ("a/\u{0}notes.md", "notes.md"),
        ("", "notes.md"),
        (".", "notes.md"),
        ("..", "notes.md"),
        ("a/", "notes.md"),
        ("a/b.md", "c.md"),
    ] {
        assert!(!valid_notes_path(invalid.0, invalid.1), "{invalid:?}");
        assert_eq!(
            validate_notes_path(invalid.0, invalid.1),
            Err(UNSAFE_IMPORT_PATH_MESSAGE.to_string())
        );
    }
    // notes-import-paths.test.ts:71 — overlong path (1024+ in segments).
    let overlong = format!("a/{}/notes.md", "x".repeat(1024));
    assert!(!valid_notes_path(&overlong, "notes.md"));
}

// Length is JS String.length (UTF-16 units): exactly 1024 passes, 1025
// fails, and an astral character counts as two units.
#[test]
fn notes_path_length_is_utf16_units() {
    let exactly = format!("{}/n.md", "x".repeat(1019));
    assert_eq!(exactly.len(), 1024);
    assert!(valid_notes_path(&exactly, "n.md"));
    let over = format!("{}/n.md", "x".repeat(1020));
    assert!(!valid_notes_path(&over, "n.md"));

    let emoji_ok = format!("{}/n.md", "\u{1F600}".repeat(509)); // 1018 + 5 units
    assert!(valid_notes_path(&emoji_ok, "n.md"));
    let emoji_over = format!("{}/n.md", "\u{1F600}".repeat(510)); // 1020 + 5 units
    assert!(!valid_notes_path(&emoji_over, "n.md"));
}

// parity: route.ts:104-111 — count mismatch and unsafe path messages,
// basenames when no paths are supplied.
#[test]
fn resolve_import_paths_rules() {
    let names = vec!["a.md".to_string(), "b.md".to_string()];
    assert_eq!(resolve_import_paths(None, &names), Ok(names.clone()));
    assert_eq!(resolve_import_paths(Some(&[]), &names), Ok(names.clone()));
    let supplied = vec!["x/a.md".to_string(), "y/b.md".to_string()];
    assert_eq!(resolve_import_paths(Some(&supplied), &names), Ok(supplied));
    let short = vec!["x/a.md".to_string()];
    assert_eq!(
        resolve_import_paths(Some(&short), &names),
        Err(INVALID_IMPORT_PATHS_MESSAGE.to_string())
    );
    let unsafe_path = vec!["../a.md".to_string(), "y/b.md".to_string()];
    assert_eq!(
        resolve_import_paths(Some(&unsafe_path), &names),
        Err(UNSAFE_IMPORT_PATH_MESSAGE.to_string())
    );
}

// parity: notes-import-route.test.ts:136-148 — all accepted extensions
// pass in any case; :150-166 — off-list types refused with the TS text.
#[test]
fn extension_rules() {
    for name in [
        "notes.TXT",
        "notes.MD",
        "notes.MARKDOWN",
        "notes.RST",
        "notes.ORG",
        "notes.ADOC",
        "notes.TEX",
        "notes.pdf",
        "notes.PDF",
        "archive.tar.md",
        ".md",
    ] {
        assert!(supported_import_extension(name), "{name}");
        assert_eq!(check_supported_extension(name), Ok(()));
    }
    for name in [
        "deck.pptx",
        "notes.zip",
        "notes",
        "notes.",
        "notes.md ",
        "notes.mdx",
        "notes.txt.bak",
        "md",
    ] {
        assert!(!supported_import_extension(name), "{name}");
        assert_eq!(
            check_supported_extension(name),
            Err(UNSUPPORTED_TYPE_MESSAGE.to_string())
        );
    }
}

// parity: notes-import-queue.ts:9-12 — the summary label rule.
#[test]
fn extension_label_rules() {
    assert_eq!(extension_label("notes.TXT"), ".txt");
    assert_eq!(extension_label("a.b.c"), ".c");
    assert_eq!(extension_label(".DS_Store"), "no extension");
    assert_eq!(extension_label("notes."), "no extension");
    assert_eq!(extension_label("README"), "no extension");
}

// parity: notes-import-queue.ts:7 — root stays importable when hidden.
#[test]
fn hidden_in_folder_rules() {
    assert!(hidden_in_folder("root/.hidden/f.md"));
    assert!(hidden_in_folder("root/sub/.f.md"));
    assert!(!hidden_in_folder(".root/f.md"));
    assert!(!hidden_in_folder("root/sub/f.md"));
    assert!(!hidden_in_folder("f.md"));
}

// parity: route.ts:95-97 + notes-import-route.test.ts:231-252 — the
// aggregate cap: exactly 25 MiB passes, one byte over refuses; the
// split case (MAX/2+1 + MAX/2) refuses on the sum.
#[test]
fn size_rules() {
    assert_eq!(check_file_size(MAX_IMPORT_BYTES), Ok(()));
    assert_eq!(
        check_file_size(MAX_IMPORT_BYTES + 1),
        Err(TOO_BIG_MESSAGE.to_string())
    );
    assert_eq!(
        check_total_file_size(&[MAX_IMPORT_BYTES / 2, MAX_IMPORT_BYTES / 2]),
        Ok(())
    );
    assert_eq!(
        check_total_file_size(&[MAX_IMPORT_BYTES / 2 + 1, MAX_IMPORT_BYTES / 2]),
        Err(TOO_BIG_MESSAGE.to_string())
    );
    assert_eq!(check_total_file_size(&[]), Ok(()));
    assert_eq!(
        check_total_file_size(&[u64::MAX, u64::MAX]),
        Err(TOO_BIG_MESSAGE.to_string())
    );
}

// parity: bounded-form-data.ts:11,25 + notes-import-route.test.ts:254-285.
#[test]
fn body_rules() {
    assert_eq!(check_declared_body_length(None), Ok(()));
    assert_eq!(
        check_declared_body_length(Some(MAX_IMPORT_BODY_BYTES)),
        Ok(())
    );
    assert_eq!(
        check_declared_body_length(Some(MAX_IMPORT_BODY_BYTES + 1)),
        Err(IMPORT_BODY_TOO_LARGE_MESSAGE.to_string())
    );
    assert_eq!(check_body_bytes_read(MAX_IMPORT_BODY_BYTES), Ok(()));
    assert_eq!(
        check_body_bytes_read(MAX_IMPORT_BODY_BYTES + 1),
        Err(IMPORT_BODY_TOO_LARGE_MESSAGE.to_string())
    );
}

// parity: route.ts:55,72-73 + notes-import-route.test.ts:195 (1001 pages).
#[test]
fn pdf_page_rule() {
    assert_eq!(check_pdf_page_count(0), Ok(()));
    assert_eq!(check_pdf_page_count(MAX_PDF_PAGES), Ok(()));
    assert_eq!(
        check_pdf_page_count(MAX_PDF_PAGES + 1),
        Err(PDF_TOO_LONG_MESSAGE.to_string())
    );
    assert_eq!(PDF_TOO_LONG_MESSAGE, "Too long. Max 1,000 pages.");
    assert_eq!(PDF_UNREADABLE_MESSAGE, "Could not open this PDF.");
    assert_eq!(PDF_OCR_UNSUPPORTED_MESSAGE, "OCR not supported yet.");
}

// parity: route.ts:56,64-66 + notes-import-route.test.ts:169-187 —
// magic at byte 0 only; zero byte at 8191 refuses, at 8192 passes.
#[test]
fn pdf_magic_and_plain_text_rules() {
    assert!(is_pdf_bytes(b"%PDF-1.4\nbody"));
    assert!(is_pdf_bytes(b"%PDF-"));
    assert!(!is_pdf_bytes(b"%PDF"));
    assert!(!is_pdf_bytes(b" %PDF-1.4"));
    assert!(!is_pdf_bytes(b""));
    assert!(!is_pdf_bytes(b"just text"));

    let mut inside = vec![0x61u8; 8193];
    inside[8191] = 0;
    assert!(has_zero_byte_in_scan_window(&inside));
    assert_eq!(
        check_plain_text_bytes(&inside),
        Err(NOT_PLAIN_TEXT_MESSAGE.to_string())
    );
    let mut outside = vec![0x61u8; 8193];
    outside[8192] = 0;
    assert!(!has_zero_byte_in_scan_window(&outside));
    assert_eq!(check_plain_text_bytes(&outside), Ok(()));
    assert_eq!(check_plain_text_bytes(b""), Ok(()));
    // A PDF's bytes may hold zero bytes (magic classifies first).
    assert!(has_zero_byte_in_scan_window(b"%PDF-\0"));
}

// parity: route.ts:77-79 + notes-import-route.test.ts:115-126,207-219.
#[test]
fn pdf_notice_rules() {
    assert_eq!(pdf_import_notice(0), "Scanned pages may have errors.");
    assert_eq!(
        pdf_import_notice(1),
        "Scanned pages may have errors. Skipped 1 image-only page; OCR is not supported."
    );
    assert_eq!(
        pdf_import_notice(2),
        "Scanned pages may have errors. Skipped 2 image-only pages; OCR is not supported."
    );
}

// parity: extraction.ts:1635 / server/source-organization.ts:57 —
// src_ + first 12 hex of sha256(filePath). Expected values are
// sha256sum of the exact strings.
#[test]
fn notes_source_id_rules() {
    assert_eq!(notes_source_id("notes.md"), "src_754b6dc3f872");
    assert_eq!(notes_source_id("Course/Week 1/same.md"), "src_90dba003f087");
    assert_eq!(notes_source_id("Legacy/Old/notes.md"), "src_116efb3f8c88");
    // Duplicate basenames in different folders are different sources.
    assert_ne!(
        notes_source_id("Course/Week 1/same.md"),
        notes_source_id("Course/Week 2/same.md")
    );
}

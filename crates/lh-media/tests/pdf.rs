//! PDF ops against the committed oracle fixture.
//! parity: learnharness/tests/pdf-ops.test.ts (info/extract/search/spec) +
//! pdf-native-render.test.ts (geometry/raster) + pdf-markdown line rules
//! via the hand-built tiny PDF — spec 03 §4, 07 §PDF.

use std::io::Write;
use std::path::PathBuf;

use lh_media::{
    parse_page_spec, pdf_canvas_geometry, pdf_extract, pdf_info, pdf_search, probe_pdf,
    render_pdf_pages, spec_numbers, PdfEngine, PdfiumEngine, MAX_PDF_CANVAS_PIXELS,
    MAX_PDF_CANVAS_SIDE,
};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../learnharness/tests/fixtures/"
    ))
    .join(name)
}

fn bytes(name: &str) -> Vec<u8> {
    std::fs::read(fixture(name)).expect("fixture readable")
}

// parity: pdf-ops.test.ts:18-27 — pdfInfo triages every page.
#[test]
fn info_triages_every_page() {
    let info = pdf_info(&fixture("sample-3page.pdf")).expect("info");
    assert_eq!(info.page_count, 3);
    assert_eq!(info.pages.len(), 3);
    assert_eq!(info.pages[0].page, 1);
    assert!(info.pages.iter().all(|p| p.text_length > 0));
    assert!(info.mean_text_length > 0);
    assert!(info.pages.iter().all(|p| p.image_count == 0), "{info:?}");
}

// parity: pdf-ops.test.ts:122-126 — probe accepts the fixture, rejects garbage.
#[test]
fn probe_accepts_fixture_rejects_garbage() {
    assert_eq!(probe_pdf(&fixture("sample-3page.pdf")).unwrap(), 3);
    let dir = tempfile::tempdir().unwrap();
    let garbage = dir.path().join("not-a-pdf.bin");
    std::fs::write(&garbage, b"this is not a pdf at all").unwrap();
    assert!(probe_pdf(&garbage).is_err());
}

// parity: pdf-ops.test.ts:29-39 — extract heads pages and honors the spec.
#[test]
fn extract_heads_pages_and_honors_spec() {
    let path = fixture("sample-3page.pdf");
    let two = pdf_extract(&path, "1-2").unwrap();
    assert!(two.starts_with("--- Page 1 ---"), "{two}");
    assert!(two.contains("--- Page 2 ---"));
    assert!(!two.contains("--- Page 3 ---"), "{two}");
    assert!(two.contains("Calculus"), "{two}");
    let picks = pdf_extract(&path, "1,3").unwrap();
    assert!(picks.contains("--- Page 1 ---"));
    assert!(!picks.contains("--- Page 2 ---"));
    assert!(picks.contains("Chemistry"), "{picks}");
    // no match at all -> the narrow-the-spec message (pdf-ops.ts:267)
    assert_eq!(
        pdf_extract(&path, "9").unwrap(),
        "No pages selected — page spec matched nothing."
    );
}

// parity: pdf-ops.test.ts:41-55 — search hits with page/line + context.
#[test]
fn search_finds_hits_literal_and_regex() {
    let path = fixture("sample-3page.pdf");
    let lit = pdf_search(&path, "force", 3, true).unwrap();
    assert_eq!(lit.len(), 1, "{lit:?}");
    assert_eq!(lit[0].page, 2);
    assert!(lit[0].context.contains(">>> "), "{}", lit[0].context);
    let re = pdf_search(&path, "H2O|water", 3, false).unwrap();
    assert_eq!(re.len(), 1, "{re:?}");
    assert_eq!(re[0].page, 3);
    let none = pdf_search(&path, "zymurgy", 3, true).unwrap();
    assert!(none.is_empty());
    let bad = pdf_search(&path, "([unclosed", 3, false);
    assert!(
        bad.unwrap_err().starts_with("Invalid regex"),
        "invalid regex error shape (pdf-ops.ts:296)"
    );
}

// parity: pdf-ops.test.ts:128-134 — parsePageSpec clamping.
#[test]
fn parse_page_spec_table() {
    assert_eq!(parse_page_spec("all", 3), [1, 2, 3]);
    assert_eq!(parse_page_spec("1-5", 3), [1, 2, 3]);
    assert_eq!(parse_page_spec("1,3,7", 3), [1, 3]);
    assert_eq!(parse_page_spec("3", 3), [3]);
    assert_eq!(parse_page_spec(" 2 , 1 ", 3), [1, 2]);
}

// parity: pdf-reader.ts:386-405 specNumbers — including the "all" quirk
// (all -> `${cap}`: page `cap` for finite caps, "Infinity" -> none).
#[test]
fn spec_numbers_table_including_all_quirk() {
    assert_eq!(spec_numbers("1-2", None), [1, 2]);
    assert_eq!(spec_numbers("2,5,8", Some(6)), [2, 5, 8]);
    assert_eq!(spec_numbers("all", Some(6)), [6], "TS: 'all' becomes the cap itself");
    assert!(spec_numbers("all", None).is_empty(), "TS: 'all' with Infinity parses to nothing");
    assert_eq!(spec_numbers("2-9", Some(3)), [2, 3, 4], "range capped");
}

/// Minimal hand-built PDF in the shape of tests/helpers/tiny-pdf.ts:
/// placed Helvetica runs, one content stream per page.
fn tiny_pdf(pages: &[Vec<(f64, f64, f64, &str)>]) -> Vec<u8> {
    fn pdf_string(text: &str) -> String {
        let mut out = String::new();
        for ch in text.chars() {
            if matches!(ch, '(' | ')' | '\\') {
                out.push('\\');
            }
            out.push(ch);
        }
        format!("({out})")
    }
    let content = |runs: &[(f64, f64, f64, &str)]| -> String {
        runs.iter()
            .map(|(x, y, size, text)| {
                format!("BT /F1 {size} Tf 1 0 0 1 {x} {y} Tm {} Tj ET", pdf_string(text))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        format!(
            "<< /Type /Pages /Count {} /Kids [{}] >>",
            pages.len(),
            pages
                .iter()
                .enumerate()
                .map(|(i, _)| format!("{} 0 R", 4 + i * 2))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ];
    for runs in pages {
        let stream = content(runs);
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            objects.len() + 2
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
    }
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{body}\nendobj\n", i + 1));
    }
    let xref = pdf.len();
    pdf.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n{}trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1,
        offsets
            .iter()
            .map(|o| format!("{o:010} 00000 n \n"))
            .collect::<String>(),
        objects.len() + 1
    ));
    pdf.into_bytes()
}

// parity: pdf-ops.test.ts:57-74 — lines and separate words survive, and
// the 20pt run becomes a heading (pdf-markdown.ts rules).
#[test]
fn tiny_pdf_extract_lines_and_headings() {
    let data = tiny_pdf(&[vec![
        (72.0, 700.0, 20.0, "Week 3 lecture"),
        (72.0, 660.0, 10.0, "Plants make sugar."),
        (72.0, 600.0, 10.0, "Animals eat plants."),
    ]]);
    let text = PdfiumEngine.extract(&data, "1").unwrap();
    assert_eq!(
        text,
        "--- Page 1 ---\n# Week 3 lecture\n\nPlants make sugar.\n\nAnimals eat plants."
    );
    let hits = PdfiumEngine.search(&data, "Animals", 0, true).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].context, ">>> Animals eat plants.");
}

// parity: pdf-native-render.test.ts:70-123 — canvas geometry table.
#[test]
fn canvas_geometry_table() {
    assert_eq!(MAX_PDF_CANVAS_PIXELS, 16_000_000);
    assert_eq!(MAX_PDF_CANVAS_SIDE, 8192);
    for dpi in [11.0, 72.0, 144.0, 150.0, 300.0] {
        let g = pdf_canvas_geometry(595.28, 841.89, dpi).unwrap();
        assert_eq!(g.scale, dpi / 72.0, "dpi {dpi}");
        assert_eq!(g.width, (595.28 * dpi / 72.0).ceil() as u32);
        assert_eq!(g.height, (841.89 * dpi / 72.0).ceil() as u32);
    }
    let cases: [(f64, f64, f64); 7] = [
        (1e12, 0.000001, 300.0),
        (0.000001, 1e12, 300.0),
        (1e308, 1e308, f64::MAX),
        (8192.000001, 10.0, 72.0),
        (6100.0, 3900.0, 72.0),
        (4000.000001, 4000.000001, 72.0),
        (4000.0, 4000.0, 72.0),
    ];
    for (w, h, dpi) in cases {
        let g = pdf_canvas_geometry(w, h, dpi).unwrap();
        assert!(g.scale > 0.0 && g.scale <= dpi / 72.0, "{g:?}");
        assert_eq!(g.width as f64, (w * g.scale).ceil().max(1.0));
        assert_eq!(g.height as f64, (h * g.scale).ceil().max(1.0));
        assert!(g.width <= 8192 && g.height <= 8192, "{g:?}");
        assert!((g.width as u64) * (g.height as u64) <= MAX_PDF_CANVAS_PIXELS, "{g:?}");
    }
    let g = pdf_canvas_geometry(4000.0, 4000.0, 72.0).unwrap();
    assert_eq!((g.scale, g.width, g.height), (1.0, 4000, 4000));
    let normal = pdf_canvas_geometry(20000.0, 10000.0, 144.0).unwrap();
    let rotated = pdf_canvas_geometry(10000.0, 20000.0, 144.0).unwrap();
    assert_eq!(rotated.scale, normal.scale);
    assert_eq!(rotated.width, normal.height);
    assert_eq!(rotated.height, normal.width);
    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(pdf_canvas_geometry(bad, 792.0, 72.0)
            .unwrap_err()
            .contains("dimensions must be finite and positive"));
        assert!(pdf_canvas_geometry(612.0, bad, 72.0)
            .unwrap_err()
            .contains("dimensions must be finite and positive"));
        assert!(pdf_canvas_geometry(612.0, 792.0, bad)
            .unwrap_err()
            .contains("DPI must be finite and positive"));
    }
}

fn png_facts(buf: &[u8]) -> (u32, u32, usize) {
    assert_eq!(&buf[0..8], b"\x89PNG\r\n\x1a\n", "PNG signature");
    let w = u32::from_be_bytes(buf[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(buf[20..24].try_into().unwrap());
    let mut off = 8usize;
    let mut idats = 0usize;
    while off + 12 <= buf.len() {
        let len = u32::from_be_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
        if &buf[off + 4..off + 8] == b"IDAT" {
            idats += 1;
        }
        off += 12 + len;
    }
    (w, h, idats)
}

// parity: pdf-native-render.test.ts:149-162 — canonical single-IDAT PNGs.
#[test]
fn render_fixture_pages_single_idat() {
    let pages = render_pdf_pages(&fixture("sample-3page.pdf"), &[1, 3], 150.0, None).unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].0, 1);
    assert_eq!(pages[1].0, 3);
    let expected = pdf_canvas_geometry(612.0, 792.0, 150.0).unwrap();
    for (_, png) in &pages {
        let (w, h, idats) = png_facts(png);
        assert_eq!(idats, 1, "single-IDAT canonical PNG");
        assert_eq!((w, h), (expected.width, expected.height));
    }
}

// parity: pdf-native-render.test.ts:164-172 — dpi arithmetic.
#[test]
fn render_dpi_doubles() {
    let path = fixture("sample-3page.pdf");
    let a = render_pdf_pages(&path, &[1], 72.0, None).unwrap();
    let b = render_pdf_pages(&path, &[1], 144.0, None).unwrap();
    let (wa, ha, _) = png_facts(&a[0].1);
    let (wb, hb, _) = png_facts(&b[0].1);
    assert!((wb as i64 - 2 * wa as i64).abs() <= 2, "{wa} -> {wb}");
    assert!((hb as i64 - 2 * ha as i64).abs() <= 2, "{ha} -> {hb}");
}

// parity: pdf-native-render.test.ts:194-207 — invalid DPI rejected,
// out-of-range pages skipped silently.
#[test]
fn render_rejects_bad_dpi_and_skips_out_of_range() {
    let path = fixture("sample-3page.pdf");
    for dpi in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(render_pdf_pages(&path, &[1], dpi, None)
            .unwrap_err()
            .contains("DPI must be finite and positive"));
    }
    let pages = render_pdf_pages(&path, &[0, 2, 99], 72.0, None).unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].0, 2);
}

// parity: pdf-native-render.test.ts:132-147 — a scanned CCITT page is
// painted, not blank.
#[test]
fn render_scanned_ccitt_not_blank() {
    let pages = render_pdf_pages(&fixture("scanned-ccitt.pdf"), &[1], 72.0, None).unwrap();
    assert_eq!(pages.len(), 1);
    let img = image::load_from_memory(&pages[0].1).unwrap().to_rgb8();
    let (w, h) = (img.width(), img.height());
    assert_eq!((w, h), (64, 64));
    let center = img.get_pixel(32, 32)[0] as i32;
    let margin = img.get_pixel(2, 2)[0] as i32;
    assert!(center < 20, "black square painted, center={center}");
    assert!(margin > 240, "margin stays white, margin={margin}");
}

// Crop geometry (headless.ts paintPdfPage region): the right half of the
// fixture page at 72dpi is 306x792.
#[test]
fn render_crop_region() {
    let data = bytes("sample-3page.pdf");
    let png = lh_media::render_page_png(
        &data,
        1,
        72.0,
        Some(lh_media::PdfCrop {
            x: 0.5,
            y: 0.0,
            width: 0.5,
            height: 1.0,
        }),
        None,
    )
    .unwrap();
    let (w, h, idats) = png_facts(&png);
    assert_eq!((w, h, idats), (306, 792, 1));
}

// The header-only path stays honest: garbage is an error, never a page.
#[test]
fn garbage_bytes_are_errors_not_pages() {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(b"definitely not a pdf").unwrap();
    f.flush().unwrap();
    assert!(probe_pdf(f.path()).is_err());
    assert!(PdfiumEngine.page_count(b"nope").is_err());
}

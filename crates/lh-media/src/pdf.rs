//! PDF text extraction, triage, search and native page rendering.
//! TS: `src/agent/subagents/pdf-ops.ts` (info/extract/search/page-spec),
//! `src/agent/subagents/pdf-markdown.ts` (pdfjs items → Markdown),
//! `src/agent/subagents/headless.ts:521-673` (canvas geometry + paint),
//! `src/agent/tools/pdf-figure.ts` (page checks), spec 07 §PDF (`PdfEngine`).
//!
//! Engine: pdfium-render 0.9 with the libpdfium binary embedded at build
//! time by `pdfium-bundled` (feature `bundled`; build-time download +
//! sha256 pinning in that crate), extracted to its cache dir on first bind.
//! Text runs: pdfium per-char glyphs (origin/baseline/size) are grouped
//! into lines by baseline, then fed through a faithful port of
//! `pdf-markdown.ts`. Known divergences from pdfjs (recorded):
//! - glyph grouping is baseline-based, not pdfjs text-show items/EOL ops;
//! - sideways-text `rotated` flag is not derivable per-char (always false);
//! - RTL reordering is not applied (`rtl` always false);
//! - NFKC in `clean()` covers the Latin ligatures only (no unicode-normalization
//!   data for the Arabic presentation forms);
//! - search regexes use the Rust `regex` crate (no lookaround/backrefs).
//!
//! Error strings from the pdfium layer differ from pdfjs's messages.

use std::collections::HashSet;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::OnceLock;

use pdfium_render::prelude::*;

// ─── types (pdf-ops.ts) ─────────────────────────────────────────────────────

/// TS: `PdfPageInfo` (pdf-ops.ts:26-33).
#[derive(Debug, Clone, PartialEq)]
pub struct PdfPageInfo {
    pub page: usize,
    pub text_length: usize,
    pub image_count: usize,
    pub math_density: f64,
}

/// TS: `PdfInfo` (pdf-ops.ts:35-41).
#[derive(Debug, Clone, PartialEq)]
pub struct PdfInfo {
    pub path: String,
    pub page_count: usize,
    pub mean_text_length: usize,
    pub pages: Vec<PdfPageInfo>,
}

/// TS: `PdfSearchHit` (pdf-ops.ts:272-277).
#[derive(Debug, Clone, PartialEq)]
pub struct PdfSearchHit {
    pub page: usize,
    pub line: usize,
    pub context: String,
}

/// TS: `PdfPage` (pdf-markdown.ts:10-13) — named `PdfMarkdownPage` here to
/// avoid clashing with pdfium-render's `PdfPage`.
#[derive(Debug, Clone, PartialEq)]
pub enum PdfMarkdownPage {
    Text { number: usize, markdown: String },
    ImageOnly { number: usize },
    Empty { number: usize },
}

impl PdfMarkdownPage {
    pub fn number(&self) -> usize {
        match self {
            PdfMarkdownPage::Text { number, .. }
            | PdfMarkdownPage::ImageOnly { number }
            | PdfMarkdownPage::Empty { number } => *number,
        }
    }
    /// TS `pageMarkdown` (pdf-ops.ts:259-261).
    pub fn markdown(&self) -> &str {
        match self {
            PdfMarkdownPage::Text { markdown, .. } => markdown,
            _ => "",
        }
    }
}

/// A page fraction box. TS: `PdfCrop` (headless.ts).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfCrop {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// TS: `MAX_PDF_CANVAS_PIXELS` (headless.ts:523).
pub const MAX_PDF_CANVAS_PIXELS: u64 = 16_000_000;
/// TS: `MAX_PDF_CANVAS_SIDE` (headless.ts:524).
pub const MAX_PDF_CANVAS_SIDE: u64 = 8192;
/// TS: `MAX_PDF_FIGURE_BYTES` (pdf-figure.ts:13).
pub const MAX_PDF_FIGURE_BYTES: u64 = 64 * 1024 * 1024;
/// TS: `PDF_FIGURE_SIZE_ERROR` (pdf-figure.ts:14).
pub const PDF_FIGURE_SIZE_ERROR: &str = "PDF exceeds 64 MiB; provide a smaller PDF";

// ─── the engine seam (spec 07: PdfEngine) ───────────────────────────────────

/// The PDF engine trait (spec 07, `PdfEngine`): one implementation today
/// (pdfium); `hayro` could replace it later without touching callers.
pub trait PdfEngine: Send + Sync {
    /// Page count of a parseable PDF (the cheap probe; pdf-ops.ts `pdfProbe`).
    fn page_count(&self, bytes: &[u8]) -> Result<usize, String>;
    /// TS `pdfInfo` (pdf-ops.ts:155-184).
    fn info(&self, bytes: &[u8], path: &str) -> Result<PdfInfo, String>;
    /// TS `pdfExtract` (pdf-ops.ts:264-270).
    fn extract(&self, bytes: &[u8], spec: &str) -> Result<String, String>;
    /// TS `pdfSearch` (pdf-ops.ts:282-318) over extracted Markdown.
    fn search(
        &self,
        bytes: &[u8],
        query: &str,
        context_lines: usize,
        literal: bool,
    ) -> Result<Vec<PdfSearchHit>, String>;
    /// TS `renderPdfPages` (headless.ts:642-673): out-of-range pages are
    /// skipped silently; returns `(page, png)` in request order.
    fn render_pages(
        &self,
        bytes: &[u8],
        pages: &[usize],
        dpi: f64,
        crop: Option<PdfCrop>,
        fit_long_side: Option<f64>,
    ) -> Result<Vec<(usize, Vec<u8>)>, String>;
}

/// The concrete engine: pdfium-render over the bundled libpdfium.
#[derive(Debug, Clone, Copy, Default)]
pub struct PdfiumEngine;

fn pdfium() -> Result<&'static Pdfium, String> {
    static PDFIUM: OnceLock<Result<Pdfium, String>> = OnceLock::new();
    match PDFIUM.get_or_init(|| {
        pdfium_bundled::bind_bundled()
            .map_err(|e| format!("pdfium unavailable: {e}"))
    }) {
        Ok(p) => Ok(p),
        Err(e) => Err(e.clone()),
    }
}

fn with_doc<T>(
    bytes: &[u8],
    f: impl FnOnce(&PdfDocument<'_>) -> Result<T, String>,
) -> Result<T, String> {
    // PDFium is not thread-safe (concurrent calls corrupt heap / SIGABRT).
    // Hold a process-wide mutex across document load, page/text/render work,
    // and document drop so no two threads ever enter libpdfium concurrently.
    static PDFIUM_LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    let _guard = PDFIUM_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let pdfium = pdfium()?;
    let doc = pdfium
        .load_pdf_from_byte_slice(bytes, None)
        .map_err(|e| e.to_string())?;
    let res = f(&doc);
    drop(doc);
    res
}

impl PdfEngine for PdfiumEngine {
    fn page_count(&self, bytes: &[u8]) -> Result<usize, String> {
        with_doc(bytes, |doc| Ok(doc.pages().len() as usize))
    }

    fn info(&self, bytes: &[u8], path: &str) -> Result<PdfInfo, String> {
        with_doc(bytes, |doc| {
            let total = doc.pages().len() as usize;
            let mut pages = Vec::with_capacity(total);
            let mut total_text: u64 = 0;
            for i in 1..=total {
                let page = doc.pages().get((i - 1) as PdfPageIndex).map_err(|e| e.to_string())?;
                let glyphs = page_glyphs(&page);
                let text: String = glyphs.iter().map(|g| g.text.as_str()).collect();
                let image_count = page
                    .objects()
                    .iter()
                    .filter(|o| matches!(o, PdfPageObject::Image(_)))
                    .count();
                total_text += utf16_len(&text) as u64;
                pages.push(PdfPageInfo {
                    page: i,
                    text_length: utf16_len(&text),
                    image_count,
                    math_density: (math_density(&text) * 10000.0).round() / 10000.0,
                });
            }
            Ok(PdfInfo {
                path: path.to_string(),
                page_count: total,
                // TS: Math.round(totalText / Math.max(doc.numPages, 1)) (pdf-ops.ts:181).
                mean_text_length: (total_text as f64 / total.max(1) as f64).round() as usize,
                pages,
            })
        })
    }

    fn extract(&self, bytes: &[u8], spec: &str) -> Result<String, String> {
        with_doc(bytes, |doc| {
            let total = doc.pages().len() as usize;
            let pages = parse_page_spec(spec, total);
            if pages.is_empty() {
                return Ok("No pages selected — page spec matched nothing.".to_string());
            }
            let converted = document_to_markdown(doc, &pages);
            Ok(converted
                .iter()
                .map(|p| format!("--- Page {} ---\n{}", p.number(), p.markdown()))
                .collect::<Vec<_>>()
                .join("\n"))
        })
    }

    fn search(
        &self,
        bytes: &[u8],
        query: &str,
        context_lines: usize,
        literal: bool,
    ) -> Result<Vec<PdfSearchHit>, String> {
        let pattern = if literal {
            regex::RegexBuilder::new(&regex::escape(query))
                .case_insensitive(true)
                .build()
                .map_err(|e| format!("Invalid regex: {e}"))?
        } else {
            regex::RegexBuilder::new(query)
                .case_insensitive(true)
                .build()
                .map_err(|e| format!("Invalid regex: {e}"))?
        };
        with_doc(bytes, |doc| {
            let total = doc.pages().len() as usize;
            let all: Vec<usize> = (1..=total).collect();
            let mut hits = Vec::new();
            for page in document_to_markdown(doc, &all) {
                let text = page.markdown();
                let lines: Vec<&str> = text.split('\n').collect();
                for (ln, line) in lines.iter().enumerate() {
                    if !pattern.is_match(line) {
                        continue;
                    }
                    let start = ln.saturating_sub(context_lines);
                    let end = ln
                        .saturating_add(context_lines)
                        .saturating_add(1)
                        .min(lines.len());
                    let context = lines[start..end]
                        .iter()
                        .enumerate()
                        .map(|(j, l)| {
                            format!(
                                "{} {}",
                                if start + j == ln { ">>>" } else { "   " },
                                l
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    hits.push(PdfSearchHit {
                        page: page.number(),
                        line: ln + 1,
                        context,
                    });
                }
            }
            Ok(hits)
        })
    }

    fn render_pages(
        &self,
        bytes: &[u8],
        pages: &[usize],
        dpi: f64,
        crop: Option<PdfCrop>,
        fit_long_side: Option<f64>,
    ) -> Result<Vec<(usize, Vec<u8>)>, String> {
        let opts = render_options(dpi, crop, fit_long_side)?;
        with_doc(bytes, |doc| {
            let total = doc.pages().len() as usize;
            let mut out = Vec::new();
            for &page_no in pages {
                if page_no < 1 || page_no > total {
                    continue;
                }
                let page = doc
                    .pages()
                    .get((page_no - 1) as PdfPageIndex)
                    .map_err(|e| e.to_string())?;
                out.push((page_no, paint_page(&page, &opts)?));
            }
            Ok(out)
        })
    }
}

// ─── path-facing convenience (openDocument reads the file per op) ───────────

fn read_pdf(path: &Path) -> Result<Vec<u8>, String> {
    // Reject multi-GB PDFs before reading (metadata) and bound the read
    // itself (special files report a zero length), so an oversized input
    // fails with the TS size error instead of OOMing.
    let metadata = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if metadata.len() > MAX_PDF_FIGURE_BYTES {
        return Err(PDF_FIGURE_SIZE_ERROR.to_string());
    }
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_PDF_FIGURE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_PDF_FIGURE_BYTES {
        return Err(PDF_FIGURE_SIZE_ERROR.to_string());
    }
    Ok(bytes)
}

/// TS `pdfProbe` (pdf-ops.ts:149-152): resolves only for parseable PDFs.
pub fn probe_pdf(path: &Path) -> Result<usize, String> {
    PdfiumEngine.page_count(&read_pdf(path)?)
}

/// Page count from caller-owned bytes (the admission path).
pub fn pdf_page_count_bytes(bytes: &[u8]) -> Result<usize, String> {
    PdfiumEngine.page_count(bytes)
}

/// TS `pdfInfo` (pdf-ops.ts:155-184) over a file path.
pub fn pdf_info(path: &Path) -> Result<PdfInfo, String> {
    PdfiumEngine.info(&read_pdf(path)?, &path.to_string_lossy())
}

/// TS `pdfExtract` (pdf-ops.ts:264-270) over a file path.
pub fn pdf_extract(path: &Path, spec: &str) -> Result<String, String> {
    PdfiumEngine.extract(&read_pdf(path)?, spec)
}

/// TS `pdfSearch` (pdf-ops.ts:282-318) over a file path.
pub fn pdf_search(
    path: &Path,
    query: &str,
    context_lines: usize,
    literal: bool,
) -> Result<Vec<PdfSearchHit>, String> {
    PdfiumEngine.search(&read_pdf(path)?, query, context_lines, literal)
}

/// TS `renderPdfPages` (headless.ts:642-673) over a file path.
pub fn render_pdf_pages(
    path: &Path,
    pages: &[usize],
    dpi: f64,
    fit_long_side: Option<f64>,
) -> Result<Vec<(usize, Vec<u8>)>, String> {
    PdfiumEngine.render_pages(&read_pdf(path)?, pages, dpi, None, fit_long_side)
}

/// One page or crop rendered to a canonical PNG (pdf-figure.ts path).
/// TS: `renderOpenPdfPage`/`renderPdfPages` (headless.ts:592-673).
pub fn render_page_png(
    bytes: &[u8],
    page: usize,
    dpi: f64,
    crop: Option<PdfCrop>,
    fit_long_side: Option<f64>,
) -> Result<Vec<u8>, String> {
    let rendered = PdfiumEngine.render_pages(bytes, &[page], dpi, crop, fit_long_side)?;
    rendered
        .into_iter()
        .next()
        .map(|(_, png)| png)
        .ok_or_else(|| format!("PDF page {page} does not exist"))
}

// ─── figure source (pdf-figure.ts) ──────────────────────────────────────────

/// TS: `FIGURE_LONG_SIDE` (pdf-figure.ts:9) — pages and crops render at
/// about this long side; storage caps at 1600 too.
pub const FIGURE_LONG_SIDE: f64 = 1600.0;
/// TS: `MAX_FIGURE_DPI` (pdf-figure.ts:11) — a small crop stops gaining
/// detail here instead of upscaling further.
pub const MAX_FIGURE_DPI: f64 = 300.0;
/// TS: `MIN_CROP_SIDE` (pdf-figure.ts:12).
pub const MIN_CROP_SIDE: u32 = 16;

/// A box in the pixels of the page image the maker was shown.
/// TS: `CropBox` (pdf-figure.ts:24-29).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CropBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// JS number formatting for the crop error (`${pageWidth}`): integers
/// print bare.
fn js_page_number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Clamp a pixel box to the page and turn it into page fractions.
/// TS: `cropFraction` (pdf-figure.ts:146-160) — each side clamped to the
/// page, at least `MIN_CROP_SIDE` px kept per side (exact error string),
/// fractions rounded to 4 decimal places.
pub fn crop_fraction(b: &CropBox, page_width: f64, page_height: f64) -> Result<PdfCrop, String> {
    if ![b.x, b.y, b.width, b.height].iter().all(|v| v.is_finite()) {
        return Err("x, y, width and height must be numbers".to_string());
    }
    let clamp = |v: f64, max: f64| v.clamp(0.0, max);
    let left = clamp(b.x, page_width);
    let top = clamp(b.y, page_height);
    let right = clamp(b.x + b.width, page_width);
    let bottom = clamp(b.y + b.height, page_height);
    if right - left < MIN_CROP_SIDE as f64 || bottom - top < MIN_CROP_SIDE as f64 {
        return Err(format!(
            "the crop must cover at least {MIN_CROP_SIDE}\u{d7}{MIN_CROP_SIDE} px of the {}\u{d7}{} page",
            js_page_number(page_width),
            js_page_number(page_height)
        ));
    }
    let round = |v: f64| (v * 10_000.0).round() / 10_000.0;
    let x = round(left / page_width);
    let y = round(top / page_height);
    Ok(PdfCrop {
        x,
        y,
        width: round(right / page_width).min(1.0) - x,
        height: round(bottom / page_height).min(1.0) - y,
    })
}

/// One PDF held as a single authorized byte snapshot for figure work:
/// the preview page and every crop render from these same bytes, never
/// by re-reading a path. TS: `loadPdfFigureSource` (pdf-figure.ts:114-143)
/// holds one opened pdfjs document over the snapshot; pdfium-render's
/// `PdfDocument` borrows the byte slice (`PdfDocument<'_>`), so the
/// document is scoped per render over the held bytes here instead of a
/// self-referential struct — the observable snapshot law (one byte
/// snapshot, path never re-read) is identical.
#[derive(Clone)]
pub struct PdfFigureSource {
    bytes: Vec<u8>,
    page_count: usize,
}

impl std::fmt::Debug for PdfFigureSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PdfFigureSource")
            .field("bytes_len", &self.bytes.len())
            .field("page_count", &self.page_count)
            .finish()
    }
}

impl PdfFigureSource {
    /// Open one byte snapshot (the caller bounds the read; the 64 MiB
    /// cap is re-checked here with the TS size-error string). Parses the
    /// document once to record the page count.
    pub fn open(bytes: Vec<u8>) -> Result<Self, String> {
        if bytes.len() as u64 > MAX_PDF_FIGURE_BYTES {
            return Err(PDF_FIGURE_SIZE_ERROR.to_string());
        }
        let page_count = PdfiumEngine.page_count(&bytes)?;
        Ok(Self { bytes, page_count })
    }

    /// The document's page count (TS `doc.numPages`).
    pub fn page_count(&self) -> usize {
        self.page_count
    }

    /// The held snapshot bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Render one whole page at the figure consts (dpi 300, long side
    /// capped at 1600). TS: `renderOpenPdfPage` with no crop
    /// (pdf-figure.ts:121-122).
    pub fn render_page(&self, page: usize) -> Result<Vec<u8>, String> {
        self.render(page, None)
    }

    /// Render a page-fraction crop of one page at the figure consts.
    /// TS: `crop` → `renderOpenPdfPage(..., { crop })` (pdf-figure.ts:134).
    pub fn render_crop(&self, page: usize, crop: PdfCrop) -> Result<Vec<u8>, String> {
        self.render(page, Some(crop))
    }

    fn render(&self, page: usize, crop: Option<PdfCrop>) -> Result<Vec<u8>, String> {
        if page < 1 || page > self.page_count {
            return Err(format!("PDF page {page} does not exist"));
        }
        let opts = render_options(MAX_FIGURE_DPI, crop, Some(FIGURE_LONG_SIDE))?;
        with_doc(&self.bytes, |doc| {
            let page_obj = doc
                .pages()
                .get((page - 1) as PdfPageIndex)
                .map_err(|e| e.to_string())?;
            paint_page(&page_obj, &opts)
        })
    }
}

// ─── page specs (pdf-ops.ts parsePageSpec; pdf-reader.ts specNumbers) ───────

/// JS `parseInt(s, 10)`: leading whitespace, optional sign, digit run.
fn js_parse_int(s: &str) -> Option<i64> {
    let t = s.trim_start();
    let (sign, digits) = if let Some(rest) = t.strip_prefix('-') {
        (-1i64, rest)
    } else if let Some(rest) = t.strip_prefix('+') {
        (1i64, rest)
    } else {
        (1i64, t)
    };
    let run: String = digits.chars().take_while(|c| c.is_ascii_digit()).collect();
    if run.is_empty() {
        return None;
    }
    run.parse::<i64>().ok().map(|v| sign * v)
}

/// TS `parsePageSpec` (pdf-ops.ts:187-205): 'all' | '1-5' | '1,3,7' | '3',
/// clamped to the document, sorted unique.
pub fn parse_page_spec(spec: &str, total: usize) -> Vec<usize> {
    if spec.trim().to_lowercase() == "all" {
        return (1..=total).collect();
    }
    let mut pages: HashSet<usize> = HashSet::new();
    for part in spec.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if p.contains('-') {
            // JS split("-", 2): at most the first two fields survive.
            let mut fields = p.splitn(3, '-');
            let (Some(start_raw), Some(end_raw)) = (fields.next(), fields.next()) else {
                continue;
            };
            let (Some(start), Some(end)) = (js_parse_int(start_raw), js_parse_int(end_raw)) else {
                continue;
            };
            let start = start.max(1);
            let end = (end as i128).min(total as i128);
            let mut pg = start as i128;
            while pg <= end {
                pages.insert(pg as usize);
                pg += 1;
            }
        } else if let Some(pg) = js_parse_int(p) {
            if pg >= 1 && (pg as usize) <= total {
                pages.insert(pg as usize);
            }
        }
    }
    let mut out: Vec<usize> = pages.into_iter().collect();
    out.sort_unstable();
    out
}

/// Finite ceiling applied when `cap` is `None`, so a spec like
/// `"1-999999999"` cannot enumerate (and OOM/hang) unboundedly. The
/// TS `"all"` quirk in `spec_numbers` is unaffected: it still maps an
/// infinite cap to the literal `"Infinity"` spec, which parses to
/// no pages at all.
const MAX_SPEC_PAGES: usize = 10_000;

/// TS `specNumbers` (pdf-reader.ts:386-405) — the driver's bookkeeping
/// parser, ported faithfully INCLUDING its "all" quirk: "all" becomes the
/// single spec `` `${cap}` `` (page `cap` itself; with an infinite cap the
/// literal string "Infinity", which parses to no pages at all).
pub fn spec_numbers(spec: &str, cap: Option<usize>) -> Vec<usize> {
    let cap_f = cap.map_or(MAX_SPEC_PAGES as f64, |c| c as f64);
    let parts: Vec<String> = if spec.trim().to_lowercase() == "all" {
        vec![cap.map_or_else(|| "Infinity".to_string(), |c| c.to_string())]
    } else {
        spec.split(',').map(str::to_string).collect()
    };
    let mut out: HashSet<usize> = HashSet::new();
    for part in &parts {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if p.contains('-') {
            let mut fields = p.splitn(3, '-');
            let (Some(s), Some(e)) = (fields.next(), fields.next()) else {
                continue;
            };
            // TS: start = Math.max(1, parseInt(s) || 1); end = Math.min(parseInt(e) || start, start + cap - 1)
            let start: i64 = match js_parse_int(s) {
                None | Some(0) => 1,
                Some(v) => v.max(1),
            };
            let end0: i64 = match js_parse_int(e) {
                None | Some(0) => start,
                Some(v) => v,
            };
            let end = (end0 as f64).min(start as f64 + cap_f - 1.0);
            // Saturating float→int cast; breaking at `end_clamped`
            // (before incrementing) keeps `pg == i64::MAX` from
            // overflowing on the next step.
            let end_clamped = end as i64;
            let mut pg = start;
            while (pg as f64) <= end && (out.len() as f64) < cap_f {
                out.insert(pg as usize);
                if pg >= end_clamped {
                    break;
                }
                pg = pg.saturating_add(1);
            }
        } else if let Some(pg) = js_parse_int(p) {
            if pg >= 1 && (out.len() as f64) < cap_f {
                out.insert(pg as usize);
            }
        }
    }
    let mut v: Vec<usize> = out.into_iter().collect();
    v.sort_unstable();
    v
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// TS `mathDensity` (pdf-ops.ts:125-144): unicode-range heuristic; the
/// denominator is JS string length (UTF-16 units).
fn math_density(text: &str) -> f64 {
    let mut math_chars = 0u64;
    for c in text.chars() {
        let code = c as u32;
        if (0x2200..=0x22ff).contains(&code)
            || (0x2100..=0x214f).contains(&code)
            || (0x2190..=0x21ff).contains(&code)
            || (0x27c0..=0x27ef).contains(&code)
            || (0x2980..=0x29ff).contains(&code)
            || (0x2a00..=0x2aff).contains(&code)
            || (0x0370..=0x03ff).contains(&code)
            || (0x1d400..=0x1d7ff).contains(&code)
            || "∫∑∏√∂∇∞≈≠≤≥±×÷∈∉⊂⊃∪∩∧∨¬∀∃∅".contains(c)
        {
            math_chars += 1;
        }
    }
    math_chars as f64 / (utf16_len(text).max(1) as f64)
}

// ─── glyphs: pdfium chars grouped into pdfjs-shaped lines ───────────────────

/// pdf-markdown.ts `Glyph` (pdf-markdown.ts:17-26). `rtl` is always false
/// with pdfium chars (see module doc).
#[derive(Debug, Clone)]
struct Glyph {
    text: String,
    x: f64,
    y: f64,
    size: f64,
    width: f64,
    #[allow(dead_code)]
    rtl: bool,
    rotated: bool,
    has_eol: bool,
}

fn page_glyphs(page: &PdfPage<'_>) -> Vec<Glyph> {
    let Ok(text) = page.text() else {
        return Vec::new();
    };
    let mut glyphs: Vec<Glyph> = Vec::new();
    let mut line_y: Option<f64> = None;
    for ch in text.chars().iter() {
        let Some(c) = ch.unicode_char() else {
            continue;
        };
        let bounds = ch.loose_bounds().ok();
        let (mut width, mut size) = (0.0f64, 0.0f64);
        if let Some(b) = &bounds {
            width = (b.right().value - b.left().value).max(0.0) as f64;
            size = (b.top().value - b.bottom().value).max(0.0) as f64;
        }
        let scaled = ch.scaled_font_size().value as f64;
        if scaled > 0.0 {
            size = scaled;
        }
        if size <= 0.0 {
            size = 1.0;
        }
        let x = ch
            .origin_x()
            .ok()
            .map(|p| p.value as f64)
            .unwrap_or_else(|| bounds.as_ref().map_or(0.0, |b| b.left().value as f64));
        let y = ch
            .origin_y()
            .ok()
            .map(|p| p.value as f64)
            .unwrap_or_else(|| bounds.as_ref().map_or(0.0, |b| b.bottom().value as f64));
        // Line breaks: baseline moved by more than half a glyph, or the
        // stream jumps back to the left margin (new line / next column).
        let break_line = match (line_y, glyphs.last()) {
            (Some(ly), Some(prev)) => {
                (y - ly).abs() > 0.5 * size.max(prev.size) || x < prev.x - 2.0 * prev.size
            }
            _ => false,
        };
        if break_line {
            if let Some(last) = glyphs.last_mut() {
                last.has_eol = true;
            }
            line_y = Some(y);
        }
        if line_y.is_none() {
            line_y = Some(y);
        }
        glyphs.push(Glyph {
            text: c.to_string(),
            x,
            y,
            size,
            width,
            rtl: false,
            rotated: false,
            has_eol: false,
        });
    }
    glyphs
}

// ─── pdf-markdown.ts port ───────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Line {
    text: String,
    rotated: bool,
    size: f64,
    y: f64,
    x0: f64,
}

#[derive(Debug, Clone)]
enum Block {
    Heading { level: usize, text: String },
    Item { depth: usize, y: f64, text: String },
    Paragraph { text: String },
}

const MAX_HEADING_CHARS: usize = 150;

fn is_bullet_char(c: char) -> bool {
    matches!(c, '\u{2022}' | '\u{25cf}' | '\u{25aa}' | '\u{2013}' | '\u{2014}' | '\u{f0b7}' | '-')
}

/// TS `BULLET` (pdf-markdown.ts:46): `^\s*[•●▪–—\uF0B7-]\s+`.
fn bullet_prefix_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < text.len() {
        let c = text[i..].chars().next()?;
        if c.is_whitespace() {
            i += c.len_utf8();
        } else {
            break;
        }
    }
    let c = text[i..].chars().next()?;
    if !is_bullet_char(c) {
        return None;
    }
    i += c.len_utf8();
    let ws_start = i;
    while i < text.len() {
        let c = text[i..].chars().next()?;
        if c.is_whitespace() {
            i += c.len_utf8();
        } else {
            break;
        }
    }
    if i == ws_start {
        return None;
    }
    let _ = bytes;
    Some(i)
}

fn is_bullet(text: &str) -> bool {
    bullet_prefix_len(text).is_some()
}

/// TS `clean` (pdf-markdown.ts:55): compat NFKC (ligatures only here —
/// module doc), private-use drop, control drop.
fn clean(s: &str) -> String {
    let ligatures: [(char, &str); 8] = [
        ('\u{fb00}', "ff"),
        ('\u{fb01}', "fi"),
        ('\u{fb02}', "fl"),
        ('\u{fb03}', "ffi"),
        ('\u{fb04}', "ffl"),
        ('\u{fb05}', "st"),
        ('\u{fb06}', "st"),
        ('\u{fb07}', ""),
    ];
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if let Some((_, rep)) = ligatures.iter().find(|(lc, _)| *lc == c) {
            out.push_str(rep);
            continue;
        }
        let code = c as u32;
        if (0xe000..=0xf8ff).contains(&code) {
            continue;
        }
        if code <= 0x08 || (0x0b..=0x1f).contains(&code) || code == 0x7f {
            continue;
        }
        out.push(c);
    }
    out
}

fn round_size(l: &Line) -> f64 {
    (l.size * 10.0).round() / 10.0
}

/// TS `mostlyLetters` (pdf-markdown.ts:58).
fn mostly_letters(s: &str) -> bool {
    let letters = s.chars().filter(|c| c.is_alphabetic()).count();
    let non_space = s.chars().filter(|c| !c.is_whitespace()).count();
    (letters as f64) >= (non_space as f64) / 2.0
}

/// TS `toLine` (pdf-markdown.ts:75-102) with rtl=false (pdfium order).
fn to_line(glyphs: &[Glyph]) -> Option<Line> {
    let visible: Vec<&Glyph> = glyphs.iter().filter(|g| !g.text.trim().is_empty()).collect();
    let first = *visible.first()?;
    let mut joined = String::new();
    let mut prev_end: Option<f64> = None;
    for g in glyphs {
        let size = if g.size != 0.0 { g.size } else { 1.0 };
        let apart = prev_end.is_some_and(|pe| g.x - pe > size * 0.25 || g.x < pe - size * 2.0);
        if apart
            && !g.text.is_empty()
            && !joined.ends_with(|c: char| c.is_whitespace())
            && !g.text.starts_with(|c: char| c.is_whitespace())
        {
            joined.push(' ');
        }
        joined.push_str(&g.text);
        if !g.text.is_empty() {
            prev_end = Some(g.x + g.width);
        }
    }
    let text: String = clean(&joined).split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    Some(Line {
        text,
        rotated: visible.iter().any(|g| g.rotated),
        size: visible.iter().map(|g| g.size).fold(f64::MIN, f64::max),
        y: first.y,
        x0: visible.iter().map(|g| g.x).fold(f64::MAX, f64::min),
    })
}

fn visible_glyphs(line: &[Glyph]) -> Vec<Glyph> {
    let mut v: Vec<Glyph> = line
        .iter()
        .filter(|g| !g.text.trim().is_empty() && !g.rotated && !g.rtl)
        .cloned()
        .collect();
    v.sort_by(|a, b| a.x.total_cmp(&b.x));
    v
}

struct Gap {
    lo: f64,
    hi: f64,
    y: f64,
    size: f64,
    index: usize,
}

/// TS `gapsIn` (pdf-markdown.ts:107-113).
fn gaps_in(line: &[Glyph]) -> Vec<Gap> {
    let v = visible_glyphs(line);
    let mut out = Vec::new();
    for (k, g) in v.iter().enumerate().skip(1) {
        let prev = &v[k - 1];
        let lo = prev.x + prev.width;
        if g.x - lo >= g.size.max(6.0) {
            out.push(Gap {
                lo,
                hi: g.x,
                y: g.y,
                size: g.size,
                index: 0,
            });
        }
    }
    out
}

/// TS `isProseColumn` (pdf-markdown.ts:117-124).
fn is_prose_column(halves: &[Vec<Glyph>]) -> bool {
    let with_gaps = halves.iter().filter(|h| !gaps_in(h).is_empty()).count();
    if (with_gaps as f64) > (halves.len() as f64) * 0.3 {
        return false;
    }
    let texts: Vec<String> = halves
        .iter()
        .map(|half| {
            visible_glyphs(half)
                .iter()
                .map(|g| g.text.clone())
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .to_string()
        })
        .collect();
    let mut lengths: Vec<usize> = texts.iter().map(|t| t.chars().count()).collect();
    lengths.sort_unstable();
    let median = lengths.get(lengths.len() / 2).copied().unwrap_or(0);
    let joined_texts = texts.join(" ");
    let words: Vec<&str> = joined_texts.split_whitespace().collect();
    let lowercase = words
        .iter()
        .filter(|w| w.chars().any(|c| c.is_lowercase()))
        .count();
    median >= 15 && (lowercase as f64) >= (words.len() as f64) / 2.0
}

/// Recursion ceiling for `split_columns`: past this depth the lines are
/// returned unsplit instead of recursing (and re-scanning gaps) forever.
const MAX_SPLIT_DEPTH: usize = 32;

/// TS `splitColumns` (pdf-markdown.ts:129-155).
fn split_columns(lines: Vec<Vec<Glyph>>) -> Vec<Vec<Glyph>> {
    split_columns_at(lines, 0)
}

fn split_columns_at(lines: Vec<Vec<Glyph>>, depth: usize) -> Vec<Vec<Glyph>> {
    if depth >= MAX_SPLIT_DEPTH {
        return lines;
    }
    let mut gaps: Vec<Gap> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        for mut gap in gaps_in(line) {
            gap.index = index;
            gaps.push(gap);
        }
    }
    for seed in &gaps {
        let (mut lo, mut hi) = (seed.lo, seed.hi);
        let mut members: Vec<usize> = Vec::new();
        let mut ys: Vec<f64> = Vec::new();
        for gap in &gaps {
            let nlo = lo.max(gap.lo);
            let nhi = hi.min(gap.hi);
            if nhi - nlo < seed.size * 0.5 {
                continue;
            }
            lo = nlo;
            hi = nhi;
            if !members.contains(&gap.index) {
                members.push(gap.index);
            }
            ys.push(gap.y);
        }
        if members.len() < 5 {
            continue;
        }
        let top = ys.iter().copied().fold(f64::MIN, f64::max) + seed.size;
        let bottom = ys.iter().copied().fold(f64::MAX, f64::min) - seed.size;
        let region: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| visible_glyphs(line).iter().any(|g| g.y <= top && g.y >= bottom))
            .map(|(i, _)| i)
            .collect();
        if region.iter().any(|&i| {
            visible_glyphs(&lines[i])
                .iter()
                .any(|g| g.x < hi - 1.0 && g.x + g.width > lo + 1.0)
        }) {
            continue;
        }
        let mid = (lo + hi) / 2.0;
        let half = |line: &[Glyph], left: bool| -> Vec<Glyph> {
            line.iter()
                .filter(|g| ((g.x + g.width / 2.0) < mid) == left)
                .cloned()
                .collect()
        };
        if !(is_prose_column(
            &members.iter().map(|&i| half(&lines[i], true)).collect::<Vec<_>>(),
        ) && is_prose_column(
            &members.iter().map(|&i| half(&lines[i], false)).collect::<Vec<_>>(),
        )) {
            continue;
        }
        let column = |left: bool| -> Vec<Vec<Glyph>> {
            region
                .iter()
                .map(|&i| half(&lines[i], left))
                .filter(|l| l.iter().any(|g| !g.text.trim().is_empty()))
                .collect()
        };
        let first = region[0];
        let mut out: Vec<Vec<Glyph>> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            if !region.contains(&i) && i < first {
                out.push(l.clone());
            }
        }
        out.extend(column(true));
        out.extend(column(false));
        for (i, l) in lines.iter().enumerate() {
            if !region.contains(&i) && i > first {
                out.push(l.clone());
            }
        }
        return split_columns_at(out, depth.saturating_add(1));
    }
    lines
}

/// TS `bodySize` (pdf-markdown.ts:194-201).
fn body_size(lines: &[Line]) -> f64 {
    let mut counts: Vec<(i64, usize)> = Vec::new();
    for l in lines {
        if l.rotated {
            continue;
        }
        let key = l.size.round() as i64;
        let w = utf16_len(&l.text);
        if let Some((_, n)) = counts.iter_mut().find(|(k, _)| *k == key) {
            *n += w;
        } else {
            counts.push((key, w));
        }
    }
    let mut best = 0i64;
    let mut most = 0usize;
    for (size, n) in counts {
        if n > most {
            most = n;
            best = size;
        }
    }
    best as f64
}

/// TS `titleFirst` (pdf-markdown.ts:206-214), index-based.
fn title_first(lines: Vec<Line>, body: f64) -> Vec<Line> {
    if lines.len() < 2 {
        return lines;
    }
    let mut order: Vec<usize> = (0..lines.len()).collect();
    order.sort_by(|&a, &b| lines[b].y.total_cmp(&lines[a].y));
    let (top_i, next_i) = (order[0], order[1]);
    let (top, next) = (&lines[top_i], &lines[next_i]);
    if top_i == 0 || top.size < body + 1.95 || top.y - next.y < top.size * 0.8 {
        // TS returns `lines` unchanged when the top line is already first
        // in stream order OR the size/gap conditions fail (i <= 0 covers it).
        return lines;
    }
    let top_size = top.size;
    let mut j = top_i + 1;
    while j < lines.len()
        && (lines[j].size - top_size).abs() < 0.5
        && lines[j - 1].y - lines[j].y < top_size * 1.8
    {
        j += 1;
    }
    let mut out: Vec<Line> = Vec::with_capacity(lines.len());
    out.extend(lines[top_i..j].iter().cloned());
    out.extend(lines[..top_i].iter().cloned());
    out.extend(lines[j..].iter().cloned());
    out
}

/// TS `toBlocks` (pdf-markdown.ts:216-242).
fn to_blocks(lines: &[Line], body: f64) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut list_xs: Vec<f64> = Vec::new();
    for l in lines {
        let bullet = is_bullet(&l.text);
        let level: usize = if l.rotated
            || bullet
            || round_size(l) < body + 1.95
            || !mostly_letters(&l.text)
        {
            0
        } else if l.size >= body * 1.6 {
            1
        } else if l.size >= body * 1.3 {
            2
        } else {
            3
        };
        if level > 0 {
            blocks.push(Block::Heading {
                level,
                text: l.text.clone(),
            });
        } else if bullet {
            let indent = l.size * 0.3;
            let last_item_y = blocks.iter().rev().find_map(|b| match b {
                Block::Item { y, .. } => Some(*y),
                _ => None,
            });
            if last_item_y.is_some_and(|y| l.y > y + indent) {
                list_xs.clear();
            }
            while list_xs.last().is_some_and(|&last| l.x0 < last - indent) {
                list_xs.pop();
            }
            if list_xs.last().is_none_or(|&last| l.x0 > last + indent) {
                list_xs.push(l.x0);
            }
            let stripped = l.text[bullet_prefix_len(&l.text).unwrap_or(0)..].to_string();
            blocks.push(Block::Item {
                depth: list_xs.len() - 1,
                y: l.y,
                text: stripped,
            });
        } else {
            blocks.push(Block::Paragraph {
                text: l.text.clone(),
            });
        }
    }
    blocks
}

/// TS `toMarkdown` (pdf-markdown.ts:244-260).
fn blocks_to_markdown(blocks: &[Block]) -> String {
    let plain = |s: &str| match s.strip_prefix('#') {
        Some(rest) => format!("\\#{rest}"),
        None => s.to_string(),
    };
    let parts: Vec<String> = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| match b {
            Block::Heading { level, text } => {
                if utf16_len(text) <= MAX_HEADING_CHARS {
                    format!("{} {}", "#".repeat(*level), text)
                } else {
                    plain(text)
                }
            }
            Block::Item { depth, text, .. } => {
                let next_is_item = matches!(blocks.get(i + 1), Some(Block::Item { .. }));
                format!(
                    "{}- {}{}",
                    "  ".repeat(*depth),
                    plain(text),
                    if next_is_item { "\n" } else { "" }
                )
            }
            Block::Paragraph { text } => plain(text),
        })
        .collect();
    parts.join("\n\n").replace("\n\n\n", "\n")
}

/// TS `documentToMarkdown` (pdf-markdown.ts:264-291) over pdfium glyphs.
fn document_to_markdown(doc: &PdfDocument<'_>, page_numbers: &[usize]) -> Vec<PdfMarkdownPage> {
    let mut out = Vec::new();
    for &n in page_numbers {
        let Ok(page) = doc.pages().get((n - 1) as PdfPageIndex) else {
            continue;
        };
        let glyphs = page_glyphs(&page);
        // scanPage grouping (pdf-markdown.ts:162-167).
        let mut groups: Vec<Vec<Glyph>> = vec![Vec::new()];
        for g in &glyphs {
            groups.last_mut().unwrap().push(g.clone());
            if g.has_eol {
                groups.push(Vec::new());
            }
        }
        let lines: Vec<Line> = split_columns(groups)
            .iter()
            .filter_map(|g| to_line(g))
            .collect();
        if lines.is_empty() {
            let has_image = page
                .objects()
                .iter()
                .any(|o| matches!(o, PdfPageObject::Image(_)));
            out.push(if has_image {
                PdfMarkdownPage::ImageOnly { number: n }
            } else {
                PdfMarkdownPage::Empty { number: n }
            });
            continue;
        }
        let top = lines.iter().map(round_size).fold(f64::MIN, f64::max);
        let below: Vec<Line> = lines
            .iter()
            .filter(|l| round_size(l) < top)
            .cloned()
            .collect();
        let body = {
            let b = body_size(&below);
            if b != 0.0 { b } else { body_size(&lines) }
        };
        let markdown = blocks_to_markdown(&to_blocks(&title_first(lines, body), body));
        out.push(PdfMarkdownPage::Text {
            number: n,
            markdown,
        });
    }
    out
}

// ─── canvas geometry + painting (headless.ts:521-632) ───────────────────────

/// TS `pdfCanvasGeometry` (headless.ts:529-567).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasGeometry {
    pub scale: f64,
    pub width: u32,
    pub height: u32,
}

pub fn pdf_canvas_geometry(base_width: f64, base_height: f64, dpi: f64) -> Result<CanvasGeometry, String> {
    if !base_width.is_finite() || !base_height.is_finite() || base_width <= 0.0 || base_height <= 0.0 {
        return Err("PDF page dimensions must be finite and positive".to_string());
    }
    if !dpi.is_finite() || dpi <= 0.0 || dpi / 72.0 == 0.0 {
        return Err("PDF render DPI must be finite and positive".to_string());
    }
    let max_side = MAX_PDF_CANVAS_SIDE as f64;
    let max_px = MAX_PDF_CANVAS_PIXELS as f64;
    let mut scale = (dpi / 72.0).min(max_side / base_width).min(max_side / base_height);
    let area = (base_width * scale) * (base_height * scale);
    if area > max_px {
        scale *= (max_px / area).sqrt();
    }
    let dims = |s: f64| -> (u64, u64) {
        (
            (base_width * s).ceil().max(1.0) as u64,
            (base_height * s).ceil().max(1.0) as u64,
        )
    };
    let fits = |s: f64| -> bool {
        let (w, h) = dims(s);
        w <= MAX_PDF_CANVAS_SIDE && h <= MAX_PDF_CANVAS_SIDE && w * h <= MAX_PDF_CANVAS_PIXELS
    };
    if !fits(scale) {
        let (mut low, mut high) = (0.0f64, scale);
        for _ in 0..64 {
            let mid = low + (high - low) / 2.0;
            if fits(mid) {
                low = mid;
            } else {
                high = mid;
            }
        }
        scale = low;
    }
    if scale <= 0.0 || base_width * scale == 0.0 || base_height * scale == 0.0 {
        return Err("PDF page dimensions cannot be rendered at a positive scale".to_string());
    }
    let (w, h) = dims(scale);
    Ok(CanvasGeometry {
        scale,
        width: w as u32,
        height: h as u32,
    })
}

/// TS `checkPdfCrop` (headless.ts:569-574).
fn check_pdf_crop(crop: &PdfCrop) -> Result<(), String> {
    if ![crop.x, crop.y, crop.width, crop.height].iter().all(|v| v.is_finite()) {
        return Err("PDF crop values must be finite numbers".to_string());
    }
    if crop.width <= 0.0 || crop.height <= 0.0 {
        return Err("PDF crop width and height must be greater than 0".to_string());
    }
    let slack = 1e-9;
    if crop.x < 0.0 || crop.y < 0.0 || crop.x + crop.width > 1.0 + slack || crop.y + crop.height > 1.0 + slack {
        return Err("PDF crop must lie inside the page".to_string());
    }
    Ok(())
}

struct RenderOpts {
    dpi: f64,
    crop: PdfCrop,
    fit_long_side: Option<f64>,
}

/// TS `pdfRenderOptions` (headless.ts:576-588).
fn render_options(dpi: f64, crop: Option<PdfCrop>, fit_long_side: Option<f64>) -> Result<RenderOpts, String> {
    if !dpi.is_finite() || dpi <= 0.0 || dpi / 72.0 == 0.0 {
        return Err("PDF render DPI must be finite and positive".to_string());
    }
    let crop = crop.unwrap_or(PdfCrop {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    });
    check_pdf_crop(&crop)?;
    if fit_long_side.is_some_and(|f| !(f.is_finite() && f > 0.0)) {
        return Err("PDF render fitLongSide must be finite and positive".to_string());
    }
    Ok(RenderOpts {
        dpi,
        crop,
        fit_long_side,
    })
}

/// TS `paintPdfPage` (headless.ts:596-632) over pdfium: geometry from the
/// crop region, then a fixed-size (or origin-shifted + clipped for crops)
/// pdfium render, encoded PNG, canonicalized by `provider_safe_png`.
fn paint_page(page: &PdfPage<'_>, opts: &RenderOpts) -> Result<Vec<u8>, String> {
    let base_width = page.width().value as f64;
    let base_height = page.height().value as f64;
    let region_width = base_width * opts.crop.width;
    let region_height = base_height * opts.crop.height;
    let region_dpi = match opts.fit_long_side {
        Some(fit) => opts.dpi.min((fit * 72.0) / region_width.max(region_height)),
        None => opts.dpi,
    };
    let geometry = pdf_canvas_geometry(region_width, region_height, region_dpi)?;
    let full_crop = opts.crop.x == 0.0
        && opts.crop.y == 0.0
        && opts.crop.width == 1.0
        && opts.crop.height == 1.0;
    let config = if full_crop {
        PdfRenderConfig::new()
            .set_fixed_size(geometry.width as Pixels, geometry.height as Pixels)
    } else {
        let ox = (opts.crop.x * base_width * geometry.scale).round() as Pixels;
        let oy = (opts.crop.y * base_height * geometry.scale).round() as Pixels;
        PdfRenderConfig::new()
            .scale_page_by_factor(geometry.scale as f32)
            .set_fixed_size(geometry.width as Pixels, geometry.height as Pixels)
            .set_origin(-ox, -oy)
            .clip(0, 0, geometry.width as Pixels, geometry.height as Pixels)
    };
    let bitmap = page.render_with_config(&config).map_err(|e| e.to_string())?;
    let image = bitmap.as_image().map_err(|e| e.to_string())?;
    let mut png: Vec<u8> = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(crate::png::provider_safe_png(&png))
}

#[cfg(test)]
mod tests {
    use super::*;

    // parity: pdf-figure.ts:146-160 (cropFraction) — clamp to the page,
    // 4dp rounding, exact min-side error.
    #[test]
    fn crop_fraction_clamps_rounds_and_reports_min_side() {
        let crop = crop_fraction(
            &CropBox {
                x: -10.0,
                y: 0.0,
                width: 200.0,
                height: 100.0,
            },
            1000.0,
            800.0,
        )
        .unwrap();
        assert_eq!(crop.x, 0.0);
        assert_eq!(crop.y, 0.0);
        assert_eq!(crop.width, 0.19);
        assert_eq!(crop.height, 0.125);

        // Right edge clamps at the page: width = 1 - 0.9.
        let crop = crop_fraction(
            &CropBox {
                x: 900.0,
                y: 700.0,
                width: 200.0,
                height: 200.0,
            },
            1000.0,
            800.0,
        )
        .unwrap();
        assert_eq!(crop.x, 0.9);
        assert_eq!(crop.y, 0.875);
        assert!((crop.width - 0.1).abs() < 1e-12, "{}", crop.width);
        assert!((crop.height - 0.125).abs() < 1e-12, "{}", crop.height);

        let err = crop_fraction(
            &CropBox {
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
            },
            1000.0,
            800.0,
        )
        .unwrap_err();
        assert_eq!(
            err,
            "the crop must cover at least 16\u{d7}16 px of the 1000\u{d7}800 page"
        );

        let err = crop_fraction(
            &CropBox {
                x: f64::NAN,
                y: 0.0,
                width: 100.0,
                height: 100.0,
            },
            1000.0,
            800.0,
        )
        .unwrap_err();
        assert_eq!(err, "x, y, width and height must be numbers");
    }

    // parity: pdf-figure.ts:114-134 — one byte snapshot renders the page
    // and a crop; out-of-range pages name the missing page.
    #[test]
    fn figure_source_renders_page_and_crop_from_one_snapshot() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../learnharness/tests/fixtures/sample-3page.pdf"
        );
        let bytes = std::fs::read(path).unwrap();
        let source = PdfFigureSource::open(bytes).unwrap();
        assert_eq!(source.page_count(), 3);

        let page = source.render_page(1).unwrap();
        assert!(page.starts_with(b"\x89PNG\r\n\x1a\n"), "PNG signature");

        let crop = crop_fraction(
            &CropBox {
                x: 10.0,
                y: 10.0,
                width: 400.0,
                height: 300.0,
            },
            1600.0,
            1200.0,
        )
        .unwrap();
        let cropped = source.render_crop(1, crop).unwrap();
        assert!(cropped.starts_with(b"\x89PNG\r\n\x1a\n"), "PNG signature");
        assert!(
            cropped.len() < page.len(),
            "the crop is a smaller render than the whole page"
        );

        let err = source.render_page(9).unwrap_err();
        assert_eq!(err, "PDF page 9 does not exist");
    }

    #[test]
    fn spec_numbers_huge_range_is_capped_and_i64_max_does_not_overflow() {
        let capped = spec_numbers("1-999999999", None);
        assert_eq!(capped.len(), MAX_SPEC_PAGES);
        assert_eq!(capped.first(), Some(&1));
        assert_eq!(capped.last(), Some(&MAX_SPEC_PAGES));

        // `pg += 1` at i64::MAX must saturate/break, never wrap or panic.
        assert_eq!(
            spec_numbers("9223372036854775807-9223372036854775807", None),
            vec![i64::MAX as usize]
        );
        assert_eq!(
            spec_numbers("9223372036854775807-9223372036854775807", Some(6)),
            vec![i64::MAX as usize]
        );

        // The TS "all" quirk survives the finite None cap (see MAX_SPEC_PAGES).
        assert!(spec_numbers("all", None).is_empty());
    }
}

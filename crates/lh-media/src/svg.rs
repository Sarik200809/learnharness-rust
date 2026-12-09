//! SVG rasterization, the learner-image embed scanner and the annotation
//! placement protocol.
//!
//! Ports (behavior + error strings verbatim):
//! - `lib/svg-image-source.ts` (`svgImageSource`, render/display-only repairs)
//! - `src/agent/subagents/headless.ts:426-434,504-517` (`svgViewport`,
//!   `renderSvg`; `providerSafePng` lives in `png.rs`)
//! - `src/core/learner-image-svg.ts` (`embedLearnerImage`,
//!   `LEARNER_IMAGE_HREF`) — NOTE: the TS home is `lh-core`; this copy lives
//!   here for now and should move to lh-core when that crate is next touched
//!   (see the Batch V1 report follow-up).
//! - `src/agent/subagents/annotation-svg.ts` (`annotationPlacementProblem`)
//!
//! Rust/renderer divergences from the TS oracle, all deliberate and pinned
//! by tests in `tests/svg.rs`:
//! - usvg 0.49 accepts a namespace-less root `<svg>`; resvg-js rejects it
//!   with a "root node" error. `render_svg` restores the resvg-js rejection
//!   with an explicit root-namespace guard (after the display repair, so
//!   repaired ordinary figures still render and `xmlns=""` still fails).
//! - `linkedom` is a lenient parser; `roxmltree` is strict XML. Annotation
//!   inputs that fail XML parsing (unclosed tags, unbound prefixes such as
//!   a bare `xlink:href` with no declaration) report
//!   `"expected a complete SVG document"` here, where linkedom would parse
//!   them and later report a more specific protocol string.
//! - In linkedom, `xmlns`/`xmlns:xlink` declarations appear in the attribute
//!   list in source order; roxmltree separates namespace declarations from
//!   attributes. The annotation check therefore examines an element's
//!   namespace declarations before its other attributes. Single-problem
//!   documents (the whole TS corpus) report the identical string; an element
//!   carrying both a bad declaration and a bad attribute may report the
//!   declaration problem first.

use std::cell::RefCell;
use std::sync::{Arc, OnceLock};

use regex::{Captures, Regex};

use crate::png::provider_safe_png;

/// TS: `LEARNER_IMAGE_HREF` (`src/core/learner-image-svg.ts:3`).
pub const LEARNER_IMAGE_HREF: &str = "learner-image";

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// Rasterization resource caps: oversized inputs / raster bombs fail
/// cleanly instead of allocating an unbounded pixmap.
const MAX_SVG_BYTES: usize = 4 * 1024 * 1024;
const MAX_SVG_SIDE: u32 = 4096;
const MAX_SVG_PIXELS: u64 = 16 * 1024 * 1024;

// ─── Token-scanner regexes (the spec of the TS ports below) ─────────────────

/// `lib/svg-image-source.ts:7` — comments/CDATA/PIs and tags are tokens;
/// a bare `&nbsp;` is its own token.
const SOURCE_TOKEN_PAT: &str = r##"<!--[\s\S]*?(?:-->|$)|<!\[CDATA\[[\s\S]*?(?:\]\]>|$)|<\?[\s\S]*?(?:\?>|$)|<\/?[a-zA-Z](?:[^<>"']|"[^"]*"|'[^']*')*>|&nbsp;"##;
/// `src/core/learner-image-svg.ts:8` — same tokens, no `&nbsp;` branch.
const EMBED_TOKEN_PAT: &str = r##"<!--[\s\S]*?(?:-->|$)|<!\[CDATA\[[\s\S]*?(?:\]\]>|$)|<\?[\s\S]*?(?:\?>|$)|<\/?[a-zA-Z](?:[^<>"']|"[^"]*"|'[^']*')*>"##;
/// `lib/svg-image-source.ts:14` — whole attribute values are consumed so
/// quote-interior text cannot masquerade as a declaration.
const ROOT_ATTRS_PAT: &str = r##"\s([^\s=/>]+)(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+))?"##;
/// `src/core/learner-image-svg.ts:11`.
const EMBED_ATTRS_PAT: &str = r##"(\s+)([^\s=/>]+)(\s*=\s*)("[^"]*"|'[^']*')"##;

fn regex_once(
    pattern: &'static str,
    slot: &'static OnceLock<Option<Regex>>,
) -> Option<&'static Regex> {
    slot.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

fn source_token_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_once(SOURCE_TOKEN_PAT, &RE)
}

fn embed_token_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_once(EMBED_TOKEN_PAT, &RE)
}

fn root_attrs_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_once(ROOT_ATTRS_PAT, &RE)
}

fn embed_attrs_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_once(EMBED_ATTRS_PAT, &RE)
}

fn cap_str<'a>(caps: &Captures<'a>, index: usize) -> &'a str {
    caps.get(index).map(|m| m.as_str()).unwrap_or("")
}

/// JS `\s` test (Unicode whitespace plus the zero-width no-break space that
/// JS includes and Rust's `char::is_whitespace` does not).
fn js_is_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

/// `/^<name(?=[\s/>])/` on a tag token; `name` is ASCII.
fn tag_starts_with(token: &str, name: &str, case_insensitive: bool) -> bool {
    let bytes = token.as_bytes();
    if bytes.first() != Some(&b'<') || bytes.len() <= name.len() + 1 {
        return false;
    }
    let candidate = &token[1..1 + name.len()];
    let equal = if case_insensitive {
        candidate.eq_ignore_ascii_case(name)
    } else {
        candidate == name
    };
    if !equal {
        return false;
    }
    match token[1 + name.len()..].chars().next() {
        Some(c) => js_is_space(c) || c == '/' || c == '>',
        None => false,
    }
}

/// Port of `svgImageSource` (`lib/svg-image-source.ts:4-21`): comments, CDATA
/// and processing instructions are copied verbatim; the first `<svg>` tag
/// gains `xmlns="http://www.w3.org/2000/svg"` only when it has no `xmlns`
/// attribute of its own; every remaining `&nbsp;` (in tags and in text)
/// becomes `&#160;`.
pub fn svg_image_source(svg: &str) -> String {
    let Some(re) = source_token_re() else {
        return svg.to_string();
    };
    let found_root = RefCell::new(false);
    re.replace_all(svg, |caps: &Captures<'_>| {
        let token = cap_str(caps, 0);
        if token.starts_with("<!--") || token.starts_with("<![CDATA[") || token.starts_with("<?") {
            return token.to_string();
        }
        let mut repaired = token.to_string();
        if !*found_root.borrow() && tag_starts_with(token, "svg", true) {
            *found_root.borrow_mut() = true;
            let has_namespace = root_attrs_re()
                .map(|attrs| {
                    attrs
                        .captures_iter(token)
                        .any(|c| cap_str(&c, 1) == "xmlns")
                })
                .unwrap_or(false);
            if !has_namespace {
                // `token.replace(/^<svg/i, '$& xmlns="…"')` — offset 4 keeps
                // the author's original capitalization of `<svg`.
                repaired.insert_str(4, " xmlns=\"http://www.w3.org/2000/svg\"");
            }
        }
        repaired.replace("&nbsp;", "&#160;")
    })
    .into_owned()
}

// ─── Viewport (headless.ts:426-434) ─────────────────────────────────────────

fn char_at(s: &str, byte_index: usize) -> Option<(char, usize)> {
    s.get(byte_index..)?
        .chars()
        .next()
        .map(|c| (c, byte_index + c.len_utf8()))
}

fn skip_js_space(s: &str, mut index: usize) -> usize {
    while let Some((c, next)) = char_at(s, index) {
        if !js_is_space(c) {
            break;
        }
        index = next;
    }
    index
}

/// First `\b<keyword>\s*=\s*"?(\d+(?:\.\d+)?)` match anywhere in the string —
/// children included, a pre-existing TS quirk kept for parity
/// (`tests/svg-native-render.test.ts:94-96`). The `\b` is JS's ASCII word
/// boundary, so e.g. the `width` inside `stroke-width=` also matches.
fn first_dimension(svg: &str, keyword: &str) -> Option<f64> {
    let bytes = svg.as_bytes();
    let mut i = 0usize;
    while i + keyword.len() <= bytes.len() {
        if &bytes[i..i + keyword.len()] == keyword.as_bytes() {
            let boundary_ok =
                i == 0 || !matches!(bytes[i - 1], b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_');
            if boundary_ok {
                if let Some(value) = dimension_after(svg, i + keyword.len()) {
                    return Some(value);
                }
            }
        }
        i += 1;
    }
    None
}

fn dimension_after(svg: &str, mut index: usize) -> Option<f64> {
    let bytes = svg.as_bytes();
    index = skip_js_space(svg, index);
    if bytes.get(index) != Some(&b'=') {
        return None;
    }
    index += 1;
    index = skip_js_space(svg, index);
    if bytes.get(index) == Some(&b'"') {
        index += 1;
    }
    let start = index;
    while matches!(bytes.get(index), Some(b'0'..=b'9')) {
        index += 1;
    }
    if index == start {
        return None;
    }
    // `(?:\.\d+)?` — the fraction exists only when a digit follows the dot.
    if bytes.get(index) == Some(&b'.') && matches!(bytes.get(index + 1), Some(b'0'..=b'9')) {
        index += 1;
        while matches!(bytes.get(index), Some(b'0'..=b'9')) {
            index += 1;
        }
    }
    svg.get(start..index)?.parse::<f64>().ok()
}

fn ceil_dimension(value: f64) -> u32 {
    value.ceil() as u32
}

/// Port of `svgViewport` (`headless.ts:426-434`): a complete `opts` override
/// wins verbatim; otherwise each side is the first `width=`/`height=` number
/// anywhere in the document (ceiled), falling back to 900×700.
pub fn svg_viewport(svg: &str, opts: Option<(u32, u32)>) -> (u32, u32) {
    if let Some((width, height)) = opts {
        if width > 0 && height > 0 {
            return (width, height);
        }
    }
    let width = first_dimension(svg, "width")
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(ceil_dimension)
        .unwrap_or(900);
    let height = first_dimension(svg, "height")
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(ceil_dimension)
        .unwrap_or(700);
    (width, height)
}

// ─── Rendering (headless.ts:44-50, 504-517) ─────────────────────────────────

/// Port of `RenderSvgOptions` (`headless.ts:44-50`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderSvgOptions {
    /// Annotation images keep strict native input: skip ordinary repairs.
    pub native_only: bool,
    /// Viewport size — the TS pair overrides only when both are set.
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// TS quirk (`headless.ts:427`): `svgViewport` honors opts only when BOTH
/// width and height are truthy; a lone width is ignored and the document's
/// first `width=` (or the 900 default) decides the raster width.
fn render_target_width(svg: &str, opts: RenderSvgOptions) -> u32 {
    if let (Some(width), Some(height)) = (opts.width, opts.height) {
        if width > 0 && height > 0 {
            return width;
        }
    }
    svg_viewport(svg, None).0
}

fn first_installed_family<'a>(db: &fontdb::Database, candidates: &[&'a str]) -> Option<&'a str> {
    candidates.iter().copied().find(|name| {
        db.query(&fontdb::Query {
            families: &[fontdb::Family::Name(name)],
            ..Default::default()
        })
        .is_some()
    })
}

fn system_fontdb() -> Arc<fontdb::Database> {
    static FONTDB: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    FONTDB
        .get_or_init(|| {
            let mut db = fontdb::Database::new();
            db.load_system_fonts();
            // Deliberate divergence from `@resvg/resvg-js`
            // (`loadSystemFonts: true` only, headless.ts:513): fontdb's
            // built-in generic mappings point at Times New Roman / Arial /
            // Courier New, which are absent on many Linux installs (this
            // dev box included) — text would silently vanish where
            // resvg-js renders it via the OS's Arial/Helvetica. When a
            // generic family does not resolve, repoint it at the first
            // installed metric-compatible substitute. No-op when the
            // defaults resolve (macOS/Windows), so behavior there is
            // unchanged. Recorded as a suggested parity-deviations line.
            let generic = |db: &fontdb::Database, family: fontdb::Family<'_>| {
                db.query(&fontdb::Query {
                    families: &[family],
                    ..Default::default()
                })
                .is_some()
            };
            if !generic(&db, fontdb::Family::Serif) {
                if let Some(name) = first_installed_family(
                    &db,
                    &[
                        "Times New Roman",
                        "Liberation Serif",
                        "DejaVu Serif",
                        "Noto Serif",
                    ],
                ) {
                    db.set_serif_family(name);
                }
            }
            if !generic(&db, fontdb::Family::SansSerif) {
                if let Some(name) = first_installed_family(
                    &db,
                    &[
                        "Arial",
                        "Liberation Sans",
                        "DejaVu Sans",
                        "Noto Sans",
                        "Helvetica",
                    ],
                ) {
                    db.set_sans_serif_family(name);
                }
            }
            if !generic(&db, fontdb::Family::Monospace) {
                if let Some(name) = first_installed_family(
                    &db,
                    &[
                        "Courier New",
                        "Liberation Mono",
                        "DejaVu Sans Mono",
                        "Noto Sans Mono",
                    ],
                ) {
                    db.set_monospace_family(name);
                }
            }
            Arc::new(db)
        })
        .clone()
}

/// resvg-js rejects a root that is not in the SVG namespace ("root node");
/// usvg 0.49 accepts a namespace-less root. Restore the resvg-js behavior.
/// Runs on the post-repair source, so ordinary figures (whose missing
/// namespace was just added) pass while `xmlns=""` and wrong namespaces —
/// which the repair deliberately leaves alone — still fail.
fn reject_non_svg_namespace_root(source: &str) -> Result<(), String> {
    let xml_options = roxmltree::ParsingOptions {
        allow_dtd: false,
        ..Default::default()
    };
    if let Ok(doc) = roxmltree::Document::parse_with_options(source, xml_options) {
        if doc.root_element().tag_name().namespace() != Some(SVG_NS) {
            return Err(usvg::Error::ParsingFailed(roxmltree::Error::NoRootNode).to_string());
        }
    }
    Ok(())
}

/// Port of `renderSvg` (`headless.ts:504-517`): static native rasterization
/// to a provider-safe PNG. Unless `native_only`, the two display repairs of
/// `svg_image_source` apply first. Errors propagate with the renderer's own
/// wording (usvg/roxmltree messages carry the same "root node",
/// "unknown entity" and "never closed" substrings the TS tests match).
pub fn render_svg(svg: &str, opts: RenderSvgOptions) -> Result<Vec<u8>, String> {
    if svg.len() > MAX_SVG_BYTES {
        return Err("SVG exceeds 4 MiB; provide a smaller SVG".to_string());
    }
    let width = render_target_width(svg, opts);
    let source = if opts.native_only {
        svg.to_string()
    } else {
        svg_image_source(svg)
    };
    reject_non_svg_namespace_root(&source)?;

    // Block usvg's default string resolver, which reads arbitrary local
    // files named by `<image href="…"/>` (e.g. `/path/to/file.png` or
    // `/dev/zero`). Only `data:` raster images are accepted; recursive
    // sub-SVGs (`image/svg+xml`, `text/plain` sniffing) are rejected.
    let options = usvg::Options {
        fontdb: system_fontdb(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_string: Box::new(|_, _| None),
            resolve_data: Box::new(|mime, data, _opts| {
                if mime.eq_ignore_ascii_case("image/png") {
                    Some(usvg::ImageKind::PNG(data))
                } else if mime.eq_ignore_ascii_case("image/jpeg")
                    || mime.eq_ignore_ascii_case("image/jpg")
                {
                    Some(usvg::ImageKind::JPEG(data))
                } else if mime.eq_ignore_ascii_case("image/gif") {
                    Some(usvg::ImageKind::GIF(data))
                } else if mime.eq_ignore_ascii_case("image/webp") {
                    Some(usvg::ImageKind::WEBP(data))
                } else {
                    None
                }
            }),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(&source, &options).map_err(|e| e.to_string())?;

    // `fitTo: { mode: "width", value: width }` (headless.ts:512): raster
    // width is exact, height follows the intrinsic aspect.
    let target = tree
        .size()
        .scale_to_width(width as f32)
        .ok_or_else(|| "target size is zero".to_string())?;
    let pixel_width = target.width().ceil() as u32;
    let pixel_height = target.height().ceil() as u32;
    if pixel_width == 0 || pixel_height == 0 {
        return Err("target size is zero".to_string());
    }
    if pixel_width > MAX_SVG_SIDE || pixel_height > MAX_SVG_SIDE {
        return Err(format!(
            "SVG raster size {pixel_width}x{pixel_height} exceeds the {MAX_SVG_SIDE} pixel side limit"
        ));
    }
    if (pixel_width as u64)
        .checked_mul(pixel_height as u64)
        .is_none_or(|pixels| pixels > MAX_SVG_PIXELS)
    {
        return Err(format!(
            "SVG raster size {pixel_width}x{pixel_height} exceeds the {MAX_SVG_PIXELS} pixel limit"
        ));
    }

    let mut pixmap = resvg::tiny_skia::Pixmap::new(pixel_width, pixel_height)
        .ok_or_else(|| "cannot create pixmap".to_string())?;
    pixmap.fill(resvg::tiny_skia::Color::WHITE); // `background: "#ffffff"`
    let transform = resvg::tiny_skia::Transform::from_scale(
        target.width() / tree.size().width(),
        target.height() / tree.size().height(),
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // The white background makes every pixel opaque, so tiny-skia's
    // premultiplied buffer is already the straight-alpha image.
    let image = image::RgbaImage::from_raw(pixel_width, pixel_height, pixmap.data().to_vec())
        .ok_or_else(|| "cannot encode PNG".to_string())?;
    let mut encoded = Vec::new();
    image::DynamicImage::ImageRgba8(image)
        .write_to(
            &mut std::io::Cursor::new(&mut encoded),
            image::ImageFormat::Png,
        )
        .map_err(|e| e.to_string())?;
    Ok(provider_safe_png(&encoded))
}

// ─── Learner-image embed (src/core/learner-image-svg.ts) ────────────────────

/// Port of `embedLearnerImage` (`src/core/learner-image-svg.ts:6-16`):
/// substitutes `data:<mime>;base64,<data>` for the literal placeholder
/// `learner-image` only in an actual `<image>` element's quoted `href` /
/// `xlink:href` attribute — never in comments, CDATA, processing
/// instructions, text, other elements, or lookalike text inside another
/// attribute's value. Quote style is preserved.
///
/// NOTE: home per design is lh-core (TS `src/core/learner-image-svg.ts`);
/// kept in lh-media this wave, move pending (see module docs).
pub fn embed_learner_image(svg: &str, mime: &str, data_base64: &str) -> String {
    let uri = format!("data:{mime};base64,{data_base64}");
    let Some(re) = embed_token_re() else {
        return svg.to_string();
    };
    re.replace_all(svg, |caps: &Captures<'_>| {
        let token = cap_str(caps, 0);
        if !tag_starts_with(token, "image", false) {
            return token.to_string();
        }
        let Some(attr_re) = embed_attrs_re() else {
            return token.to_string();
        };
        attr_re
            .replace_all(token, |attrs: &Captures<'_>| {
                let space = cap_str(attrs, 1);
                let name = cap_str(attrs, 2);
                let equals = cap_str(attrs, 3);
                let value = cap_str(attrs, 4);
                let inner = value.get(1..value.len().saturating_sub(1)).unwrap_or("");
                if (name != "href" && name != "xlink:href") || inner != LEARNER_IMAGE_HREF {
                    return format!("{space}{name}{equals}{value}");
                }
                let quote = value.get(..1).unwrap_or("\"");
                format!("{space}{name}{equals}{quote}{uri}{quote}")
            })
            .into_owned()
    })
    .into_owned()
}

// ─── Annotation placement protocol (annotation-svg.ts:7-41) ─────────────────

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    !needle.is_empty()
        && needle.len() <= haystack.len()
        && haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

/// The raw qualified tag name (`s:script`, `svg`, `foreignObject`, …) read
/// from the source range. linkedom preserves qualified names in
/// `localName`; roxmltree exposes only the expanded (local) name, so the
/// raw spelling is recovered from the byte range (roxmltree "positions").
fn raw_tag_qname<'a>(svg: &'a str, node: roxmltree::Node<'_, 'a>) -> &'a str {
    let local = node.tag_name().name();
    let range = node.range();
    if svg.as_bytes().get(range.start) != Some(&b'<') {
        return local;
    }
    let Some(rest) = svg.get(range.start + 1..) else {
        return local;
    };
    let end = rest
        .find(|c: char| js_is_space(c) || c == '/' || c == '>')
        .unwrap_or(rest.len());
    let raw = &rest[..end];
    if raw.is_empty() {
        local
    } else {
        raw
    }
}

/// The raw qualified attribute name (`xlink:href`, `xml:lang`, …), likewise
/// from the source range; roxmltree's `Attribute::name` is local-only.
fn raw_attr_qname<'a>(svg: &'a str, attr: roxmltree::Attribute<'_, 'a>) -> &'a str {
    let range = attr.range_qname();
    svg.get(range.clone()).unwrap_or_else(|| attr.name())
}

fn raw_attr_value<'a>(svg: &'a str, node: roxmltree::Node<'a, 'a>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attr| raw_attr_qname(svg, *attr) == name)
        .map(|attr| attr.value())
}

/// JS `Number(value)` for the `getAttribute` results the protocol compares
/// (`annotation-svg.ts:19`): `null` → 0, `""` → 0, whitespace trimmed,
/// `0x`/`0b`/`0o` integers, everything else decimal — garbage is NaN.
fn js_number(value: Option<&str>) -> f64 {
    let Some(raw) = value else {
        return 0.0;
    };
    let s = raw.trim_matches(|c: char| js_is_space(c));
    if s.is_empty() {
        return 0.0;
    }
    match s {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ] {
        if let Some(digits) = s.strip_prefix(prefix) {
            return u64::from_str_radix(digits, radix)
                .map(|v| v as f64)
                .unwrap_or(f64::NAN);
        }
    }
    if s.bytes()
        .any(|b| b.is_ascii_alphabetic() && b != b'e' && b != b'E')
    {
        return f64::NAN;
    }
    s.parse::<f64>().unwrap_or(f64::NAN)
}

/// `/^#[A-Za-z_][\w:.-]*$/` (JS `\w` is ASCII).
fn is_fragment_ref(value: &str) -> bool {
    let mut chars = value.chars();
    if chars.next() != Some('#') {
        return false;
    }
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':' || c == '.' || c == '-')
}

/// `/url\s*\(/i` anywhere in the value.
fn contains_url_paren(value: &str) -> bool {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() < 4 {
        return false;
    }
    (0..=chars.len() - 4).any(|i| {
        chars[i].eq_ignore_ascii_case(&'u')
            && chars[i + 1].eq_ignore_ascii_case(&'r')
            && chars[i + 2].eq_ignore_ascii_case(&'l')
            && {
                let mut j = i + 3;
                while j < chars.len() && js_is_space(chars[j]) {
                    j += 1;
                }
                j < chars.len() && chars[j] == '('
            }
    })
}

/// `/^url\(\s*['"]?#[A-Za-z_][\w:.-]*['"]?\s*\)$/i` — the whole attribute
/// value must be exactly one local fragment reference.
fn is_url_fragment_only(value: &str) -> bool {
    let chars: Vec<char> = value.chars().collect();
    let len = chars.len();
    if len < 5
        || !chars[0].eq_ignore_ascii_case(&'u')
        || !chars[1].eq_ignore_ascii_case(&'r')
        || !chars[2].eq_ignore_ascii_case(&'l')
        || chars[3] != '('
    {
        return false;
    }
    let mut i = 4;
    while i < len && js_is_space(chars[i]) {
        i += 1;
    }
    if i < len && (chars[i] == '\'' || chars[i] == '"') {
        i += 1;
    }
    if i >= len || chars[i] != '#' {
        return false;
    }
    i += 1;
    if i >= len || !(chars[i].is_ascii_alphabetic() || chars[i] == '_') {
        return false;
    }
    i += 1;
    while i < len
        && (chars[i].is_ascii_alphanumeric()
            || chars[i] == '_'
            || chars[i] == ':'
            || chars[i] == '.'
            || chars[i] == '-')
    {
        i += 1;
    }
    if i < len && (chars[i] == '\'' || chars[i] == '"') {
        i += 1;
    }
    while i < len && js_is_space(chars[i]) {
        i += 1;
    }
    i < len && chars[i] == ')' && i + 1 == len
}

/// Nearest `xmlns:xlink` declaration on the element or an ancestor,
/// mirroring the TS owner walk (`annotation-svg.ts:29-33`).
fn ancestor_xlink_uri(node: roxmltree::Node<'_, '_>) -> Option<String> {
    let mut current = Some(node);
    while let Some(owner) = current {
        if let Some(ns) = owner.namespaces().find(|ns| ns.name() == Some("xlink")) {
            return Some(ns.uri().to_string());
        }
        current = owner.parent_element();
    }
    None
}

/// Port of `annotationPlacementProblem` (`annotation-svg.ts:7-41`): returns
/// the first protocol problem with the learner-image placement, or `None`
/// when the SVG is a valid annotation. Called on the pre-embed SVG (the
/// placeholder is checked literally, exactly as in `visual-maker.ts:275`).
///
/// Divergences from linkedom (see module docs): strict-XML parse failures
/// report `"expected a complete SVG document"`, and namespace declarations
/// are examined before an element's other attributes.
pub fn annotation_placement_problem(svg: &str, natural_w: u32, natural_h: u32) -> Option<String> {
    if contains_ascii_case_insensitive(svg, "<!doctype")
        || contains_ascii_case_insensitive(svg, "<!entity")
    {
        return Some("annotation SVGs cannot declare entities or a document type".to_string());
    }
    if svg.contains("<?") {
        return Some("annotation SVGs cannot contain processing instructions".to_string());
    }
    let doc = match roxmltree::Document::parse(svg) {
        Ok(doc) => doc,
        Err(_) => return Some("expected a complete SVG document".to_string()),
    };
    if raw_tag_qname(svg, doc.root_element()) != "svg" {
        return Some("expected a complete SVG document".to_string());
    }

    let elements: Vec<roxmltree::Node<'_, '_>> =
        doc.descendants().filter(|n| n.is_element()).collect();
    let images: Vec<roxmltree::Node<'_, '_>> = elements
        .iter()
        .copied()
        .filter(|element| raw_tag_qname(svg, *element) == "image")
        .collect();
    if images.len() != 1 {
        return Some(format!(
            "the SVG must place the learner's image exactly once with <image href=\"{LEARNER_IMAGE_HREF}\" \u{2026}/> (found {})",
            images.len()
        ));
    }
    let image = images[0];
    let hrefs: Vec<roxmltree::Attribute<'_, '_>> = image
        .attributes()
        .filter(|attr| {
            let name = raw_attr_qname(svg, *attr);
            name == "href" || name == "xlink:href"
        })
        .collect();
    if hrefs.len() != 1 || hrefs[0].value() != LEARNER_IMAGE_HREF {
        return Some(format!(
            "the image must use exactly one href=\"{LEARNER_IMAGE_HREF}\""
        ));
    }
    // Identity check (`annotation-svg.ts:18`): the literal placeholder must
    // actually substitute. Decoded lookalikes (`learner&#45;image`) pass the
    // value check above (attribute values are entity-decoded in both
    // parsers) but fail here.
    if embed_learner_image(svg, "image/png", "") == svg {
        return Some("use the literal learner-image placeholder in the image href".to_string());
    }
    if js_number(raw_attr_value(svg, image, "width")) != natural_w as f64
        || js_number(raw_attr_value(svg, image, "height")) != natural_h as f64
    {
        return Some(format!(
            "place the image at its natural {natural_w}\u{D7}{natural_h} pixel size"
        ));
    }

    const BANNED_ELEMENTS: [&str; 8] = [
        "script",
        "foreignobject",
        "style",
        "animate",
        "animatemotion",
        "animatetransform",
        "set",
        "discard",
    ];
    for element in &elements {
        let element = *element;
        let raw_name = raw_tag_qname(svg, element);
        if raw_name.contains(':') {
            return Some("annotation SVG elements cannot use namespace prefixes".to_string());
        }
        if BANNED_ELEMENTS.contains(&element.tag_name().name().to_lowercase().as_str()) {
            return Some(
                "annotation SVGs must use static SVG marks and inline styling".to_string(),
            );
        }
        // Namespace declarations (roxmltree lists these separately from
        // attributes; TS `annotation-svg.ts:26-27` sees them in the
        // attribute list — see the module divergence note).
        for ns in element.namespaces() {
            match ns.name() {
                None => {
                    if ns.uri() != SVG_NS {
                        return Some("annotation SVGs must use the SVG namespace".to_string());
                    }
                }
                Some(prefix) => {
                    if prefix != "xlink" || ns.uri() != XLINK_NS {
                        return Some(
                            "annotation SVGs cannot declare namespace aliases".to_string(),
                        );
                    }
                }
            }
        }
        for attr in element.attributes() {
            let name = raw_attr_qname(svg, attr);
            let value = attr.value();
            if name.contains(':')
                && !matches!(
                    name,
                    "xmlns:xlink" | "xlink:href" | "xml:lang" | "xml:space"
                )
            {
                return Some("annotation SVGs cannot use qualified attribute aliases".to_string());
            }
            if name == "xlink:href" && ancestor_xlink_uri(element).as_deref() != Some(XLINK_NS) {
                return Some(
                    "xlink:href requires the standard XLink namespace declaration".to_string(),
                );
            }
            if name
                .get(..2)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("on"))
            {
                return Some("annotation SVGs cannot contain event handlers".to_string());
            }
            // TS order note: the qualified-alias check above already fires
            // for `xml:base`, so that branch of `annotation-svg.ts:35` is
            // unreachable under linkedom too; kept for source parity.
            if name == "xml:base"
                || value.contains('\\')
                || contains_ascii_case_insensitive(value, "@import")
            {
                return Some(
                    "annotation SVGs cannot change resource bases or use escaped resource syntax"
                        .to_string(),
                );
            }
            if (name == "href" || name == "xlink:href")
                && element.id() != image.id()
                && !is_fragment_ref(value)
            {
                return Some("annotation SVGs cannot reference other files or URLs".to_string());
            }
            if contains_url_paren(value) && !is_url_fragment_only(value) {
                return Some(
                    "annotation SVG resources must be local fragment references".to_string(),
                );
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn center_rgba(png: &[u8]) -> [u8; 4] {
        let image = image::load_from_memory(png)
            .expect("rendered PNG decodes")
            .to_rgba8();
        let (w, h) = image.dimensions();
        image.get_pixel(w / 2, h / 2).0
    }

    fn solid_red_png_bytes(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba([255, 0, 0, 255]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("PNG encodes");
        bytes
    }

    /// `<image href="/abs/path.png"/>` must NOT read the local file:
    /// the canvas stays the renderer's white background, not the
    /// red PNG that exists on disk at that path.
    #[test]
    fn render_svg_does_not_read_local_image_files() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "lh-media-svg-href-test-{}-{nanos}.png",
            std::process::id()
        ));
        std::fs::write(&path, solid_red_png_bytes(80, 40)).expect("temp PNG writes");
        let href = path.to_string_lossy().replace('\\', "/");
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><image href="{href}" x="0" y="0" width="80" height="40"/></svg>"##
        );
        let result = render_svg(&svg, RenderSvgOptions::default());
        let _ = std::fs::remove_file(&path);
        let png = result.expect("render succeeds without the external image");
        assert_eq!(
            center_rgba(&png),
            [255, 255, 255, 255],
            "local file image must not be read/rendered"
        );
    }

    /// Recursive sub-SVG data URLs are rejected by the data resolver:
    /// only raster `data:` images may render.
    #[test]
    fn render_svg_rejects_sub_svg_data_urls() {
        let nested = r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><rect width="80" height="40" fill="red"/></svg>"##;
        let href = format!(
            "data:image/svg+xml;base64,{}",
            crate::resize::b64_encode(nested.as_bytes())
        );
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><image href="{href}" x="0" y="0" width="80" height="40"/></svg>"##
        );
        let png = render_svg(&svg, RenderSvgOptions::default()).expect("render succeeds");
        assert_eq!(
            center_rgba(&png),
            [255, 255, 255, 255],
            "sub-SVG data URL must not be rendered"
        );
    }

    #[test]
    fn render_svg_rejects_raster_size_bomb_without_allocating() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100000" height="100000"/>"##;
        let err = render_svg(svg, RenderSvgOptions::default())
            .expect_err("100000x100000 raster must fail cleanly");
        assert!(err.contains("exceeds"), "{err}");
        assert!(err.contains("100000"), "{err}");
    }

    #[test]
    fn render_svg_rejects_oversized_input() {
        let padding = "x".repeat(MAX_SVG_BYTES);
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><!-- {padding} --></svg>"##
        );
        let err = render_svg(&svg, RenderSvgOptions::default())
            .expect_err("input over the byte cap must fail cleanly");
        assert!(err.contains("4 MiB"), "{err}");
    }
}

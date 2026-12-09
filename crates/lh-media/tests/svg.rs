//! SVG native rendering, display repairs, learner-image embed and the
//! annotation placement protocol.
//! parity: learnharness/tests/svg-native-render.test.ts,
//! learnharness/tests/svg-image.test.tsx:35-61,
//! learnharness/tests/learner-image-snapshots.test.ts:219-262 — spec 06 §3.3.

use lh_media::{
    annotation_placement_problem, embed_learner_image, render_svg, svg_image_source, svg_viewport,
    RenderSvgOptions, LEARNER_IMAGE_HREF,
};

const RED: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><rect width="80" height="40" fill="red"/></svg>"#;

/// TS `pngFacts` (svg-native-render.test.ts:12-25) plus a decoded view.
fn png_facts(png: &[u8]) -> (u32, u32, usize) {
    assert_eq!(
        &png[0..8],
        &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a],
        "PNG signature"
    );
    let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    let mut idats = 0;
    let mut off = 8usize;
    while off < png.len() {
        let len = u32::from_be_bytes([png[off], png[off + 1], png[off + 2], png[off + 3]]) as usize;
        if &png[off + 4..off + 8] == b"IDAT" {
            idats += 1;
        }
        off += 12 + len;
    }
    (w, h, idats)
}

fn center_pixel(png: &[u8]) -> [u8; 4] {
    let image = image::load_from_memory(png)
        .expect("rendered PNG decodes")
        .to_rgba8();
    let (w, h) = image.dimensions();
    image.get_pixel(w / 2, h / 2).0
}

fn default_opts() -> RenderSvgOptions {
    RenderSvgOptions::default()
}

// ─── svg_image_source (svg-image.test.tsx:35-61) ────────────────────────────

#[test]
fn svg_image_source_leaves_comments_and_cdata_unchanged() {
    let figure = r#"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="160" viewBox="0 0 320 160"><text>θ &amp; φ: 50% #1</text></svg>"#;
    let source = figure.replace(
        "</svg>",
        "<!-- &nbsp; <svg> --><![CDATA[&nbsp; <svg>]]></svg>",
    );
    assert_eq!(svg_image_source(&source), source);
}

#[test]
fn svg_image_source_adds_only_a_missing_root_namespace() {
    let source = r#"<?xml version="1.0"?><!-- <svg xmlns="wrong"> --><svg data-note=' xmlns="not-a-declaration" ' xmlns:xlink="http://www.w3.org/1999/xlink"><svg/></svg>"#;
    let expected = source.replace(
        "<svg data-note=",
        r#"<svg xmlns="http://www.w3.org/2000/svg" data-note="#,
    );
    assert_eq!(svg_image_source(source), expected);
    assert_eq!(svg_image_source(&expected), expected, "idempotent");
}

#[test]
fn svg_image_source_never_replaces_an_explicit_namespace() {
    for declaration in [
        r#"xmlns="http://www.w3.org/2000/svg""#,
        r#"xmlns = 'other'"#,
        r#"xmlns="""#,
    ] {
        let source = format!(r#"<svg {declaration}><text>Example</text></svg>"#);
        assert_eq!(svg_image_source(&source), source, "{declaration}");
    }
}

#[test]
fn svg_image_source_converts_nbsp_outside_verbatim_tokens() {
    let source = r#"<?example &nbsp;?><svg xmlns="http://www.w3.org/2000/svg" aria-label="A&nbsp;B"><text>A&nbsp;B &amp;nbsp; &#160;</text><!-- &nbsp; --><![CDATA[&nbsp;]]></svg>"#;
    let expected = source
        .replace(r#"aria-label="A&nbsp;B""#, r#"aria-label="A&#160;B""#)
        .replace("<text>A&nbsp;B", "<text>A&#160;B");
    assert_eq!(svg_image_source(source), expected);
    assert_eq!(svg_image_source(&expected), expected, "idempotent");
}

// ─── svg_viewport (svg-native-render.test.ts:93-111 quirks + headless.ts:426) ─

#[test]
fn svg_viewport_reads_first_dimensions_anywhere_including_children() {
    // Pinned quirk: the first width=/height= in the document wins, even on
    // children (svg-native-render.test.ts:94-96).
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 200"><rect width="33" height="44"/></svg>"#;
    assert_eq!(svg_viewport(svg, None), (33, 44));
    // …including inside another attribute's name (`stroke-width=`).
    let svg =
        r#"<svg xmlns="http://www.w3.org/2000/svg" stroke-width="7" width="80" height="40"></svg>"#;
    assert_eq!(svg_viewport(svg, None).0, 7);
}

#[test]
fn svg_viewport_ceils_falls_back_and_honours_opts() {
    assert_eq!(
        svg_viewport(r#"<svg width="80.2" height="40.9"/>"#, None),
        (81, 41)
    );
    assert_eq!(svg_viewport("<svg/>", None), (900, 700));
    assert_eq!(
        svg_viewport(r#"<svg width="0" height="0"/>"#, None),
        (900, 700)
    );
    // The TS regex allows only an optional double quote, so a single-quoted
    // dimension never matches and the default applies (headless.ts:428).
    assert_eq!(
        svg_viewport("<svg width='80' height='40'/>", None),
        (900, 700)
    );
    assert_eq!(
        svg_viewport(r#"<svg width="80" height="40"/>"#, Some((500, 125))),
        (500, 125),
        "opts override wins"
    );
}

// ─── render_svg (svg-native-render.test.ts:44-124) ──────────────────────────

#[test]
fn render_svg_repairs_missing_namespace_with_actual_red_pixels() {
    let original = RED.replace(r#" xmlns="http://www.w3.org/2000/svg""#, "");
    assert!(
        !original.contains("xmlns"),
        "input has no namespace to repair-check"
    );
    let png = render_svg(&original, default_opts()).expect("repaired render");
    assert_eq!(png_facts(&png), (80, 40, 1));
    let image = image::load_from_memory(&png).unwrap().to_rgba8();
    assert_eq!(image.dimensions(), (80, 40));
    for pixel in image.pixels() {
        assert_eq!(pixel.0, [255, 0, 0, 255], "opaque red everywhere");
    }
}

#[test]
fn render_svg_nbsp_renders_byte_identical_to_numeric_entity() {
    let svg = RED.replace(
        "</svg>",
        "<text x=\"2\" y=\"20\" aria-label=\"A&nbsp;B\">A&nbsp;B</text></svg>",
    );
    let numeric = svg.replace("&nbsp;", "&#160;");
    assert_eq!(
        render_svg(&svg, default_opts()).expect("nbsp render"),
        render_svg(&numeric, default_opts()).expect("numeric render")
    );
}

#[test]
fn render_svg_native_only_keeps_annotation_inputs_strict() {
    let strict = RenderSvgOptions {
        native_only: true,
        ..Default::default()
    };
    let missing_ns = RED.replace(r#" xmlns="http://www.w3.org/2000/svg""#, "");
    let err = render_svg(&missing_ns, strict).expect_err("nativeOnly rejects missing xmlns");
    assert!(err.contains("root node"), "{err}");
    let nbsp = RED.replace("</svg>", "<text>A&nbsp;B</text></svg>");
    let err = render_svg(&nbsp, strict).expect_err("nativeOnly rejects &nbsp;");
    assert!(err.contains("unknown entity"), "{err}");
}

#[test]
fn render_svg_malformed_input_rejects() {
    let empty_ns = RED.replace(r#"xmlns="http://www.w3.org/2000/svg""#, r#"xmlns="""#);
    let err = render_svg(&empty_ns, default_opts()).expect_err("xmlns=\"\" is not repaired");
    assert!(err.contains("root node"), "{err}");
    let err = render_svg("<svg><unclosed>", default_opts()).expect_err("unclosed rejects");
    assert!(err.contains("never closed"), "{err}");
}

#[test]
fn render_svg_intrinsic_size_and_single_idat() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="160"><rect width="240" height="160" fill="#3355aa"/></svg>"##;
    let png = render_svg(svg, default_opts()).expect("intrinsic render");
    assert_eq!(png_facts(&png), (240, 160, 1));
    assert_eq!(center_pixel(&png), [0x33, 0x55, 0xaa, 255]);
}

#[test]
fn render_svg_viewbox_only_gets_900_wide_default_and_opts_override() {
    // No width= anywhere: svgViewport defaults to 900 wide (height 700 is
    // only fitTo's input default; the raster height follows the aspect).
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 200"><circle cx="150" cy="100" r="90" fill="#aa5533"/></svg>"##;
    let png = render_svg(svg, default_opts()).expect("viewBox render");
    assert_eq!(png_facts(&png), (900, 600, 1));
    assert_eq!(center_pixel(&png), [0xaa, 0x55, 0x33, 255]);

    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 100"><rect width="400" height="100" fill="#33aa55"/></svg>"##;
    let png = render_svg(
        svg,
        RenderSvgOptions {
            width: Some(500),
            height: Some(125),
            ..Default::default()
        },
    )
    .expect("opts render");
    assert_eq!(png_facts(&png), (500, 125, 1));
}

#[test]
fn render_svg_text_renders_with_system_fonts() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="100">
  <rect width="300" height="100" fill="#ffffff"/>
  <text x="150" y="60" text-anchor="middle" font-family="Helvetica, Arial, sans-serif" font-size="32" fill="#111111">Harness</text>
</svg>"##;
    let png = render_svg(svg, default_opts()).expect("text render");
    assert_eq!(png_facts(&png).0, 300);
    // TS asserts >1000 bytes against resvg-js's PNG encoder
    // (svg-native-render.test.ts:122); the `image` crate's encoder emits
    // this identical drawing at 943 bytes, so the portable form of the
    // check is: glyphs actually painted, and larger than the blank page.
    let blank = r##"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="100"><rect width="300" height="100" fill="#ffffff"/></svg>"##;
    let blank_png = render_svg(blank, default_opts()).expect("blank render");
    assert!(
        png.len() > blank_png.len(),
        "text rendered (png {} bytes > blank {} bytes)",
        png.len(),
        blank_png.len()
    );
    let image = image::load_from_memory(&png).unwrap().to_rgba8();
    let darkest = image
        .pixels()
        .map(|p| p.0[0] as u32 + p.0[1] as u32 + p.0[2] as u32)
        .min()
        .unwrap_or(u32::MAX);
    assert!(
        darkest < 150,
        "dark glyph pixels present (min channel sum {darkest})"
    );
}

// ─── embed_learner_image (learner-image-snapshots.test.ts:256-261 + core) ───

const ANNOTATION_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"><image href="learner-image" width="40" height="30"/><circle cx="5" cy="5" r="2"/></svg>"#;

#[test]
fn embed_replaces_only_the_actual_picture() {
    let result = embed_learner_image(ANNOTATION_SVG, "image/png", "AAAA");
    assert_eq!(result.matches("data:image/png;base64,AAAA").count(), 1);
    assert!(result.contains(r#"href="data:image/png;base64,AAAA""#));
}

#[test]
fn embed_preserves_comments_cdata_and_text_lookalikes() {
    let with_comment =
        ANNOTATION_SVG.replace("<image", r#"<!-- <image href="learner-image"/> --><image"#);
    let result = embed_learner_image(&with_comment, "image/png", "AAAA");
    assert!(result.contains(r#"<!-- <image href="learner-image"/> -->"#));
    assert_eq!(result.matches("data:image/png;base64,AAAA").count(), 1);

    let with_cdata_and_text = ANNOTATION_SVG.replace(
        "</svg>",
        r#"<text><![CDATA[<image href="learner-image"/>]]></text><text>href="learner-image"</text></svg>"#,
    );
    let result = embed_learner_image(&with_cdata_and_text, "image/png", "AAAA");
    assert!(result.contains(r#"<![CDATA[<image href="learner-image"/>]]>"#));
    assert!(result.contains(r#">href="learner-image"</text>"#));
    assert_eq!(result.matches("data:image/png;base64,AAAA").count(), 1);
}

#[test]
fn embed_quote_styles_and_attribute_kinds() {
    // Single quotes preserved; xlink:href substituted.
    let single = ANNOTATION_SVG.replace(r#"href="learner-image""#, "href='learner-image'");
    let result = embed_learner_image(&single, "image/png", "AAAA");
    assert!(
        result.contains("href='data:image/png;base64,AAAA'"),
        "{result}"
    );

    let xlink = ANNOTATION_SVG.replace(r#"href="learner-image""#, r#"xlink:href="learner-image""#);
    let result = embed_learner_image(&xlink, "image/jpeg", "BBBB");
    assert!(result.contains(r#"xlink:href="data:image/jpeg;base64,BBBB""#));

    // Non-image elements are never substituted.
    let use_only = r#"<svg xmlns="http://www.w3.org/2000/svg"><use href="learner-image"/></svg>"#;
    assert_eq!(embed_learner_image(use_only, "image/png", "AAAA"), use_only);

    // Case-sensitive `<image` (TS regex has no /i): uppercase stays literal.
    let upper = ANNOTATION_SVG.replace("<image", "<IMAGE");
    assert_eq!(embed_learner_image(&upper, "image/png", "AAAA"), upper);

    // Unquoted values never match the TS attribute regex.
    let unquoted = ANNOTATION_SVG.replace(r#"href="learner-image""#, "href=learner-image");
    assert_eq!(
        embed_learner_image(&unquoted, "image/png", "AAAA"),
        unquoted
    );
}

#[test]
fn embed_consumes_whole_attribute_values_so_lookalikes_cannot_match() {
    // learner-image-snapshots.test.ts:228-229 spoof shape: the real href is
    // an entity lookalike; the placeholder-looking text lives inside
    // another attribute's quoted value. Nothing substitutes.
    let spoofed = ANNOTATION_SVG
        .replace(r#"href="learner-image""#, r#"href="learner&#45;image""#)
        .replace(
            r#"width="40""#,
            "width=\"40\" data-note=' href=\"learner-image\"'",
        );
    assert_eq!(embed_learner_image(&spoofed, "image/png", ""), spoofed);
    assert_eq!(LEARNER_IMAGE_HREF, "learner-image");
}

// ─── annotation_placement_problem (learner-image-snapshots.test.ts:219-254) ─

const ONCE_0: &str =
    "the SVG must place the learner's image exactly once with <image href=\"learner-image\" \u{2026}/> (found 0)";
const ONCE_2: &str =
    "the SVG must place the learner's image exactly once with <image href=\"learner-image\" \u{2026}/> (found 2)";
const STATIC_MARKS: &str = "annotation SVGs must use static SVG marks and inline styling";

#[test]
fn annotation_valid_documents_pass() {
    assert_eq!(annotation_placement_problem(ANNOTATION_SVG, 40, 30), None);
    // Standard xlink form (learner-image-snapshots.test.ts:252-253).
    let standard_xlink = ANNOTATION_SVG
        .replace("<svg", r#"<svg xmlns:xlink="http://www.w3.org/1999/xlink""#)
        .replace(r#"href="learner-image""#, r#"xlink:href="learner-image""#);
    assert_eq!(annotation_placement_problem(&standard_xlink, 40, 30), None);
    // Local fragment references are fine on non-image elements.
    let with_use = ANNOTATION_SVG.replace(
        "</svg>",
        r##"<use href="#arrow"/><path fill="url(#arrow)"/></svg>"##,
    );
    assert_eq!(annotation_placement_problem(&with_use, 40, 30), None);
    // xml:lang / xml:space are the allowed qualified attributes.
    let with_lang = ANNOTATION_SVG.replace("<svg", r#"<svg xml:lang="en" xml:space="preserve""#);
    assert_eq!(annotation_placement_problem(&with_lang, 40, 30), None);
}

#[test]
fn annotation_counts_actual_image_elements_only() {
    for impostor in [
        r#"<!-- <image href="learner-image"/> -->"#,
        r#"<text><![CDATA[<image href="learner-image"/>]]></text>"#,
        r#"<g data-href="learner-image"/>"#,
    ] {
        let svg = format!("<svg>{impostor}</svg>");
        assert_eq!(
            annotation_placement_problem(&svg, 40, 30).as_deref(),
            Some(ONCE_0),
            "{impostor}"
        );
    }
    let two = ANNOTATION_SVG.replace("</svg>", r#"<image href="learner-image"/></svg>"#);
    assert_eq!(
        annotation_placement_problem(&two, 40, 30).as_deref(),
        Some(ONCE_2)
    );
}

#[test]
fn annotation_href_and_natural_size_rules() {
    let exactly_one = "the image must use exactly one href=\"learner-image\"";
    for (label, svg) in [
        ("wrong value", ANNOTATION_SVG.replace(r#"href="learner-image""#, r#"href="other""#)),
        ("no href", ANNOTATION_SVG.replace(r#" href="learner-image""#, "")),
        (
            "both hrefs",
            // xmlns:xlink is declared so the document stays well-formed XML
            // for roxmltree (linkedom tolerates the unbound prefix).
            ANNOTATION_SVG.replace(
                r#"href="learner-image""#,
                r#"xmlns:xlink="http://www.w3.org/1999/xlink" href="learner-image" xlink:href="learner-image""#,
            ),
        ),
    ] {
        assert_eq!(
            annotation_placement_problem(&svg, 40, 30).as_deref(),
            Some(exactly_one),
            "{label}"
        );
    }

    let natural = "place the image at its natural 40\u{D7}30 pixel size";
    let wrong_width =
        ANNOTATION_SVG.replace(r#"width="40" height="30"/>"#, r#"width="20" height="30"/>"#);
    assert_eq!(
        annotation_placement_problem(&wrong_width, 40, 30).as_deref(),
        Some(natural)
    );
    let missing_width = ANNOTATION_SVG.replace(r#" width="40" height="30"/>"#, r#" height="30"/>"#);
    assert_eq!(
        annotation_placement_problem(&missing_width, 40, 30).as_deref(),
        Some(natural)
    );
}

#[test]
fn annotation_literal_placeholder_identity() {
    let literal = "use the literal learner-image placeholder in the image href";
    // Entity-decoded value passes the href check; the raw literal does not
    // substitute, so the identity check reports it (…test.ts:227-229).
    let entity = ANNOTATION_SVG.replace(r#"href="learner-image""#, r#"href="learner&#45;image""#);
    assert_eq!(
        annotation_placement_problem(&entity, 40, 30).as_deref(),
        Some(literal)
    );
    let spoofed = entity.replace(
        r#"width="40""#,
        "width=\"40\" data-note=' href=\"learner-image\"'",
    );
    assert_eq!(
        annotation_placement_problem(&spoofed, 40, 30).as_deref(),
        Some(literal)
    );
}

#[test]
fn annotation_doctype_entity_and_pi_prechecks() {
    let entities = "annotation SVGs cannot declare entities or a document type";
    assert_eq!(
        annotation_placement_problem("<!DOCTYPE svg><svg/>", 40, 30).as_deref(),
        Some(entities)
    );
    // The TS regexes scan the raw string — even a comment triggers them.
    let in_comment = format!("<!-- <!ENTITY x -->{ANNOTATION_SVG}");
    assert_eq!(
        annotation_placement_problem(&in_comment, 40, 30).as_deref(),
        Some(entities)
    );
    let pi = format!(
        r#"<?xml-stylesheet type="text/xsl" href="https://example.invalid/style.xsl"?>{ANNOTATION_SVG}"#
    );
    assert_eq!(
        annotation_placement_problem(&pi, 40, 30).as_deref(),
        Some("annotation SVGs cannot contain processing instructions")
    );
}

#[test]
fn annotation_banned_elements_and_event_handlers() {
    for markup in [
        "<script>alert(1)</script>",
        "<SCRIPT>alert(1)</SCRIPT>",
        "<foreignObject/>",
        "<style>.x{}</style>",
        "<animate attributeName=\"x\"/>",
        "<animateTransform attributeName=\"x\"/>",
        "<set attributeName=\"href\" to=\"file:///private.png\"/>",
        "<discard/>",
    ] {
        let svg = ANNOTATION_SVG.replace("</svg>", &format!("{markup}</svg>"));
        assert_eq!(
            annotation_placement_problem(&svg, 40, 30).as_deref(),
            Some(STATIC_MARKS),
            "{markup}"
        );
    }
    let handlers = "annotation SVGs cannot contain event handlers";
    for markup in ["<g onclick=\"alert(1)\"/>", "<g ONLOAD=\"alert(1)\"/>"] {
        let svg = ANNOTATION_SVG.replace("</svg>", &format!("{markup}</svg>"));
        assert_eq!(
            annotation_placement_problem(&svg, 40, 30).as_deref(),
            Some(handlers),
            "{markup}"
        );
    }
}

#[test]
fn annotation_resource_reference_rules() {
    let files = "annotation SVGs cannot reference other files or URLs";
    for markup in [
        r#"<use href="file:///private.png"/>"#,
        r##"<use href="#1bad"/>"##,
        r#"<a href="https://example.invalid/">x</a>"#,
    ] {
        let svg = ANNOTATION_SVG.replace("</svg>", &format!("{markup}</svg>"));
        assert_eq!(
            annotation_placement_problem(&svg, 40, 30).as_deref(),
            Some(files),
            "{markup}"
        );
    }
    let fragments = "annotation SVG resources must be local fragment references";
    for markup in [
        r#"<path style="fill:url(https://example.invalid/image)"/>"#,
        // The TS anchor is the whole attribute value, so `fill:url(#a)`
        // fails where bare `url(#a)` (fill="url(#a)") passes.
        r#"<path style="fill:url(#a)"/>"#,
    ] {
        let svg = ANNOTATION_SVG.replace("</svg>", &format!("{markup}</svg>"));
        assert_eq!(
            annotation_placement_problem(&svg, 40, 30).as_deref(),
            Some(fragments),
            "{markup}"
        );
    }
    let bases = "annotation SVGs cannot change resource bases or use escaped resource syntax";
    for markup in [
        r#"<path style="fill:u\72l(file:///private.png)"/>"#,
        r#"<path style="@import 'https://example.invalid/x.css'"/>"#,
    ] {
        let svg = ANNOTATION_SVG.replace("</svg>", &format!("{markup}</svg>"));
        assert_eq!(
            annotation_placement_problem(&svg, 40, 30).as_deref(),
            Some(bases),
            "{markup}"
        );
    }
    // TS order (annotation-svg.ts:28 before :35): xml:base hits the
    // qualified-alias rule first, so that string is what linkedom reports.
    let xml_base = ANNOTATION_SVG.replace("</svg>", r#"<g xml:base="file:///private/"/></svg>"#);
    assert_eq!(
        annotation_placement_problem(&xml_base, 40, 30).as_deref(),
        Some("annotation SVGs cannot use qualified attribute aliases")
    );
}

#[test]
fn annotation_namespace_and_prefix_rules() {
    let prefixes = "annotation SVG elements cannot use namespace prefixes";
    for markup in [
        r#"<s:script xmlns:s="http://www.w3.org/2000/svg">alert(1)</s:script>"#,
        r#"<s:foreignObject xmlns:s="http://www.w3.org/2000/svg"/>"#,
        r#"<s:animate xmlns:s="http://www.w3.org/2000/svg" attributeName="href" to="https://example.invalid"/>"#,
    ] {
        let svg = ANNOTATION_SVG.replace("</svg>", &format!("{markup}</svg>"));
        assert_eq!(
            annotation_placement_problem(&svg, 40, 30).as_deref(),
            Some(prefixes),
            "{markup}"
        );
    }
    let declarations = "annotation SVGs cannot declare namespace aliases";
    for markup in [
        r#"<use xmlns:l="http://www.w3.org/1999/xlink" l:href="https://example.invalid"/>"#,
        r#"<g xmlns:xlink="https://example.invalid/namespace"/>"#,
    ] {
        let svg = ANNOTATION_SVG.replace("</svg>", &format!("{markup}</svg>"));
        assert_eq!(
            annotation_placement_problem(&svg, 40, 30).as_deref(),
            Some(declarations),
            "{markup}"
        );
    }
    // A non-SVG default namespace on any element.
    let xhtml = ANNOTATION_SVG.replace(
        "</svg>",
        r#"<g xmlns="http://www.w3.org/1999/xhtml"><script>alert(1)</script></g></svg>"#,
    );
    assert_eq!(
        annotation_placement_problem(&xhtml, 40, 30).as_deref(),
        Some("annotation SVGs must use the SVG namespace")
    );
    // Any other prefix declared on the root.
    let root_prefix =
        ANNOTATION_SVG.replace("<svg", r#"<svg xmlns:s="http://www.w3.org/2000/svg""#);
    assert_eq!(
        annotation_placement_problem(&root_prefix, 40, 30).as_deref(),
        Some(declarations)
    );
    // A wrong-case alias is still a qualified alias (xmlns:l declared, so
    // this is a well-formed prefix use, just not xlink).
    let alias = ANNOTATION_SVG.replace(
        "</svg>",
        r##"<use xmlns:l="http://www.w3.org/1999/xlink" xmlns:m="urn:example" m:href="#a"/></svg>"##,
    );
    assert_eq!(
        annotation_placement_problem(&alias, 40, 30).as_deref(),
        Some(declarations)
    );
}

#[test]
fn annotation_strict_xml_divergences_from_linkedom() {
    // roxmltree is strict XML where linkedom is lenient. Unbound prefixes
    // (bare xlink:href / l:href) and unclosed markup therefore report the
    // root-document problem here instead of linkedom's later, more specific
    // strings. Both still reject — see svg.rs module docs.
    let complete = "expected a complete SVG document";
    let bare_xlink =
        ANNOTATION_SVG.replace(r#"href="learner-image""#, r#"xlink:href="learner-image""#);
    assert_eq!(
        annotation_placement_problem(&bare_xlink, 40, 30).as_deref(),
        Some(complete)
    );
    let unbound_alias =
        ANNOTATION_SVG.replace("</svg>", r#"<use l:href="https://example.invalid"/></svg>"#);
    assert_eq!(
        annotation_placement_problem(&unbound_alias, 40, 30).as_deref(),
        Some(complete)
    );
    assert_eq!(
        annotation_placement_problem(
            "<svg><image href=\"learner-image\" width=\"40\" height=\"30\">",
            40,
            30
        )
        .as_deref(),
        Some(complete)
    );
    assert_eq!(
        annotation_placement_problem("<foo/>", 40, 30).as_deref(),
        Some(complete)
    );
    assert_eq!(
        annotation_placement_problem("", 40, 30).as_deref(),
        Some(complete)
    );
}

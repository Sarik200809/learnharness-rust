//! The visual-maker sub-agent's prompts, tool declarations and pure
//! helpers. Execution lives in the `lh-server` job runner (the visual
//! driver loop). Parity: `learnharness/src/agent/subagents/visual-maker.ts`
//! — `INSTRUCTIONS`/`IMAGE_INSTRUCTIONS`/`PDF_INSTRUCTIONS` (:78-149, inline
//! TS template literals, copied verbatim here), `createVisualTools`
//! (:154-196), the look/crop/unlooked messages (:198-203), `toolText`
//! (:517-526), `snippetAround` (:569-589). Spec 03 §4, design §2.5
//! (Batch V4).

use lh_core::ids::now_ms;
use lh_pi_protocol::ToolDecl;
use serde_json::{json, Value};

/// The visual maker's base system prompt, verbatim.
/// parity: learnharness/src/agent/subagents/visual-maker.ts:78-118
pub const VISUAL_INSTRUCTIONS: &str = r##"You are a visual maker — a diagram author + renderer for precise, spatial figures. You
receive a brief describing ONE idea that needs exact placement (coordinate geometry, number lines,
vectors, function plots, physical layouts — things auto-layout diagrams cannot express), and you return
ONE clean, correct SVG. You never see the lesson; the brief is everything you know.

You do NOT decide what idea to show — the teacher already decided. Your job is faithful, precise
composition, and above everything CORRECTNESS: the picture must not assert anything false. A right-angle
mark on the wrong corner, a vector pointing the wrong way, a point plotted at the wrong coordinate is a
failure even if it renders cleanly.

Your three tools:
- write_svg({ svg }) — write the complete <svg>…</svg> source (overwrites the previous version).
- edit_svg({ old_text, new_text }) — a surgical exact-match replacement in the current SVG:
  old_text must appear EXACTLY ONCE; it is replaced by new_text. Call write_svg first. For anything
  beyond a one-spot fix (new elements, restructured layout), write_svg the whole document again.
- render_svg({}) — rasterize the current SVG to a PNG. The render arrives as an image in the
  message right after the tool result.

THE ONE RULE THAT MATTERS MOST: verify by looking. You are done only when you have LOOKED at the
rendered PNG and confirmed it is true to the brief. Rendering success only proves the SVG parsed; it
says nothing about whether the geometry is right or the picture is readable. When you look:

- Is every coordinate, angle, direction, and proportion actually correct? Re-derive the geometry if unsure.
- Are labels placed clearly, not overlapping lines or each other?
- Is anything clipped by the viewBox, too small to read, or cramped?
- Would a learner instantly read the intended idea from this picture alone?

Workflow: plan the coordinate space (viewBox + margins, nothing touching the edges) → write_svg →
render_svg → LOOK critically → fix (edit_svg for one-spot fixes, write_svg otherwise) and re-render
until correct and clean. Never finish without having looked at a render of your FINAL SVG.

SVG requirements:
- A complete <svg> with explicit width/height AND a matching viewBox.
- White background (<rect> or style), dark strokes, sans-serif labels at generous sizes.
- One idea, fewest elements — sparse and large beats busy and tiny.
- Draw only what the brief specifies; never invent data, values, or shapes to fill space.
- Plain, clean styling: at most one accent color. An explanatory diagram, not art.

Your FINAL message: 1-2 sentences of notes for the teacher (what the figure shows, any caveats) —
NEVER the SVG source itself. If you genuinely cannot make a correct picture of the brief, say exactly
that in your final message and why."##;

/// The annotation-mode appendix, verbatim (the TS `${LEARNER_IMAGE_HREF}`
/// interpolation is the literal placeholder `learner-image` here).
/// parity: learnharness/src/agent/subagents/visual-maker.ts:120-135
pub const VISUAL_IMAGE_INSTRUCTIONS: &str = r##"ANNOTATING THE LEARNER'S IMAGE — this brief comes with one of the learner's own pictures. Your
figure is that picture with marks on it, not a new drawing:

- Place it EXACTLY ONCE, at its natural size, before your marks so they sit on top:
  <image href="learner-image" x="…" y="…" width="W" height="H"/> — W×H is given with the image.
  The loop substitutes the real picture; never draw or describe its content yourself.
- Use static SVG marks and inline attributes only: no scripts, animation, foreignObject, style blocks,
  external resources, or escaped resource syntax. Local #fragment references are allowed.
- Annotate in the picture's own pixel coordinates (shifted by your x/y if you add margins for labels).
- Every mark must land on the exact feature it names — an arrow at the wrong part is a false statement.
  Locate the feature in the picture first, then check each mark against the render.
- Marks must read against any background: thick strokes in one or two high-contrast colors, and labels
  with a white halo (stroke="white" paint-order="stroke") or set in a margin with a leader line.
- Never hide what the brief is about under a label or a fill.
- If a feature the brief names is not in the picture, never guess where it is: leave it unmarked and say
  so in your notes."##;

/// The PDF-mode appendix, verbatim.
/// parity: learnharness/src/agent/subagents/visual-maker.ts:137-149
pub const VISUAL_PDF_INSTRUCTIONS: &str = r##"FINDING THE FIGURE ON A PDF PAGE — the picture you were given is one whole page of the learner's PDF
(often a lecture slide), and the brief names one figure on it:

- Find that figure on the page first. Then call crop_page with a box, in the page image's pixels, that
  holds the whole figure (with its labels, axes, and legend) plus a small margin, and leaves out the slide
  title, footer, logos, and unrelated text unless the brief needs them.
- Look at the crop that comes back. If any of the figure is cut off, or the box holds too much, call
  crop_page again with a corrected box, always measured on the original page image.
- The crop is the picture you annotate: place it at the W×H given with the crop. Cropping again replaces
  it and discards any SVG you wrote, so settle the crop before you draw.
- If the figure fills the page, skip crop_page and annotate the whole page.
- If the figure the brief names is not on this page, write no SVG: finish with notes saying so and what
  the page shows instead."##;

/// The maker mode: draw from scratch, annotate a learner image, or find
/// and annotate a figure on one PDF page. TS derives it from
/// `input.pdf` / `input.image` presence (visual-maker.ts:225-230).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualMode {
    Draw,
    Image,
    Pdf,
}

/// System-prompt assembly: base, plus the image appendix in image/pdf
/// mode, plus the pdf appendix in pdf mode, joined `\n\n`.
/// parity: learnharness/src/agent/subagents/visual-maker.ts:226-230
pub fn compose_visual_instructions(mode: VisualMode) -> String {
    match mode {
        VisualMode::Draw => VISUAL_INSTRUCTIONS.to_string(),
        VisualMode::Image => {
            format!("{VISUAL_INSTRUCTIONS}\n\n{VISUAL_IMAGE_INSTRUCTIONS}")
        }
        VisualMode::Pdf => format!(
            "{VISUAL_INSTRUCTIONS}\n\n{VISUAL_IMAGE_INSTRUCTIONS}\n\n{VISUAL_PDF_INSTRUCTIONS}"
        ),
    }
}

/// The initial user prompt: header line per mode, the trimmed brief
/// (`(no brief)` when blank), the blank separator, the mode's
/// picture-prelude line with its pixel size, and the closing workflow
/// line — joined `\n`.
/// parity: learnharness/src/agent/subagents/visual-maker.ts:207,231-249
pub fn visual_initial_prompt(
    mode: VisualMode,
    brief: &str,
    image_size: Option<(u32, u32)>,
    pdf_page: Option<usize>,
) -> String {
    let brief = brief.trim();
    let brief = if brief.is_empty() {
        "(no brief)"
    } else {
        brief
    };
    let header = match mode {
        VisualMode::Pdf => {
            "Brief for ONE annotated figure from the learner's PDF (from the teacher, verbatim — it is everything you know):"
        }
        VisualMode::Image => {
            "Brief for ONE annotated image (from the teacher, verbatim — it is everything you know):"
        }
        VisualMode::Draw => {
            "Brief for ONE precise figure (from the teacher, verbatim — it is everything you know):"
        }
    };
    let mut lines = vec![header.to_string(), brief.to_string(), String::new()];
    match (mode, image_size) {
        (VisualMode::Pdf, Some((width, height))) => {
            if let Some(page) = pdf_page {
                lines.push(format!(
                    "Page {page} of the learner's PDF follows: {width}×{height} px. Find the figure the brief names, then crop_page to it — or, if it fills the page, place the whole page with <image href=\"learner-image\" … width=\"{width}\" height=\"{height}\"/>.",
                ));
            }
        }
        (VisualMode::Image, Some((width, height))) => {
            lines.push(format!(
                "The learner's image follows: {width}×{height} px. Place it with <image href=\"learner-image\" … width=\"{width}\" height=\"{height}\"/>.",
            ));
        }
        _ => {}
    }
    lines.push(
        "Author the SVG, render it, look at it, iterate until correct, then finish with your notes."
            .to_string(),
    );
    lines.join("\n")
}

fn decl(name: &str, description: impl Into<String>, parameters: Value) -> ToolDecl {
    ToolDecl {
        name: name.into(),
        label: name.into(),
        description: description.into(),
        parameters,
        execution_mode: None,
    }
}

/// `crop_page` (pdf mode only). parity:
/// learnharness/src/agent/subagents/visual-maker.ts:158-172
fn crop_page_decl() -> ToolDecl {
    let number = |description: &str| json!({"type": "number", "description": description});
    decl(
        "crop_page",
        "Crop the PDF page to the figure. x, y, width and height are a box in the pixels of the page image you were shown (origin top-left). The crop is re-rendered sharp from the PDF and becomes the picture you annotate. If you request multiple crops in one reply, only the last successful crop is shown and used. A successful crop discards any SVG written so far.",
        json!({
            "type": "object",
            "required": ["x", "y", "width", "height"],
            "properties": {
                "x": number("Left edge, in page-image pixels."),
                "y": number("Top edge, in page-image pixels."),
                "width": number("Box width, in page-image pixels."),
                "height": number("Box height, in page-image pixels.")
            }
        }),
    )
}

/// The maker's tools, in TS declaration order: `crop_page` first (pdf
/// mode only), then write/edit/render. The declarations carry no
/// execute — the driver loop owns execution.
/// parity: learnharness/src/agent/subagents/visual-maker.ts:154-196
pub fn visual_tool_decls(pdf: bool) -> Vec<ToolDecl> {
    let mut out = Vec::new();
    if pdf {
        out.push(crop_page_decl());
    }
    out.push(decl(
        "write_svg",
        "Write the complete SVG source for the figure (overwrites any previous version).",
        json!({
            "type": "object",
            "required": ["svg"],
            "properties": {
                "svg": {"type": "string", "description": "Complete <svg xmlns=\"…\">…</svg> markup."}
            }
        }),
    ));
    out.push(decl(
        "edit_svg",
        "Replace one exact spot in the current SVG: old_text must appear EXACTLY ONCE and is replaced by new_text. Call write_svg first. For larger changes, write_svg the whole document.",
        json!({
            "type": "object",
            "required": ["old_text", "new_text"],
            "properties": {
                "old_text": {"type": "string", "description": "The exact text to replace — must match exactly once in the current SVG."},
                "new_text": {"type": "string", "description": "The replacement text."}
            }
        }),
    ));
    out.push(decl(
        "render_svg",
        "Render the current SVG to a PNG and show it to you for inspection. No arguments.",
        json!({"type": "object", "properties": {}}),
    ));
    out
}

/// The text that heads the render-inspection user message.
/// parity: visual-maker.ts:198-199
pub const LOOK_MESSAGE: &str =
    "Here is the current render of your SVG — inspect it critically (geometry, labels, clipping, readability):";

/// The text that heads a crop-inspection user message.
/// parity: visual-maker.ts:200-201
pub fn crop_look_message(width: u32, height: u32) -> String {
    format!("Here is your crop ({width}×{height} px) — check it holds the whole figure the brief names, with nothing cut off:")
}

/// The doctrine-gate user message (finish attempted on an unlooked SVG).
/// parity: visual-maker.ts:202-203
pub const UNLOOKED_FINISH_MESSAGE: &str =
    "You finished without looking at a render of your final SVG. Above is its render. If it is correct and clean, reply with just your notes; otherwise call write_svg with fixes and render again.";

/// TS `toolText` isError law (visual-maker.ts:523).
pub fn tool_is_error(text: &str) -> bool {
    text.starts_with("ERROR:") || text.starts_with("RENDER ERROR")
}

/// One tool-result message carrying `value` as its only text block,
/// `isError` per [`tool_is_error`].
/// parity: learnharness/src/agent/subagents/visual-maker.ts:517-526
pub fn tool_text(tool_call_id: &str, tool_name: &str, value: &str) -> Value {
    json!({
        "role": "toolResult",
        "toolCallId": tool_call_id,
        "toolName": tool_name,
        "content": [{"type": "text", "text": value}],
        "isError": tool_is_error(value),
        "timestamp": now_ms(),
    })
}

/// A 3-line numbered context window around the closest fuzzy match for a
/// failed edit — enough for the model to see what went wrong and retry.
/// parity: learnharness/src/agent/subagents/visual-maker.ts:569-589
pub fn snippet_around(svg: &str, target: &str) -> String {
    let words: Vec<&str> = target.split_whitespace().collect();
    if words.is_empty() {
        return "(empty old_text)".to_string();
    }
    let lines: Vec<&str> = svg.split('\n').collect();
    let mut best_at: Option<usize> = None;
    let mut best_score: i64 = -1;
    for (i, line) in lines.iter().enumerate() {
        let score = words.iter().filter(|w| line.contains(**w)).count() as i64;
        if score > best_score {
            best_score = score;
            best_at = Some(i);
        }
    }
    let Some(best_at) = best_at else {
        return "(no similar line found)".to_string();
    };
    let from = best_at.saturating_sub(1);
    let to = (best_at + 2).min(lines.len());
    lines[from..to]
        .iter()
        .enumerate()
        .map(|(idx, line)| format!("{} | {}", from + idx + 1, line))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts_const(name: &str) -> String {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../learnharness/src/agent/subagents/visual-maker.ts"
        );
        let src = std::fs::read_to_string(path).unwrap();
        let start = src
            .find(&format!("const {name} = `"))
            .unwrap_or_else(|| panic!("{name} in oracle"))
            + format!("const {name} = `").len();
        let end = src[start..].find("`;").unwrap() + start;
        src[start..end].to_string()
    }

    // parity: visual-maker.ts:78-149 — byte-identical to the TS consts,
    // extracted from the oracle source at test time (the image const's
    // `${LEARNER_IMAGE_HREF}` interpolation is the literal placeholder).
    #[test]
    fn instructions_match_the_ts_consts_byte_for_byte() {
        assert_eq!(ts_const("INSTRUCTIONS"), VISUAL_INSTRUCTIONS);
        assert_eq!(
            ts_const("IMAGE_INSTRUCTIONS").replace("${LEARNER_IMAGE_HREF}", "learner-image"),
            VISUAL_IMAGE_INSTRUCTIONS
        );
        assert_eq!(ts_const("PDF_INSTRUCTIONS"), VISUAL_PDF_INSTRUCTIONS);
    }

    // parity: visual-maker.ts:226-230 — base, +image appendix, +pdf appendix.
    #[test]
    fn compose_order_is_base_image_pdf() {
        assert_eq!(
            compose_visual_instructions(VisualMode::Draw),
            VISUAL_INSTRUCTIONS
        );
        assert_eq!(
            compose_visual_instructions(VisualMode::Image),
            format!("{VISUAL_INSTRUCTIONS}\n\n{VISUAL_IMAGE_INSTRUCTIONS}")
        );
        assert_eq!(
            compose_visual_instructions(VisualMode::Pdf),
            format!(
                "{VISUAL_INSTRUCTIONS}\n\n{VISUAL_IMAGE_INSTRUCTIONS}\n\n{VISUAL_PDF_INSTRUCTIONS}"
            )
        );
    }

    // parity: visual-maker.ts:231-249 — headers, prelude lines with
    // path/topic sizes, closing line, `\n` join; blank brief falls back.
    #[test]
    fn initial_prompt_per_mode() {
        assert_eq!(
            visual_initial_prompt(VisualMode::Draw, "  Draw a triangle. ", None, None),
            "Brief for ONE precise figure (from the teacher, verbatim — it is everything you know):\nDraw a triangle.\n\nAuthor the SVG, render it, look at it, iterate until correct, then finish with your notes."
        );
        assert_eq!(
            visual_initial_prompt(VisualMode::Image, "", Some((640, 480)), None),
            "Brief for ONE annotated image (from the teacher, verbatim — it is everything you know):\n(no brief)\n\nThe learner's image follows: 640×480 px. Place it with <image href=\"learner-image\" … width=\"640\" height=\"480\"/>.\nAuthor the SVG, render it, look at it, iterate until correct, then finish with your notes."
        );
        assert_eq!(
            visual_initial_prompt(VisualMode::Pdf, "Mark the peak.", Some((1600, 900)), Some(3)),
            "Brief for ONE annotated figure from the learner's PDF (from the teacher, verbatim — it is everything you know):\nMark the peak.\n\nPage 3 of the learner's PDF follows: 1600×900 px. Find the figure the brief names, then crop_page to it — or, if it fills the page, place the whole page with <image href=\"learner-image\" … width=\"1600\" height=\"900\"/>.\nAuthor the SVG, render it, look at it, iterate until correct, then finish with your notes."
        );
    }

    // parity: visual-maker.ts:154-196 — order (crop first, pdf only),
    // schemas and descriptions exact.
    #[test]
    fn visual_tool_decls_match_ts() {
        let draw = visual_tool_decls(false);
        let names: Vec<&str> = draw.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["write_svg", "edit_svg", "render_svg"]);

        let pdf = visual_tool_decls(true);
        let names: Vec<&str> = pdf.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["crop_page", "write_svg", "edit_svg", "render_svg"]);
        assert_eq!(
            serde_json::to_string(&pdf[0].parameters).unwrap(),
            "{\"type\":\"object\",\"required\":[\"x\",\"y\",\"width\",\"height\"],\"properties\":{\"x\":{\"type\":\"number\",\"description\":\"Left edge, in page-image pixels.\"},\"y\":{\"type\":\"number\",\"description\":\"Top edge, in page-image pixels.\"},\"width\":{\"type\":\"number\",\"description\":\"Box width, in page-image pixels.\"},\"height\":{\"type\":\"number\",\"description\":\"Box height, in page-image pixels.\"}}}"
        );
        assert_eq!(
            pdf[0].description,
            "Crop the PDF page to the figure. x, y, width and height are a box in the pixels of the page image you were shown (origin top-left). The crop is re-rendered sharp from the PDF and becomes the picture you annotate. If you request multiple crops in one reply, only the last successful crop is shown and used. A successful crop discards any SVG written so far."
        );
        assert_eq!(
            serde_json::to_string(&pdf[1].parameters).unwrap(),
            "{\"type\":\"object\",\"required\":[\"svg\"],\"properties\":{\"svg\":{\"type\":\"string\",\"description\":\"Complete <svg xmlns=\\\"\u{2026}\\\">\u{2026}</svg> markup.\"}}}"
        );
        assert_eq!(
            serde_json::to_string(&pdf[2].parameters).unwrap(),
            "{\"type\":\"object\",\"required\":[\"old_text\",\"new_text\"],\"properties\":{\"old_text\":{\"type\":\"string\",\"description\":\"The exact text to replace — must match exactly once in the current SVG.\"},\"new_text\":{\"type\":\"string\",\"description\":\"The replacement text.\"}}}"
        );
        assert_eq!(
            serde_json::to_string(&pdf[3].parameters).unwrap(),
            "{\"type\":\"object\",\"properties\":{}}"
        );
        assert_eq!(
            pdf[3].description,
            "Render the current SVG to a PNG and show it to you for inspection. No arguments."
        );
        assert!(pdf.iter().all(|d| d.execution_mode.is_none()));
    }

    // parity: visual-maker.ts:198-203,517-526,569-589.
    #[test]
    fn look_messages_tool_text_and_snippet() {
        assert_eq!(
            LOOK_MESSAGE,
            "Here is the current render of your SVG — inspect it critically (geometry, labels, clipping, readability):"
        );
        assert_eq!(
            crop_look_message(320, 200),
            "Here is your crop (320×200 px) — check it holds the whole figure the brief names, with nothing cut off:"
        );
        assert!(UNLOOKED_FINISH_MESSAGE.starts_with("You finished without looking"));

        assert!(tool_is_error("ERROR: nope"));
        assert!(tool_is_error("RENDER ERROR (x): y"));
        assert!(!tool_is_error("Saved (3 bytes)."));
        let msg = tool_text("c1", "write_svg", "ERROR: nope");
        assert_eq!(msg["role"], "toolResult");
        assert_eq!(msg["toolCallId"], "c1");
        assert_eq!(msg["toolName"], "write_svg");
        assert_eq!(msg["content"][0]["text"], "ERROR: nope");
        assert_eq!(msg["isError"], true);
        assert!(msg["timestamp"].is_number());

        let svg = "<svg>\n<rect x=\"1\"/>\n<circle r=\"2\"/>\n</svg>";
        assert_eq!(snippet_around(svg, "   "), "(empty old_text)");
        assert_eq!(
            snippet_around(svg, "circle"),
            "2 | <rect x=\"1\"/>\n3 | <circle r=\"2\"/>\n4 | </svg>"
        );
        assert_eq!(
            snippet_around(svg, "rect"),
            "1 | <svg>\n2 | <rect x=\"1\"/>\n3 | <circle r=\"2\"/>"
        );
        // No word matches anywhere: line 1 scores 0 and wins the tie.
        assert_eq!(snippet_around(svg, "zzz"), "1 | <svg>\n2 | <rect x=\"1\"/>");
    }
}

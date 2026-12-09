//! WHATWG `TextDecoder` for UTF-8 (the imports door's decoder).
//! TS: `new TextDecoder().decode(bytes)` in
//! `app/api/graph/import/route.ts:67` (defaults: encoding `"utf-8"`,
//! `fatal: false`, `ignoreBOM: false`). Spec 04 §2.16, risk R12.
//!
//! The Encoding Standard's UTF-8 decoder emits ONE U+FFFD per *maximal
//! subpart* of an ill-formed sequence (Unicode's recommended
//! substitution policy): the valid prefix is consumed as a unit, the
//! byte that breaks it is reprocessed from scratch. Rust's
//! `String::from_utf8_lossy` groups substitutions by its own table and
//! keeps a leading BOM as U+FEFF, so the decoder is hand-rolled here as
//! the standard's state machine (code point, bytes needed/seen, and
//! the E0/ED/F0/F4 boundary narrowing). Expected outputs in the tests
//! were checked against Node's `TextDecoder` (the same code path the
//! TS app runs) before being asserted.
//!
//! Only the label the import route actually uses is implemented: the
//! TS call passes no label, so UTF-16 label/BOM switching is out of
//! scope by construction (a UTF-16LE BOM decodes as U+FFFD U+FFFD,
//! exactly as Node's default decoder reads it).

/// The one fatal-mode error string. Node throws
/// `TypeError: The encoded data was not valid for encoding utf-8`;
/// the TS import route never uses `fatal: true`, so this string is
/// only observable through this port's own option.
pub const FATAL_UTF8_ERROR: &str = "The encoded data was not valid for encoding utf-8";

/// Replacement character emitted per maximal subpart.
const REPLACEMENT: char = '\u{FFFD}';

/// `TextDecoder` options, mirroring the Web API dictionary
/// (`fatal` / `ignoreBOM`); the encoding label is fixed to the
/// route's default (`"utf-8"` — see the module docs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextDecodeOptions {
    /// `fatal: false` (default): substitute U+FFFD. `true`: the
    /// first ill-formed sequence is an error.
    pub fatal: bool,
    /// `ignoreBOM: false` (default): a leading EF BB BF is the byte
    /// order mark and is stripped (only the first one; a second BOM
    /// decodes to U+FEFF). `true`: it decodes to U+FEFF.
    pub ignore_bom: bool,
}

/// A one-shot UTF-8 `TextDecoder` (TS: `new TextDecoder()`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextDecoder {
    pub options: TextDecodeOptions,
}

impl TextDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_options(options: TextDecodeOptions) -> Self {
        Self { options }
    }

    /// Decode `bytes`. With `fatal: false` this never fails.
    pub fn decode(&self, bytes: &[u8]) -> Result<String, String> {
        decode_with_options(bytes, &self.options)
    }
}

/// Decode with the JS defaults (`new TextDecoder().decode(bytes)`):
/// non-fatal, BOM stripped. Never fails.
pub fn decode(bytes: &[u8]) -> String {
    decode_with_options(bytes, &TextDecodeOptions::default()).expect("non-fatal decode cannot fail")
}

/// Decode with explicit options. `Err(FATAL_UTF8_ERROR)` in fatal
/// mode at the first ill-formed maximal subpart.
pub fn decode_with_options(bytes: &[u8], options: &TextDecodeOptions) -> Result<String, String> {
    // BOM handling (Encoding Standard, "UTF-8 decode" BOM sniffing):
    // with ignore_bom=false a leading EF BB BF is consumed as the
    // mark, not decoded. A partial BOM (EF BB at end) is NOT a mark:
    // it falls through to the decoder as one truncated sequence.
    let body: &[u8] = if !options.ignore_bom && bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &bytes[3..]
    } else {
        bytes
    };

    let mut out = String::with_capacity(body.len());
    // State machine state (Encoding Standard §UTF-8 decoder).
    let mut code_point: u32 = 0;
    let mut bytes_needed: u32 = 0;
    let mut bytes_seen: u32 = 0;
    let mut lower: u8 = 0x80;
    let mut upper: u8 = 0xBF;

    let mut i = 0usize;
    while i < body.len() {
        let byte = body[i];
        i += 1;
        if bytes_needed == 0 {
            match byte {
                0x00..=0x7F => out.push(byte as char),
                0xC2..=0xDF => {
                    bytes_needed = 1;
                    code_point = u32::from(byte & 0x1F);
                }
                0xE0 => {
                    lower = 0xA0;
                    bytes_needed = 2;
                    code_point = u32::from(byte & 0x0F);
                }
                0xE1..=0xEC => {
                    bytes_needed = 2;
                    code_point = u32::from(byte & 0x0F);
                }
                0xED => {
                    upper = 0x9F;
                    bytes_needed = 2;
                    code_point = u32::from(byte & 0x0F);
                }
                0xEE..=0xEF => {
                    bytes_needed = 2;
                    code_point = u32::from(byte & 0x0F);
                }
                0xF0 => {
                    lower = 0x90;
                    bytes_needed = 3;
                    code_point = u32::from(byte & 0x07);
                }
                0xF1..=0xF3 => {
                    bytes_needed = 3;
                    code_point = u32::from(byte & 0x07);
                }
                0xF4 => {
                    upper = 0x8F;
                    bytes_needed = 3;
                    code_point = u32::from(byte & 0x07);
                }
                // 0x80..=0xC1 (continuations, C0/C1 overlong leads)
                // and 0xF5..=0xFF: each is its own ill-formed unit.
                _ => {
                    if options.fatal {
                        return Err(FATAL_UTF8_ERROR.to_string());
                    }
                    out.push(REPLACEMENT);
                }
            }
        } else if !(lower..=upper).contains(&byte) {
            // The byte breaks the sequence: ONE replacement for the
            // maximal subpart consumed so far, then reprocess this
            // byte as a fresh unit.
            if options.fatal {
                return Err(FATAL_UTF8_ERROR.to_string());
            }
            out.push(REPLACEMENT);
            code_point = 0;
            bytes_needed = 0;
            bytes_seen = 0;
            lower = 0x80;
            upper = 0xBF;
            i -= 1;
        } else {
            lower = 0x80;
            upper = 0xBF;
            code_point = (code_point << 6) | u32::from(byte & 0x3F);
            bytes_seen += 1;
            if bytes_seen == bytes_needed {
                // The boundary narrowing above guarantees a scalar.
                out.push(char::from_u32(code_point).unwrap_or(REPLACEMENT));
                code_point = 0;
                bytes_needed = 0;
                bytes_seen = 0;
            }
        }
    }
    // End of input inside a sequence: the truncated tail is one
    // maximal subpart — exactly one replacement character.
    if bytes_needed != 0 {
        if options.fatal {
            return Err(FATAL_UTF8_ERROR.to_string());
        }
        out.push(REPLACEMENT);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values checked against Node (`new TextDecoder().decode`)
    // before asserting — parity: import/route.ts:67 + spec 04 §2.16/R12.
    // Each case pins the maximal-subpart grouping, where Rust's
    // from_utf8_lossy table differs on several rows.
    #[test]
    fn maximal_subpart_vectors_match_node_textdecoder() {
        let cases: &[(&[u8], &str)] = &[
            // Overlong leads are single-byte errors each.
            (&[0xC0, 0xAF], "\u{FFFD}\u{FFFD}"),
            (&[0xE0, 0x80, 0x80], "\u{FFFD}\u{FFFD}\u{FFFD}"),
            (
                &[0xF0, 0x80, 0x80, 0x80],
                "\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}",
            ),
            // Truncated sequences collapse to ONE replacement.
            (&[0xC3], "\u{FFFD}"),
            (&[0xE2, 0x82], "\u{FFFD}"),
            (&[0xF0, 0x9F, 0x92], "\u{FFFD}"),
            (&[0xE0, 0xA0], "\u{FFFD}"),
            (&[0xF0, 0x90, 0x80], "\u{FFFD}"),
            // UTF-8-encoded surrogates: ED narrows the next byte to
            // 80..=9F, so A0/BF break the sequence immediately.
            (&[0xED, 0xA0, 0x80], "\u{FFFD}\u{FFFD}\u{FFFD}"),
            (&[0xED, 0xBF, 0xBF], "\u{FFFD}\u{FFFD}\u{FFFD}"),
            (&[0xED, 0x9F, 0xBF], "\u{D7FF}"), // widest legal ED form
            // Boundary-narrowed overlongs/beyond-range.
            (&[0xE0, 0x9F, 0x80], "\u{FFFD}\u{FFFD}\u{FFFD}"),
            (
                &[0xF0, 0x8F, 0x80, 0x80],
                "\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}",
            ),
            (
                &[0xF4, 0x90, 0x80, 0x80],
                "\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}",
            ),
            (&[0xF4, 0x8F, 0xBF, 0xBF], "\u{10FFFF}"),
            (
                &[0xF5, 0x80, 0x80, 0x80],
                "\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}",
            ),
            // Invalid continuations: the valid prefix is one unit,
            // the breaker is reprocessed.
            (&[0xE2, 0x28, 0xA1], "\u{FFFD}(\u{FFFD}"),
            (&[0xE2, 0x82, 0x28], "\u{FFFD}("),
            (&[0xC2, 0x41], "\u{FFFD}A"),
            (&[0xED, 0xA0], "\u{FFFD}\u{FFFD}"),
            (&[0x80, 0x80], "\u{FFFD}\u{FFFD}"),
            (&[0x61, 0xFF, 0x62], "a\u{FFFD}b"),
            // Legal forms pass through untouched.
            (&[0xC2, 0x80], "\u{80}"),
            (&[0xEE, 0x80, 0x80], "\u{E000}"),
            ("héllo 💡".as_bytes(), "héllo 💡"),
            (b"", ""),
        ];
        for (bytes, expected) in cases {
            assert_eq!(
                decode(bytes),
                *expected,
                "bytes={bytes:02X?} expected={expected:?}"
            );
        }
    }

    // parity: Encoding Standard BOM handling under the JS default
    // (ignoreBOM:false) — Node-checked.
    #[test]
    fn bom_handling_matches_the_js_default_and_ignore_bom() {
        assert_eq!(decode(&[0xEF, 0xBB, 0xBF, 0x61]), "a");
        assert_eq!(decode(&[0xEF, 0xBB, 0xBF]), "");
        // Only the FIRST BOM is the mark; a second decodes to U+FEFF.
        assert_eq!(
            decode(&[0xEF, 0xBB, 0xBF, 0xEF, 0xBB, 0xBF, 0x61]),
            "\u{FEFF}a"
        );
        // A BOM elsewhere is ordinary text.
        assert_eq!(decode(&[0x61, 0xEF, 0xBB, 0xBF, 0x62]), "a\u{FEFF}b");
        // A partial BOM at end is one truncated sequence, not a mark.
        assert_eq!(decode(&[0xEF, 0xBB]), "\u{FFFD}");
        // No UTF-16 label switching on the default label: FF FE are
        // just two ill-formed units (Node default decoder agrees).
        assert_eq!(decode(&[0xFF, 0xFE, 0x61, 0x00]), "\u{FFFD}\u{FFFD}a\0");

        let keep = TextDecodeOptions {
            fatal: false,
            ignore_bom: true,
        };
        assert_eq!(
            decode_with_options(&[0xEF, 0xBB, 0xBF, 0x61], &keep).unwrap(),
            "\u{FEFF}a"
        );
    }

    #[test]
    fn fatal_mode_errors_on_the_first_bad_sequence() {
        let fatal = TextDecodeOptions {
            fatal: true,
            ignore_bom: false,
        };
        assert_eq!(decode_with_options(b"ok", &fatal).unwrap(), "ok");
        assert_eq!(
            decode_with_options(&[0x61, 0xFF], &fatal),
            Err(FATAL_UTF8_ERROR.to_string())
        );
        assert_eq!(
            decode_with_options(&[0xE2, 0x82], &fatal),
            Err(FATAL_UTF8_ERROR.to_string())
        );
        // The TextDecoder struct form carries the same options.
        let decoder = TextDecoder::with_options(fatal);
        assert_eq!(decoder.decode(b"fine").unwrap(), "fine");
        assert!(decoder.decode(&[0xED, 0xA0, 0x80]).is_err());
    }
}
